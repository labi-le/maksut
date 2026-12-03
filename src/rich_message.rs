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

/// Payload of Bot API `sendRichMessage`.
#[derive(serde::Serialize)]
struct SendRichMessage {
    chat_id: ChatId,
    rich_message: InputRichMessage,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_parameters: Option<ReplyParameters>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<teloxide::types::InlineKeyboardMarkup>,
    disable_notification: bool,
}

/// HTML flavour of `InputRichMessage`; rich messages accept exactly one of
/// `html`, `markdown`, or `blocks`, and replies are already rendered to
/// Telegram HTML.
#[derive(serde::Serialize)]
struct InputRichMessage {
    html: String,
}

impl teloxide::requests::Payload for SendRichMessage {
    type Output = Message;
    const NAME: &'static str = "sendRichMessage";
}

/// `true` when `text` takes the rich path: enabled by config, exceeding the
/// single-message `SendMessage` limit (`chat.reply_max_chars`), within
/// `chat.rich_max_chars`, and not an explicit article request (those keep going
/// to `telegra.ph`). Replies that fit `chat.reply_max_chars` use `SendMessage`
/// with `ParseMode::Html` so standard Telegram entities and line breaks survive.
pub(crate) fn prefer_rich(prompt: &str, text: &str) -> bool {
    let chat = &crate::config::config().chat;
    let len = text.chars().count();
    chat.rich_messages
        && !text.trim().is_empty()
        && len > chat.reply_max_chars
        && len <= chat.rich_max_chars
        && !crate::telegraph::explicit_article_request(prompt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryFault {
    Timeout,
    ServerError,
    Network,
    RateLimited(Duration),
    Rejected,
}

/// Classifies one delivery failure under `retry.delivery`. A timeout or a 5xx
/// may already have delivered the message, so both stay ambiguous stops and
/// `retry_statuses` cannot enable their replay; only the definitive 429 is
/// gated by the plan.
pub(crate) fn delivery_failure(
    error: teloxide::RequestError,
) -> AttemptFailure<teloxide::RequestError> {
    delivery_failure_with(&config().retry.delivery, error)
}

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
    let failure = if ambiguous {
        failure.ambiguous()
    } else {
        failure
    };
    match retry_after {
        Some(wait) => failure.after(wait),
        None => failure,
    }
}

pub(crate) fn delivery_action(
    fault: DeliveryFault,
    policy: &RetryPolicy,
) -> (RetryDecision, bool, Option<Duration>) {
    match fault {
        DeliveryFault::Timeout => (RetryDecision::Stop, true, None),
        DeliveryFault::ServerError => (RetryDecision::Stop, true, None),
        DeliveryFault::Network if policy.retry_transport => (RetryDecision::Retry, false, None),
        DeliveryFault::Network => (RetryDecision::Stop, false, None),
        DeliveryFault::RateLimited(wait) if policy.retry_statuses.contains(&429) => {
            (RetryDecision::Retry, false, Some(wait))
        }
        DeliveryFault::RateLimited(_) => (RetryDecision::Stop, false, None),
        DeliveryFault::Rejected => (RetryDecision::Stop, false, None),
    }
}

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
        | teloxide::RequestError::InvalidJson { .. }
        | teloxide::RequestError::Io(_) => DeliveryFault::Rejected,
    }
}

fn is_server_error(description: &str) -> bool {
    ["500", "502", "503", "504"]
        .iter()
        .any(|code| description.contains(*code))
}

pub(crate) fn delivery_deadline() -> time::Instant {
    time::Instant::now() + Duration::from_secs(config().telegram.request_timeout_secs)
}

fn parse_entities_rejected(error: &teloxide::RequestError) -> bool {
    match error {
        teloxide::RequestError::Api(teloxide::ApiError::CantParseEntities(_)) => true,
        teloxide::RequestError::Api(teloxide::ApiError::Unknown(description)) => {
            description.contains("can't parse entities")
        }
        teloxide::RequestError::Api(_)
        | teloxide::RequestError::MigrateToChatId(_)
        | teloxide::RequestError::Network(_)
        | teloxide::RequestError::InvalidJson { .. }
        | teloxide::RequestError::RetryAfter(_)
        | teloxide::RequestError::Io(_) => false,
    }
}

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
    let mut out = String::with_capacity(html.len() + 32);
    let mut rest = html;
    while let Some(pre_start) = rest.find("<pre>") {
        let before = rest.get(..pre_start).unwrap_or("");
        out.push_str(&before.replace('\n', "<br>\n"));
        let from_pre = rest.get(pre_start..).unwrap_or("");
        if let Some(pre_end) = from_pre.find("</pre>") {
            let end = pre_end + "</pre>".len();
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RichOutcome {
    Sent(i32),
    Failed,
    Ambiguous,
}

#[retryable(plan = Delivery, at_most_once)]
async fn rich_once(
    _ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    html: &str,
    markup: &Option<teloxide::types::InlineKeyboardMarkup>,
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
    teloxide::requests::JsonRequest::new(bot.clone(), payload)
        .await
        .map_err(delivery_failure)
}

pub(crate) async fn send_rich_reply(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    text: &str,
    markup: Option<teloxide::types::InlineKeyboardMarkup>,
) -> RichOutcome {
    let raw_html = crate::chat_text::render_telegram_html(text)
        .unwrap_or_else(|| crate::chat_text::escape_html(text));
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
/// and line-aware chunking within `chat.reply_max_chars`. Returns the first
/// message id plus the `telegra.ph` teaser when publishing happened, so the
/// caller records exactly what the chat saw.
pub(crate) async fn deliver_reply_text(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    prompt: &str,
    skip_text: bool,
    markup: Option<teloxide::types::InlineKeyboardMarkup>,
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
            out = crate::telegraph::maybe_publish_reply(prompt, &reply.text).await;
        }
        split_message(out.as_deref().unwrap_or(&reply.text))
    };
    if chunks.is_empty() && markup.is_some() {
        chunks.push("жми кнопку".to_owned());
    }
    let mut first_id = None;
    for (i, chunk) in chunks.iter().enumerate() {
        let m = (i == 0).then(|| markup.clone()).flatten();
        if let Some(id) = send_chat_chunk(bot, chat_id, reply_to, chunk, i == 0, m).await {
            first_id.get_or_insert(id);
        }
    }
    first_id.map(|id| (id, out))
}

struct ChunkRequest<'a> {
    bot: &'a Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    text: &'a str,
    first: bool,
    markup: &'a Option<teloxide::types::InlineKeyboardMarkup>,
    html: bool,
}

#[retryable(plan = Delivery, at_most_once)]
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
    markup: Option<teloxide::types::InlineKeyboardMarkup>,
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
    let text = text.into();
    quiet_once(delivery_deadline(), bot, chat_id, &text)
        .await
        .is_ok()
}
