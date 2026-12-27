use crate::retryable;
use crate::*;
use core::mem;
use teloxide::types::ThreadId;
use tracing::Instrument as _;

/// Telegram anchor for one sticker send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StickerAnchor {
    /// Message the sticker replies to.
    pub reply_to: MessageId,
    /// Whether Telegram may deliver without the reply target.
    pub allow_missing: bool,
    /// Forum topic to keep the sticker in.
    pub thread_id: Option<i32>,
}

/// Sends one sticker reply attempt under the `Delivery` retry plan.
///
/// # Errors
///
/// Returns the delivery failure when Telegram rejects the sticker.
#[retryable(plan = Delivery, at_most_once)]
pub(crate) async fn sticker_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    anchor: StickerAnchor,
    file_id: &FileId,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let _: AttemptCtx<'_> = ctx;
    let _: time::Instant = deadline;
    let mut reply = ReplyParameters::new(anchor.reply_to);
    if anchor.allow_missing {
        reply = reply.allow_sending_without_reply();
    }
    let mut request = bot
        .send_sticker(chat_id, InputFile::file_id(file_id.clone()))
        .reply_parameters(reply)
        .disable_notification(true);
    if let Some(thread_id) = anchor.thread_id {
        request = request.message_thread_id(ThreadId(MessageId(thread_id)));
    }
    request.await.map_err(rich_message::delivery_failure)
}

/// Safe static classification of a failed sticker send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StickerFailure {
    /// Static category; never raw transport or Telegram text.
    pub reason: &'static str,
    /// Whether Telegram may have delivered the sticker before the failure.
    pub ambiguous: bool,
}

/// Reduces a sticker attempt failure to a log-safe static reason.
pub(crate) fn sticker_failure(failure: &AttemptFailure<teloxide::RequestError>) -> StickerFailure {
    let reason = match &failure.error {
        teloxide::RequestError::Network(err) if err.is_timeout() => "timeout",
        teloxide::RequestError::Network(err) if err.is_connect() => "connect",
        teloxide::RequestError::Network(_) => "network_unknown",
        teloxide::RequestError::InvalidJson { source: _, raw: _ } => "invalid_response",
        teloxide::RequestError::RetryAfter(_) => "rate_limit",
        teloxide::RequestError::Api(_) if failure.detail == "server error" => "server_error",
        teloxide::RequestError::Api(_)
        | teloxide::RequestError::Io(_)
        | teloxide::RequestError::MigrateToChatId(_) => "rejected",
    };
    let ambiguous = failure.ambiguous
        || matches!(
            reason,
            "timeout" | "server_error" | "network_unknown" | "invalid_response"
        );
    StickerFailure { reason, ambiguous }
}

/// Logs a failed sticker send with its safe reason and ambiguity.
pub(crate) fn log_sticker_failure(message: &Message, failure: StickerFailure) {
    tracing::warn!(
        chat_id = message.chat.id.0,
        message_id = message.id.0,
        reason = failure.reason,
        ambiguous = failure.ambiguous,
        "sticker delivery failed"
    );
}

/// Records one assistant message, ignoring storage failures.
async fn record_assistant_reply(
    pool: &SqlitePool,
    chat_id: ChatId,
    user_id: UserId,
    text: &str,
    message_id: i32,
    flags: i64,
) {
    let _record: Result<(), sqlx::Error> = record_message(
        pool,
        RecordMessage::new(
            chat_id,
            user_id.0.cast_signed(),
            "максут",
            "assistant",
            text,
        )
        .with_message_id(Some(message_id))
        .with_flags(flags),
    )
    .await;
}

/// Deterministic notice prepended when the selected old message cannot be used.
const TARGET_UNAVAILABLE_NOTE: &str = "Не удалось привязать ответ к выбранному сообщению: оригинал недоступен, отвечаю на текущий вопрос.";

/// Where the delivered answer is anchored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyAnchor {
    /// The triggering message, with the existing allow-missing behavior.
    Current,
    /// A revalidated old message in the same chat and forum topic.
    Target(MessageId),
    /// A target was selected but failed validation; answer the current message.
    Fallback,
}

impl ReplyAnchor {
    /// Only ordinary replies may publish long text to `telegra.ph`.
    pub(crate) const fn may_publish(self) -> bool {
        matches!(self, Self::Current)
    }
}

/// Reply options for one resolved anchor.
pub(crate) fn reply_options(
    anchor: ReplyAnchor,
    reply_to: MessageId,
    allow_missing: bool,
    thread_id: Option<i32>,
) -> rich_message::ReplyOptions {
    rich_message::ReplyOptions {
        reply_to: Some(reply_to),
        allow_missing,
        thread_id,
        publish: anchor.may_publish(),
    }
}

