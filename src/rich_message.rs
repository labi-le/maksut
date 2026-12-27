//! Reply text delivery: Bot API 10.1 `sendRichMessage` first, then the
//! `telegra.ph` teaser and `SendMessage` chunking fallback.
//!
//! teloxide 0.17 ships typed methods only up to Bot API 9.1, so the rich method
//! is sent as a raw JSON request through the same public `JsonRequest`
//! primitive teloxide uses for its typed methods. Rich delivery is opt-in
//! through `chat.rich_messages`; a definite rejection falls back to
//! `SendMessage`, an ambiguous one does not.

use crate::retryable;
use crate::*;
use teloxide::requests::{JsonRequest, Payload};
use teloxide::types::{InlineKeyboardMarkup, ThreadId};

/// Reply payload of `sendRichMessage`.
#[derive(serde::Serialize)]
struct SendRichMessage {
    /// Target chat.
    chat_id: ChatId,
    /// Forum topic to send into, when the triggering message is in a topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    message_thread_id: Option<i32>,
    /// Rendered rich body.
    rich_message: InputRichMessage,
    /// Reply anchor, when the reply continues a message.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_parameters: Option<ReplyParameters>,
    /// Inline keyboard attached to the delivered message.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<InlineKeyboardMarkup>,
    /// Silence the notification for the delivered message.
    disable_notification: bool,
}

/// HTML flavour of `InputRichMessage`; rich messages accept exactly one of
/// `html`, `markdown`, or `blocks`, and replies are already rendered to
/// Telegram HTML.
#[derive(serde::Serialize)]
struct InputRichMessage {
    /// Telegram HTML body.
    html: String,
}

impl Payload for SendRichMessage {
    type Output = Message;
    const NAME: &'static str = "sendRichMessage";
}

/// Whether `text` takes the rich path instead of `SendMessage` or `telegra.ph`.
///
/// Requires the feature to be enabled, the text to exceed the single-message
/// `SendMessage` limit (`chat.reply_max_chars`) while fitting
/// `chat.rich_max_chars`, and no explicit article request. Replies that fit
/// `chat.reply_max_chars` keep `SendMessage` with `ParseMode::Html` so standard
/// Telegram entities and line breaks survive.
pub(crate) fn prefer_rich(prompt: &str, text: &str) -> bool {
    let chat = &config().chat;
    let len = text.chars().count();
    chat.rich_messages
        && !text.trim().is_empty()
        && len > chat.reply_max_chars
        && len <= chat.rich_max_chars
        && !telegraph::explicit_article_request(prompt)
}

/// Classified delivery failure before it is mapped to a retry decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryFault {
    /// The request hit the per-attempt timeout.
    Timeout,
    /// Telegram answered with a 5xx status description.
    ServerError,
    /// The connection failed without a response.
    Network,
    /// Telegram asked to wait before the request is repeated.
    RateLimited(Duration),
    /// Telegram definitively refused the request.
    Rejected,
}

/// Classifies one delivery failure under `retry.delivery`.
///
/// A timeout or a 5xx may already have delivered the message, so both stay
/// ambiguous stops and `retry_statuses` cannot enable their replay; only the
/// definitive 429 is gated by the plan.
pub(crate) fn delivery_failure(
    error: teloxide::RequestError,
) -> AttemptFailure<teloxide::RequestError> {
    delivery_failure_with(&config().retry.delivery, error)
}

/// Classifies a delivery failure against an explicit retry policy.
pub(crate) fn delivery_failure_with(
    policy: &RetryPolicy,
    error: teloxide::RequestError,
) -> AttemptFailure<teloxide::RequestError> {
    let fault = fault_of(&error);
    let (decision, ambiguous, retry_after) = delivery_action(fault, policy);
    let detail = match fault {
        DeliveryFault::Timeout => "timeout",
        DeliveryFault::ServerError => "server error",
        DeliveryFault::Network => "network",
        DeliveryFault::RateLimited(_) => "rate limited",
        DeliveryFault::Rejected => "rejected",
    };
    let failure = match decision {
        RetryDecision::Retry => AttemptFailure::retry(error, detail),
        RetryDecision::Stop => AttemptFailure::stop(error, detail),
        RetryDecision::KeepState => AttemptFailure::keep_state(error, detail),
    };
    let marked_failure = if ambiguous {
        failure.ambiguous()
    } else {
        failure
    };
    match retry_after {
        Some(wait) => marked_failure.after(wait),
        None => marked_failure,
    }
}

