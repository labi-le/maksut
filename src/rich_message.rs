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
use teloxide::types::InlineKeyboardMarkup;

/// Payload of Bot API `sendRichMessage`.
#[derive(serde::Serialize)]
struct SendRichMessage {
    /// Target chat.
    chat_id: ChatId,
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
fn parse_entities_rejected(error: &teloxide::RequestError) -> bool {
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

/// Logs one failed delivery with its timeout and connect flags.
fn log_send_failure(message: &'static str, error: &teloxide::RequestError) {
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

/// Outcome of one rich-message delivery attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RichOutcome {
    /// Delivered as a rich message with this message id.
    Sent(i32),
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
    _ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    html: &str,
    markup: &Option<InlineKeyboardMarkup>,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let payload = SendRichMessage {
        chat_id,
        rich_message: InputRichMessage {
            html: html.to_owned(),
        },
        reply_parameters: Some(ReplyParameters::new(reply_to).allow_sending_without_reply()),
        reply_markup: markup.clone(),
        disable_notification: true,
    };
    JsonRequest::new(bot.clone(), payload)
        .await
        .map_err(delivery_failure)
}

/// Sends one reply through `sendRichMessage`, classifying a failure for the caller.
pub(crate) async fn send_rich_reply(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    text: &str,
    markup: Option<InlineKeyboardMarkup>,
) -> RichOutcome {
    let raw_html = render_telegram_html(text).unwrap_or_else(|| escape_html(text));
    let html = preserve_rich_linebreaks(&raw_html);
    match rich_once(delivery_deadline(), bot, chat_id, reply_to, &html, &markup).await {
        Ok(message) => RichOutcome::Sent(message.id.0),
        Err(failure) if failure.ambiguous => {
            log_send_failure(
                "sendRichMessage outcome unknown, not falling back to sendMessage",
                &failure.error,
            );
            RichOutcome::Ambiguous
        }
        Err(failure) => {
            log_send_failure(
                "sendRichMessage failed, falling back to sendMessage",
                &failure.error,
            );
            RichOutcome::Failed
        }
    }
}

/// Sends the reply text rich-first, then falls back to `telegra.ph` publishing
/// and line-aware chunking within `chat.reply_max_chars`.
///
/// Returns the first message id plus the `telegra.ph` teaser when publishing
/// happened, so the caller records exactly what the chat saw.
pub(crate) async fn deliver_reply_text(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    prompt: &str,
    skip_text: bool,
    markup: Option<InlineKeyboardMarkup>,
    reply: &ChatReply,
) -> Option<(i32, Option<String>)> {
    if !skip_text && prefer_rich(prompt, &reply.text) {
        match send_rich_reply(bot, chat_id, reply_to, &reply.text, markup.clone()).await {
            RichOutcome::Sent(id) => return Some((id, None)),
            RichOutcome::Ambiguous => return None,
            RichOutcome::Failed => {}
        }
    }
    let mut out = None;
    let mut chunks = if skip_text {
        Vec::new()
    } else {
        // Feature replies never leave for `telegra.ph`; they stay in the chat.
        if !reply.proposed_feature {
            out = telegraph::maybe_publish_reply(prompt, &reply.text).await;
        }
        split_message(out.as_deref().unwrap_or(&reply.text))
    };
    if chunks.is_empty() && markup.is_some() {
        chunks.push("жми кнопку".to_owned());
    }
    let mut first_id = None;
    for (index, chunk) in chunks.iter().enumerate() {
        let chunk_markup = (index == 0).then(|| markup.clone()).flatten();
        if let Some(id) =
            send_chat_chunk(bot, chat_id, reply_to, chunk, index == 0, chunk_markup).await
            && first_id.is_none()
        {
            first_id = Some(id);
        }
    }
    first_id.map(|id| (id, out))
}

/// One `sendMessage` attempt with optional HTML parsing and reply markup.
struct ChunkRequest<'msg> {
    /// Bot used for the request.
    bot: &'msg Bot,
    /// Target chat.
    chat_id: ChatId,
    /// Message this chunk replies to.
    reply_to: MessageId,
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
    _ctx: AttemptCtx,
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
    if request.first {
        request_builder = request_builder
            .reply_parameters(ReplyParameters::new(request.reply_to).allow_sending_without_reply());
        if let Some(markup) = request.markup.clone() {
            request_builder = request_builder.reply_markup(markup);
        }
    }
    request_builder
        .disable_notification(true)
        .await
        .map_err(delivery_failure)
}

/// Sends one chunk, preferring Telegram HTML and retrying without `parse_mode`
/// when Telegram rejects the entities.
pub(crate) async fn send_chat_chunk(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    chunk: &str,
    first: bool,
    markup: Option<InlineKeyboardMarkup>,
) -> Option<i32> {
    let deadline = delivery_deadline();
    if let Some(html) = render_telegram_html(chunk) {
        let request = ChunkRequest {
            bot,
            chat_id,
            reply_to,
            text: &html,
            first,
            markup: &markup,
            html: true,
        };
        match chunk_once(deadline, &request).await {
            Ok(message) => return Some(message.id.0),
            Err(failure) if !failure.ambiguous && parse_entities_rejected(&failure.error) => {}
            Err(failure) => {
                log_send_failure("sendMessage HTML failed", &failure.error);
                return None;
            }
        }
    }
    let request = ChunkRequest {
        bot,
        chat_id,
        reply_to,
        text: chunk,
        first,
        markup: &markup,
        html: false,
    };
    match chunk_once(deadline, &request).await {
        Ok(message) => Some(message.id.0),
        Err(failure) => {
            log_send_failure("sendMessage plain failed", &failure.error);
            None
        }
    }
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn edit_once(
    _ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
    html: bool,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    let request = bot.edit_message_text(chat_id, message_id, text.to_owned());
    let request_with_mode = if html {
        request.parse_mode(ParseMode::Html)
    } else {
        request
    };
    request_with_mode
        .await
        .map(|_| ())
        .map_err(delivery_failure)
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn edit_inline_once(
    _ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    inline_message_id: &str,
    text: &str,
    html: bool,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    let request = bot.edit_message_text_inline(inline_message_id, text.to_owned());
    let request_with_mode = if html {
        request.parse_mode(ParseMode::Html)
    } else {
        request
    };
    request_with_mode
        .await
        .map(|_| ())
        .map_err(delivery_failure)
}

/// Edits one bot message to `text`, rendering Telegram HTML and retrying
/// without `parse_mode` when the entities are rejected. Returns whether the
/// message now carries the text.
pub(crate) async fn edit_chat_chunk(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
) -> bool {
    let clamped = edit_text(text);
    let deadline = delivery_deadline();
    if let Some(html) = render_telegram_html(&clamped) {
        match edit_once(deadline, bot, chat_id, message_id, &html, true).await {
            Ok(()) => return true,
            Err(failure) if !failure.ambiguous && parse_entities_rejected(&failure.error) => {}
            Err(failure) => {
                log_send_failure("editMessageText HTML failed", &failure.error);
                return false;
            }
        }
    }
    match edit_once(deadline, bot, chat_id, message_id, &clamped, false).await {
        Ok(()) => true,
        Err(failure) => {
            log_send_failure("editMessageText plain failed", &failure.error);
            false
        }
    }
}

/// Edits an inline message (the one Telegram sent for a chosen inline result).
/// The 48-hour edit window starts when that message was sent.
pub(crate) async fn edit_inline_text(bot: &Bot, inline_message_id: &str, text: &str) -> bool {
    let clamped = edit_text(text);
    let deadline = delivery_deadline();
    if let Some(html) = render_telegram_html(&clamped) {
        match edit_inline_once(deadline, bot, inline_message_id, &html, true).await {
            Ok(()) => return true,
            Err(failure) if !failure.ambiguous && parse_entities_rejected(&failure.error) => {}
            Err(failure) => {
                log_send_failure("inline editMessageText HTML failed", &failure.error);
                return false;
            }
        }
    }
    match edit_inline_once(deadline, bot, inline_message_id, &clamped, false).await {
        Ok(()) => true,
        Err(failure) => {
            log_send_failure("inline editMessageText plain failed", &failure.error);
            false
        }
    }
}

/// Telegram rejects an edit above 4096 characters; the marker tells the reader
/// the answer was cut instead of ending mid-sentence in silence.
fn edit_text(text: &str) -> String {
    const EDIT_MAX_CHARS: usize = 4096;
    let mut clamped = truncate_text(text, EDIT_MAX_CHARS - 100);
    if clamped.chars().count() < text.chars().count() {
        clamped.push('…');
    }
    clamped
}

#[retryable(plan = Delivery, at_most_once)]
#[expect(
    clippy::used_underscore_binding,
    reason = "the retry wrapper forwards these parameters; the body never reads them"
)]
async fn quiet_once(
    _ctx: AttemptCtx,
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