/// Prepends the deterministic unavailable-target notice without touching the
/// model text when it is empty.
fn prepend_target_note(text: &mut String) {
    if text.trim().is_empty() {
        text.push_str(TARGET_UNAVAILABLE_NOTE);
        return;
    }
    let mut combined = String::with_capacity(
        TARGET_UNAVAILABLE_NOTE
            .len()
            .saturating_add(2)
            .saturating_add(text.len()),
    );
    combined.push_str(TARGET_UNAVAILABLE_NOTE);
    combined.push_str("\n\n");
    combined.push_str(text);
    *text = combined;
}

/// Delivers a prepared chat reply: sticker, text, attachments, then followup.
///
/// A `stub` (the thought-cloud placeholder) is replaced by the first text chunk
/// instead of a second message; a turn that produces nothing visible closes it.
pub(crate) async fn deliver_chat_reply(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    chat: &ChatConfig,
    followup: bool,
    mut reply: ChatReply,
    stub: Option<MessageId>,
) {
    if deliver_pass(bot, message, cfg, followup, &reply, stub).await {
        return;
    }
    let thread_id = reply_target::message_thread_id(message);
    let topic_key = reply_target::topic_key(message);
    let anchor = resolve_reply_anchor(cfg, message, topic_key, &mut reply).await;
    // Editing the stub cannot change its reply anchor, so a chosen target gets
    // a fresh message in the selected position while the stub is removed.
    if matches!(anchor, ReplyAnchor::Target(_)) && stub.is_some() {
        chat_stub::discard(bot, message.chat.id, stub).await;
    }
    let sticker_delivered =
        deliver_sticker_with_incident(bot, message, cfg, &reply, anchor, thread_id).await;
    let mut delivered = sticker_delivered;
    let delivered_text_present =
        deliver_text_for_anchor(bot, message, cfg, &mut reply, anchor, stub, thread_id).await;
    if delivered_text_present {
        delivered = true;
    }
    let attachments = mem::take(&mut reply.attachments);
    if !attachments.is_empty() {
        delivered = true;
        spawn_attachments(bot, message, chat, attachments);
    }
    settle_followup(message, chat, followup, delivered, &reply).await;
    chat_reply_delivered(&reply, delivered, delivered_text_present, sticker_delivered);
}

/// Resolves the selected target row to a Telegram message id for this turn.
async fn resolve_reply_anchor(
    cfg: &Settings,
    message: &Message,
    topic_key: reply_target::TopicKey,
    reply: &mut ChatReply,
) -> ReplyAnchor {
    let anchor = match reply.reply_target.take() {
        None => ReplyAnchor::Current,
        Some(row_id) => match reply_target::resolve(
            &cfg.database,
            message.chat.id,
            message.id.0,
            topic_key,
            row_id,
        )
        .await
        {
            Ok(target) => ReplyAnchor::Target(target),
            Err(error) => {
                tracing::info!(reason = error.message(), "chat reply target unavailable");
                ReplyAnchor::Fallback
            }
        },
    };
    if matches!(anchor, ReplyAnchor::Fallback) {
        prepend_target_note(&mut reply.text);
    }
    anchor
}

/// Sends the reply text for the resolved anchor, retrying once on the current
/// message when Telegram reports the chosen old message missing.
async fn deliver_text_for_anchor(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &mut ChatReply,
    anchor: ReplyAnchor,
    stub: Option<MessageId>,
    thread_id: Option<i32>,
) -> bool {
    match anchor {
        ReplyAnchor::Target(target) => {
            let delivery = deliver_text_to(
                bot,
                message,
                cfg,
                reply,
                reply_options(anchor, target, false, thread_id),
            )
            .await;
            if delivery.target_missing && delivery.first.is_none() {
                tracing::info!("chat reply target missing at send; replying to current message");
                prepend_target_note(&mut reply.text);
                deliver_text_to(
                    bot,
                    message,
                    cfg,
                    reply,
                    reply_options(anchor, message.id, true, thread_id),
                )
                .await
                .first
                .is_some()
            } else {
                delivery.first.is_some()
            }
        }
        ReplyAnchor::Current | ReplyAnchor::Fallback => {
            deliver_text_with_stub(bot, message, cfg, reply, anchor, stub, thread_id).await
        }
    }
}