/// Maps a fault to the retry decision, the ambiguity flag, and any wait hint.
pub(crate) fn delivery_action(
    fault: DeliveryFault,
    policy: &RetryPolicy,
) -> (RetryDecision, bool, Option<Duration>) {
    match fault {
        DeliveryFault::Timeout | DeliveryFault::ServerError => (RetryDecision::Stop, true, None),
        DeliveryFault::Network if policy.retry_transport => (RetryDecision::Retry, false, None),
        DeliveryFault::RateLimited(wait) if policy.retry_statuses.contains(&429) => {
            (RetryDecision::Retry, false, Some(wait))
        }
        DeliveryFault::Network | DeliveryFault::RateLimited(_) | DeliveryFault::Rejected => {
            (RetryDecision::Stop, false, None)
        }
    }
}

/// Classifies a teloxide request error into a delivery fault.
fn fault_of(error: &teloxide::RequestError) -> DeliveryFault {
    match error {
        teloxide::RequestError::Network(err) if err.is_timeout() => DeliveryFault::Timeout,
        teloxide::RequestError::Network(_) => DeliveryFault::Network,
        teloxide::RequestError::RetryAfter(wait) => {
            DeliveryFault::RateLimited(wait.duration().min(Duration::from_secs(5)))
        }
        teloxide::RequestError::Api(teloxide::ApiError::Unknown(description))
            if is_server_error(description) =>
        {
            DeliveryFault::ServerError
        }
        teloxide::RequestError::Api(_)
        | teloxide::RequestError::MigrateToChatId(_)
        | teloxide::RequestError::InvalidJson { source: _, raw: _ }
        | teloxide::RequestError::Io(_) => DeliveryFault::Rejected,
    }
}

/// Whether a Telegram error description carries a 5xx status.
fn is_server_error(description: &str) -> bool {
    ["500", "502", "503", "504"]
        .iter()
        .any(|code| description.contains(*code))
}

/// Deadline for one delivery attempt, from `telegram.request_timeout_secs`.
pub(crate) fn delivery_deadline() -> time::Instant {
    time::Instant::now()
        .checked_add(Duration::from_secs(config().telegram.request_timeout_secs))
        .unwrap_or_else(time::Instant::now)
}

/// Whether Telegram rejected the message because of its HTML entities.
pub(crate) fn parse_entities_rejected(error: &teloxide::RequestError) -> bool {
    match error {
        teloxide::RequestError::Api(teloxide::ApiError::CantParseEntities(_)) => true,
        teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
            description.contains("can't parse entities")
        }
        teloxide::RequestError::Api(_)
        | teloxide::RequestError::MigrateToChatId(_)
        | teloxide::RequestError::Network(_)
        | teloxide::RequestError::InvalidJson { source: _, raw: _ }
        | teloxide::RequestError::RetryAfter(_)
        | teloxide::RequestError::Io(_) => false,
    }
}

/// Whether Telegram rejected the chat permanently rather than the payload.
pub(crate) fn permanent_chat_error(error: &teloxide::RequestError) -> bool {
    match error {
        teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
            let lowered = description.to_ascii_lowercase();
            lowered.contains("chat not found")
                || lowered.contains("bot was blocked")
                || lowered.contains("bot was kicked")
                || lowered.contains("chat_write_forbidden")
                || lowered.contains("rights to send message")
                || lowered.contains("rights to send a message")
                || lowered.contains("rights to send text message")
                || lowered.contains("need administrator rights in the channel chat")
                || lowered.contains("user is deactivated")
                || lowered.contains("initiate conversation")
                || lowered.contains("bot is not a member")
                || lowered.contains("group chat was deactivated")
                || lowered.contains("group is deactivated")
        }
        teloxide::RequestError::Api(api) => matches!(
            api,
            teloxide::ApiError::ChatNotFound
                | teloxide::ApiError::GroupDeactivated
                | teloxide::ApiError::BotBlocked
                | teloxide::ApiError::BotKicked
                | teloxide::ApiError::BotKickedFromSupergroup
                | teloxide::ApiError::BotKickedFromChannel
                | teloxide::ApiError::NotEnoughRightsToPostMessages
                | teloxide::ApiError::UserDeactivated
                | teloxide::ApiError::CantInitiateConversation
                | teloxide::ApiError::CantTalkWithBots
        ),
        teloxide::RequestError::MigrateToChatId(_) => true,
        teloxide::RequestError::Network(_)
        | teloxide::RequestError::InvalidJson { source: _, raw: _ }
        | teloxide::RequestError::RetryAfter(_)
        | teloxide::RequestError::Io(_) => false,
    }
}