/// Handles a PASS reply, which is delivered only when it keeps a followup
/// window or an explicitly addressed group turn active. Returns whether the
/// delivery stage is finished.
async fn deliver_pass(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    followup: bool,
    reply: &ChatReply,
    stub: Option<MessageId>,
) -> bool {
    let pass = (reply.pass || is_pass_reply(&reply.text))
        && reply.sticker.is_none()
        && reply.decision.is_none();
    if !pass {
        return false;
    }
    let keeps_address = !message.chat.is_private()
        && (followup || addressing::reply_to_bot(message, &cfg.bot_username));
    if keeps_address {
        attachment_send::cleanup(&reply.attachments).await;
        chat_stub::discard(bot, message.chat.id, stub).await;
        tracing::debug!("PASS reply delivered silently");
        return true;
    }
    if followup {
        attachment_send::cleanup(&reply.attachments).await;
        chat_stub::discard(bot, message.chat.id, stub).await;
        tracing::debug!("followup PASS, nothing delivered");
        return true;
    }
    false
}

/// Delivers the reply text, using the stub as the first chunk when possible.
async fn deliver_text_with_stub(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    anchor: ReplyAnchor,
    stub: Option<MessageId>,
    thread_id: Option<i32>,
) -> bool {
    if let Some(id) = stub
        && can_edit_text(reply)
        && deliver_edited_text(bot, message, cfg, reply, id, thread_id).await
    {
        return true;
    }
    if stub.is_some() {
        chat_stub::discard(bot, message.chat.id, stub).await;
    }
    deliver_text_to(
        bot,
        message,
        cfg,
        reply,
        reply_options(anchor, message.id, true, thread_id),
    )
    .await
    .first
    .is_some()
}

/// Whether the reply can replace the stub: text only, no buttons, and not a
/// PASS placeholder.
fn can_edit_text(reply: &ChatReply) -> bool {
    !is_pass_reply(&reply.text) && reply.decision.is_none() && !reply.text.trim().is_empty()
}

/// Edits the stub to the first text chunk and sends any remaining chunks as
/// ordinary follow-up messages, then records the assistant reply once.
async fn deliver_edited_text(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    stub: MessageId,
    thread_id: Option<i32>,
) -> bool {
    let chunks = split_message(&reply.text);
    let Some(first) = chunks.first() else {
        return false;
    };
    if !message_edit::edit_chat_chunk(bot, message.chat.id, stub, first).await {
        return false;
    }
    for chunk in chunks.iter().skip(1) {
        let _sent: Option<i32> = rich_message::send_chat_chunk(
            bot,
            message.chat.id,
            message.id,
            thread_id,
            chunk,
            false,
            None,
        )
        .await;
    }
    let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
    record_assistant_reply(
        &cfg.database,
        message.chat.id,
        user_id,
        &reply.text,
        stub.0,
        0,
    )
    .await;
    true
}

/// Sends the sticker at the resolved anchor and records a requested sticker
/// that never arrived.
async fn deliver_sticker_with_incident(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    anchor: ReplyAnchor,
    thread_id: Option<i32>,
) -> bool {
    let Some(file_id) = &reply.sticker else {
        return false;
    };
    let sticker_anchor = match anchor {
        ReplyAnchor::Target(target) => StickerAnchor {
            reply_to: target,
            allow_missing: false,
            thread_id,
        },
        ReplyAnchor::Current => StickerAnchor {
            reply_to: message.id,
            allow_missing: true,
            thread_id,
        },
        ReplyAnchor::Fallback => {
            let failure = StickerFailure {
                reason: "target_unavailable",
                ambiguous: false,
            };
            log_sticker_failure(message, failure);
            record_sticker_incident(cfg, message, failure).await;
            return false;
        }
    };
    let deadline = rich_message::delivery_deadline();
    match sticker_once(deadline, bot, message.chat.id, sticker_anchor, file_id).await {
        Ok(sent) => {
            let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
            record_assistant_reply(
                &cfg.database,
                message.chat.id,
                user_id,
                "[стикер]",
                sent.id.0,
                FLAG_JUNK,
            )
            .await;
            true
        }
        Err(attempt_failure) => {
            let failure = sticker_failure(&attempt_failure);
            log_sticker_failure(message, failure);
            record_sticker_incident(cfg, message, failure).await;
            false
        }
    }
}

/// Records a requested sticker that did not reach the chat.
async fn record_sticker_incident(cfg: &Settings, message: &Message, failure: StickerFailure) {
    let detail = if failure.ambiguous {
        "unknown"
    } else {
        failure.reason
    };
    chat_incidents::record(
        &cfg.database,
        chat_incidents::Incident {
            chat_id: message.chat.id.0,
            message_id: message.id.0,
            kind: "sticker_nothing_delivered",
            detail,
            value: i64::from(message.id.0),
        },
    )
    .await;
}