/// Logs one failed delivery with its timeout and connect flags.
pub(crate) fn log_send_failure(message: &'static str, error: &teloxide::RequestError) {
    tracing::warn!(
        timeout = matches!(error, teloxide::RequestError::Network(err) if err.is_timeout()),
        connect = matches!(error, teloxide::RequestError::Network(err) if err.is_connect()),
        "{message}"
    );
}

/// Converts bare newlines outside `<pre>...</pre>` into `<br>\n` so Bot API's
/// `sendRichMessage` HTML parser does not collapse prose lines into spaces.
fn preserve_rich_linebreaks(html: &str) -> String {
    let mut out = String::with_capacity(html.len().saturating_add(32));
    let mut rest = html;
    while let Some(pre_start) = rest.find("<pre>") {
        let before = rest.get(..pre_start).unwrap_or("");
        out.push_str(&before.replace('\n', "<br>\n"));
        let from_pre = rest.get(pre_start..).unwrap_or("");
        if let Some(pre_end) = from_pre.find("</pre>") {
            let end = pre_end.saturating_add("</pre>".len());
            out.push_str(from_pre.get(..end).unwrap_or(""));
            rest = from_pre.get(end..).unwrap_or("");
        } else {
            out.push_str(from_pre);
            return out;
        }
    }
    out.push_str(&rest.replace('\n', "<br>\n"));
    out
}

/// Outcome of a non-reply scheduled delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlainDelivery {
    /// First Telegram message id written to the chat.
    pub message_id: Option<i32>,
    /// Telegram permanently rejected the chat (kicked, blocked, not found).
    pub permanent_failure: bool,
    /// Whether the whole text reached the chat.
    pub complete: bool,
    /// Delivered prefix when `complete` is false.
    pub delivered_text: String,
}

/// Outcome of one multi-chunk text delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextDelivery {
    /// First delivered message and the telegraph teaser, when any.
    pub first: Option<(i32, Option<String>)>,
    /// Telegram permanently rejected the chat.
    pub permanent: bool,
    /// Whether every chunk reached the chat.
    pub complete: bool,
    /// Text that actually reached the chat when `complete` is false.
    pub delivered_text: String,
    /// Telegram definitively rejected the selected reply anchor as missing;
    /// nothing was sent and the caller may retry on the current message.
    pub target_missing: bool,
}

/// Where and how one reply text delivery anchors its first message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReplyOptions {
    /// Reply target, when the delivery should carry `reply_parameters`.
    pub reply_to: Option<MessageId>,
    /// Whether Telegram may send without the target (normal current replies).
    /// A selected old message is strict: missing targets must not silently send.
    pub allow_missing: bool,
    /// Current forum topic of the triggering message, kept for every chunk.
    pub thread_id: Option<i32>,
}

/// Builds reply parameters with the requested missing-target behavior.
fn reply_parameters(reply_to: MessageId, allow_missing: bool) -> ReplyParameters {
    let parameters = ReplyParameters::new(reply_to);
    if allow_missing {
        parameters.allow_sending_without_reply()
    } else {
        parameters
    }
}

/// Whether Telegram definitively rejected a reply target as not found.
fn reply_target_missing(error: &teloxide::RequestError) -> bool {
    match error {
        teloxide::RequestError::Api(teloxide::ApiError::MessageToReplyNotFound) => true,
        teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
            let lowered = description.to_ascii_lowercase();
            lowered.contains("message to be replied not found")
                || lowered.contains("reply message not found")
                || lowered.contains("replied message not found")
        }
        teloxide::RequestError::Api(_)
        | teloxide::RequestError::MigrateToChatId(_)
        | teloxide::RequestError::Network(_)
        | teloxide::RequestError::InvalidJson { source: _, raw: _ }
        | teloxide::RequestError::RetryAfter(_)
        | teloxide::RequestError::Io(_) => false,
    }
}

/// Outcome of one rich-message delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RichOutcome {
    /// Delivered as a rich message with this message id.
    Sent(i32),
    /// Telegram definitively rejected the selected reply target as missing.
    TargetMissing,
    /// Definitively rejected; the caller may fall back.
    Failed,
    /// The outcome is unknown; the caller must not resend.
    Ambiguous,
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn rich_once(
    _ctx: AttemptCtx<'_>,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    options: ReplyOptions,
    html: &str,
    markup: &Option<InlineKeyboardMarkup>,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let payload = SendRichMessage {
        chat_id,
        message_thread_id: options.thread_id,
        rich_message: InputRichMessage {
            html: html.to_owned(),
        },
        reply_parameters: options
            .reply_to
            .map(|id| reply_parameters(id, options.allow_missing)),
        reply_markup: markup.clone(),
        disable_notification: true,
    };
    JsonRequest::new(bot.clone(), payload)
        .await
        .map_err(delivery_failure)
}