/// Sends the reply text with the given anchor options and records what was
/// published.
async fn deliver_text_to(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    options: rich_message::ReplyOptions,
) -> rich_message::TextDelivery {
    let markup = reply
        .decision
        .as_ref()
        .and_then(self_improve::decision_markup);
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let skip_text = is_pass_reply(&reply.text);
    let delivered = rich_message::deliver_reply_text_with_options(
        bot,
        message.chat.id,
        options,
        prompt,
        skip_text,
        markup,
        reply,
    )
    .await;
    let Some((message_id, output)) = delivered.first.as_ref() else {
        return delivered;
    };
    let record = match output.as_deref() {
        Some(published) => published,
        None if reply.text.trim().is_empty() => "жми кнопку",
        None if !delivered.complete => delivered.delivered_text.as_str(),
        None => &reply.text,
    };
    let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
    record_assistant_reply(
        &cfg.database,
        message.chat.id,
        user_id,
        record,
        *message_id,
        0,
    )
    .await;
    delivered
}

/// Sends attachment files from a detached task so the chat lock is released.
fn spawn_attachments(
    bot: &Bot,
    message: &Message,
    chat: &ChatConfig,
    attachments: Vec<research_attachments::ResearchAttachment>,
) {
    let task_bot = bot.clone();
    let fetcher = Arc::clone(&chat.attachment_fetcher);
    let chat_id = message.chat.id;
    let reply_to = message.id;
    let thread_id = reply_target::message_thread_id(message);
    let span = tracing::info_span!(
        "send_attachments",
        chat_id = chat_id.0,
        reply_to = reply_to.0
    );
    drop(tokio::spawn(
        async move {
            let started = time::Instant::now();
            let count = attachments.len();
            let report =
                attachment_send::send(&task_bot, chat_id, &attachments, fetcher.as_ref()).await;
            tracing::info!(
                count,
                sent = report.sent,
                failed = report.failed,
                elapsed_ms = elapsed_ms(started),
                "attachments finished"
            );
            if report.failed > 0 {
                let note = format!("не удалось приложить файлов: {}", report.failed);
                let _sent: Option<i32> = rich_message::send_chat_chunk(
                    &task_bot, chat_id, reply_to, thread_id, &note, true, None,
                )
                .await;
            }
        }
        .instrument(span),
    ));
}

/// Clears or refreshes the followup window after a delivery.
async fn settle_followup(
    message: &Message,
    chat: &ChatConfig,
    followup: bool,
    delivered: bool,
    reply: &ChatReply,
) {
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let sender = message.from.as_ref().map(|user| user.id);
    if is_stop_followup(prompt) && (followup || prompt.split_whitespace().count() <= 7) {
        chat.clear_followup_for(message.chat.id, sender).await;
        return;
    }
    if delivered && !reply.initiative && !reply.pass {
        let _: bool = chat
            .note_reply_after(message.chat.id, sender, reply.started_at)
            .await;
    }
}

/// The honest error text for a failed turn, shared by the new-message and the
/// stub-edit paths.
fn failure_detail(reason: &str) -> String {
    reason.strip_prefix("http_").map_or_else(
        || {
            reason.strip_prefix("tools:").map_or_else(
                || match reason {
                    "tools" => "кончился лимит шагов инструментов".to_owned(),
                    "timeout" => "ллмка отвалилась по таймауту".to_owned(),
                    "markup" => {
                        "модель вернула только разметку вызова инструмента вместо ответа".to_owned()
                    }
                    "empty" => "модель вернула пустой ответ".to_owned(),
                    "rejected" => "ллмка отклонила запрос".to_owned(),
                    "model" => "ллмка вернула некорректный ответ".to_owned(),
                    _ if reason.starts_with("context:") => {
                        "не удалось загрузить контекст чата".to_owned()
                    }
                    _ => "внутренняя ошибка".to_owned(),
                },
                |rounds| format!("кончился лимит шагов инструментов ({rounds})"),
            )
        },
        |code| format!("ллмка вернула ошибку {code}"),
    )
}

/// Returns the user-facing error text for a failed turn.
pub(crate) fn turn_error_text(private: bool, reason: &str) -> String {
    let detail = failure_detail(reason);
    if private {
        format!("Не получилось ответить: {detail}, попробуй ещё раз.")
    } else {
        format!("{detail}, повтори ещё раз")
    }
}

/// Sends the user-facing failure text for a turn as a new reply.
pub(crate) async fn send_turn_error_reply(
    bot: &Bot,
    message: &Message,
    followup: bool,
    reason: &str,
) {
    if !message.chat.is_private() && followup {
        return;
    }
    let msg = turn_error_text(message.chat.is_private(), reason);
    let _sent: Option<i32> = rich_message::send_chat_chunk(
        bot,
        message.chat.id,
        message.id,
        reply_target::message_thread_id(message),
        &msg,
        true,
        None,
    )
    .await;
}