/// Sends one rich message and reports whether Telegram rejected the chat.
async fn send_rich_outcome(
    bot: &Bot,
    chat_id: ChatId,
    options: ReplyOptions,
    text: &str,
    markup: Option<InlineKeyboardMarkup>,
) -> (RichOutcome, bool) {
    let raw_html = render_telegram_html(text).unwrap_or_else(|| escape_html(text));
    let html = preserve_rich_linebreaks(&raw_html);
    match rich_once(delivery_deadline(), bot, chat_id, options, &html, &markup).await {
        Ok(message) => (RichOutcome::Sent(message.id.0), false),
        Err(failure) if failure.ambiguous => {
            log_send_failure(
                "sendRichMessage outcome unknown, not falling back to sendMessage",
                &failure.error,
            );
            (RichOutcome::Ambiguous, false)
        }
        Err(failure)
            if options.reply_to.is_some()
                && !options.allow_missing
                && reply_target_missing(&failure.error) =>
        {
            log_send_failure("sendRichMessage reply target missing", &failure.error);
            (RichOutcome::TargetMissing, false)
        }
        Err(failure) => {
            let permanent = permanent_chat_error(&failure.error);
            log_send_failure(
                if permanent {
                    "sendRichMessage permanently rejected the chat, not falling back"
                } else {
                    "sendRichMessage failed, falling back to sendMessage"
                },
                &failure.error,
            );
            (RichOutcome::Failed, permanent)
        }
    }
}

/// Where a reply is delivered: a normal chat reply or an unattended plain one.
enum ReplyDestination {
    /// Normal reply anchored to the triggering message or a selected old one.
    Chat(ReplyOptions),
    /// Scheduled reply without `reply_to` or `telegra.ph` publishing.
    Plain,
}

impl ReplyDestination {
    /// Returns the reply options and whether publishing is allowed.
    const fn parts(self) -> (ReplyOptions, bool) {
        match self {
            Self::Chat(options) => (options, true),
            Self::Plain => (
                ReplyOptions {
                    reply_to: None,
                    allow_missing: false,
                    thread_id: None,
                },
                false,
            ),
        }
    }
}

/// Sends the reply text rich-first, then falls back to `telegra.ph` publishing
/// and line-aware chunking within `chat.reply_max_chars`.
///
/// Returns the first message id plus the `telegra.ph` teaser when publishing
/// happened, the completion flag, and the delivered prefix when incomplete, so
/// the caller records exactly what the chat saw.
#[cfg(test)]
pub(crate) async fn deliver_reply_text(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> TextDelivery {
    deliver_reply_text_with_options(
        bot,
        chat_id,
        ReplyOptions {
            reply_to: Some(reply_to),
            allow_missing: true,
            thread_id: None,
        },
        prompt,
        skip_text,
        markup,
        reply,
    )
    .await
}

/// Sends the reply text with explicit anchor, missing-target and topic options.
pub(crate) async fn deliver_reply_text_with_options(
    bot: &Bot,
    chat_id: ChatId,
    options: ReplyOptions,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> TextDelivery {
    deliver_reply_text_inner(
        bot,
        chat_id,
        ReplyDestination::Chat(options),
        prompt,
        skip_text,
        markup,
        reply,
    )
    .await
}

/// Delivers one unattended scheduled reply without `reply_to` or `telegra.ph`.
pub(crate) async fn deliver_plain_reply(
    bot: &Bot,
    chat_id: ChatId,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> PlainDelivery {
    let delivery = deliver_reply_text_inner(
        bot,
        chat_id,
        ReplyDestination::Plain,
        prompt,
        skip_text,
        markup,
        reply,
    )
    .await;
    PlainDelivery {
        message_id: delivery.first.map(|(id, _)| id),
        permanent_failure: delivery.permanent,
        complete: delivery.complete,
        delivered_text: delivery.delivered_text,
    }
}

/// Tries one rich delivery; `None` means fall through to plain chunks.
async fn try_rich_delivery(
    bot: &Bot,
    chat_id: ChatId,
    options: ReplyOptions,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> Option<TextDelivery> {
    if skip_text || !prefer_rich(prompt, &reply.text) {
        return None;
    }
    let (outcome, permanent) = send_rich_outcome(bot, chat_id, options, &reply.text, markup).await;
    match outcome {
        RichOutcome::Sent(id) => Some(TextDelivery {
            first: Some((id, None)),
            permanent: false,
            complete: true,
            delivered_text: String::new(),
            target_missing: false,
        }),
        RichOutcome::TargetMissing => Some(TextDelivery {
            first: None,
            permanent: false,
            complete: false,
            delivered_text: String::new(),
            target_missing: true,
        }),
        RichOutcome::Ambiguous => Some(TextDelivery {
            first: None,
            permanent: false,
            complete: false,
            delivered_text: String::new(),
            target_missing: false,
        }),
        RichOutcome::Failed if permanent => Some(TextDelivery {
            first: None,
            permanent: true,
            complete: false,
            delivered_text: String::new(),
            target_missing: false,
        }),
        RichOutcome::Failed => None,
    }
}

/// Shared delivery path parameterized by the reply destination.
async fn deliver_reply_text_inner(
    bot: &Bot,
    chat_id: ChatId,
    destination: ReplyDestination,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> TextDelivery {
    let (options, publish) = destination.parts();
    if let Some(delivered) = try_rich_delivery(
        bot,
        chat_id,
        options,
        prompt,
        skip_text,
        markup.clone(),
        reply,
    )
    .await
    {
        return delivered;
    }
    let mut out = None;
    let mut chunks = if skip_text {
        Vec::new()
    } else {
        // Feature replies never leave for `telegra.ph`; they stay in the chat.
        if publish && !reply.proposed_feature {
            out = telegraph::maybe_publish_reply(prompt, &reply.text).await;
        }
        split_message(out.as_deref().unwrap_or(&reply.text))
    };
    if chunks.is_empty() && markup.is_some() {
        chunks.push("жми кнопку".to_owned());
    }
    let mut first_id = None;
    let mut delivered_chunks = 0_usize;
    let mut complete = true;
    for (index, chunk) in chunks.iter().enumerate() {
        let chunk_markup = (index == 0).then(|| markup.clone()).flatten();
        let outcome =
            send_chunk_outcome(bot, chat_id, options, chunk, index == 0, chunk_markup).await;
        if outcome.target_missing {
            return TextDelivery {
                first: first_id.map(|id| (id, out)),
                permanent: false,
                complete: false,
                delivered_text: delivered_prefix(&chunks, delivered_chunks),
                target_missing: true,
            };
        }
        if outcome.permanent {
            return TextDelivery {
                first: first_id.map(|id| (id, out)),
                permanent: true,
                complete: false,
                delivered_text: delivered_prefix(&chunks, delivered_chunks),
                target_missing: false,
            };
        }
        let Some(id) = outcome.id else {
            complete = false;
            break;
        };
        if first_id.is_none() {
            first_id = Some(id);
        }
        delivered_chunks = delivered_chunks.saturating_add(1);
    }
    TextDelivery {
        first: first_id.map(|id| (id, out)),
        permanent: false,
        complete,
        delivered_text: if complete {
            String::new()
        } else {
            delivered_prefix(&chunks, delivered_chunks)
        },
        target_missing: false,
    }
}

/// Concatenates the chunks that were successfully delivered.
fn delivered_prefix(chunks: &[String], count: usize) -> String {
    let mut prefix = String::new();
    for chunk in chunks.iter().take(count) {
        prefix.push_str(chunk);
    }
    prefix
}

/// One `sendMessage` attempt with anchor, topic and reply markup options.
struct ChunkRequest<'msg> {
    /// Bot used for the request.
    bot: &'msg Bot,
    /// Target chat.
    chat_id: ChatId,
    /// Reply anchor, allow-missing mode and forum topic.
    options: ReplyOptions,
    /// Chunk text, HTML-escaped when `html` is set.
    text: &'msg str,
    /// Whether this is the first chunk and may carry the reply markup.
    first: bool,
    /// Inline keyboard attached to the first chunk.
    markup: &'msg Option<InlineKeyboardMarkup>,
    /// Whether `text` was rendered to Telegram HTML.
    html: bool,
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn chunk_once(
    _ctx: AttemptCtx<'_>,
    _deadline: time::Instant,
    request: &ChunkRequest<'_>,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let mut request_builder = if request.html {
        request
            .bot
            .send_message(request.chat_id, request.text.to_owned())
            .parse_mode(ParseMode::Html)
    } else {
        request
            .bot
            .send_message(request.chat_id, request.text.to_owned())
    };
    if let Some(thread_id) = request.options.thread_id {
        request_builder = request_builder.message_thread_id(ThreadId(MessageId(thread_id)));
    }
    if request.first {
        if let Some(reply_to) = request.options.reply_to {
            request_builder = request_builder
                .reply_parameters(reply_parameters(reply_to, request.options.allow_missing));
        }
        if let Some(markup) = request.markup.clone() {
            request_builder = request_builder.reply_markup(markup);
        }
    }
    request_builder
        .disable_notification(true)
        .await
        .map_err(delivery_failure)
}

/// Result of one chunk send attempt.
struct ChunkOutcome {
    /// Delivered message id, when Telegram accepted it.
    id: Option<i32>,
    /// Telegram permanently rejected the chat.
    permanent: bool,
    /// Strict reply target was definitively rejected as missing.
    target_missing: bool,
}

/// Sends one chunk, preferring Telegram HTML and retrying without `parse_mode`
/// when Telegram rejects the entities.
async fn send_chunk_outcome(
    bot: &Bot,
    chat_id: ChatId,
    options: ReplyOptions,
    chunk: &str,
    first: bool,
    markup: Option<InlineKeyboardMarkup>,
) -> ChunkOutcome {
    let deadline = delivery_deadline();
    let strict_target = options.reply_to.is_some() && !options.allow_missing;
    if let Some(html) = render_telegram_html(chunk) {
        let request = ChunkRequest {
            bot,
            chat_id,
            options,
            text: &html,
            first,
            markup: &markup,
            html: true,
        };
        match chunk_once(deadline, &request).await {
            Ok(message) => {
                return ChunkOutcome {
                    id: Some(message.id.0),
                    permanent: false,
                    target_missing: false,
                };
            }
            Err(failure) if !failure.ambiguous && parse_entities_rejected(&failure.error) => {}
            Err(failure) if strict_target && reply_target_missing(&failure.error) => {
                log_send_failure("sendMessage HTML reply target missing", &failure.error);
                return ChunkOutcome {
                    id: None,
                    permanent: false,
                    target_missing: true,
                };
            }
            Err(failure) => {
                log_send_failure("sendMessage HTML failed", &failure.error);
                return ChunkOutcome {
                    id: None,
                    permanent: permanent_chat_error(&failure.error),
                    target_missing: false,
                };
            }
        }
    }
    let request = ChunkRequest {
        bot,
        chat_id,
        options,
        text: chunk,
        first,
        markup: &markup,
        html: false,
    };
    match chunk_once(deadline, &request).await {
        Ok(message) => ChunkOutcome {
            id: Some(message.id.0),
            permanent: false,
            target_missing: false,
        },
        Err(failure) if strict_target && reply_target_missing(&failure.error) => {
            log_send_failure("sendMessage plain reply target missing", &failure.error);
            ChunkOutcome {
                id: None,
                permanent: false,
                target_missing: true,
            }
        }
        Err(failure) => {
            log_send_failure("sendMessage plain failed", &failure.error);
            ChunkOutcome {
                id: None,
                permanent: permanent_chat_error(&failure.error),
                target_missing: false,
            }
        }
    }
}

/// Sends one chunk, preferring Telegram HTML and retrying without `parse_mode`
/// when Telegram rejects the entities.
pub(crate) async fn send_chat_chunk(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    thread_id: Option<i32>,
    chunk: &str,
    first: bool,
    markup: Option<InlineKeyboardMarkup>,
) -> Option<i32> {
    send_chunk_outcome(
        bot,
        chat_id,
        ReplyOptions {
            reply_to: Some(reply_to),
            allow_missing: true,
            thread_id,
        },
        chunk,
        first,
        markup,
    )
    .await
    .id
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn quiet_once(
    _ctx: AttemptCtx<'_>,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    bot.send_message(chat_id, text.to_owned())
        .disable_notification(true)
        .await
        .map(|_| ())
        .map_err(delivery_failure)
}

/// Sends a non-reply notification or diagnostic message with
/// `disable_notification`.
pub(crate) async fn send_quiet_message(
    bot: &Bot,
    chat_id: ChatId,
    text: impl Into<String>,
) -> bool {
    let message = text.into();
    quiet_once(delivery_deadline(), bot, chat_id, &message)
        .await
        .is_ok()
}
