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

/// Stored dialogue links for one interactive assistant row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AssistantLinks {
    /// Confirmed Telegram parent of the delivered message.
    reply_to: Option<i32>,
    /// Triggering inbound command message.
    trigger: Option<i32>,
    /// Forum topic scope of the row.
    thread: Option<i32>,
}

impl AssistantLinks {
    /// Builds row links from the triggering turn and confirmed receipt.
    fn for_turn(message: &Message, receipt: Option<&rich_message::MessageReceipt>) -> Self {
        Self {
            reply_to: receipt.and_then(|confirmed| confirmed.reply_to),
            trigger: Some(message.id.0),
            thread: reply_target::topic_key(message).stored(),
        }
    }
}

/// Counts archived media delivery attempts for one reply.
#[derive(Clone, Copy, Debug, Default)]
struct MediaDeliveryReport {
    /// Items confirmed by Telegram.
    delivered: usize,
    /// Items not confirmed as delivered.
    failed: usize,
    /// Whether any failed item may have reached Telegram.
    ambiguous: bool,
    /// First confirmed media message id, when any.
    first_message_id: Option<i32>,
}

/// Actual delivery result for attention and reply logging.
#[derive(Clone, Copy, Debug)]
struct DeliveryOutcome {
    /// Confirmed id of the first text, edited stub, or successful sticker.
    message_id: Option<i32>,
    /// Whether confirmed text, sticker, or archived media reached the chat.
    delivered: bool,
    /// Whether confirmed delivered text asked a question.
    asked_question: bool,
}

/// Confirmed first text delivery and the question evidence of its actual text.
#[derive(Clone, Copy, Debug)]
struct DeliveredText {
    /// Telegram id of the delivered message.
    message_id: i32,
    /// Whether the delivered text ended with a question mark.
    asked_question: bool,
}

/// Whether actually delivered reply text asks a question.
pub(crate) fn asks_question(text: &str) -> bool {
    let mut rest = text.trim_end();
    loop {
        let before = rest;
        if let Some(stripped) = rest.strip_suffix(":)").or_else(|| rest.strip_suffix(";)")) {
            rest = stripped.trim_end();
        }
        if let Some(ch) = rest.chars().next_back()
            && is_question_trailing_noise(ch)
            && let Some(stripped) = rest.strip_suffix(ch)
        {
            rest = stripped.trim_end();
        }
        if rest == before {
            break;
        }
    }
    rest.ends_with('?')
}

/// Whether `ch` is closing punctuation or a non-text symbol after a question.
fn is_question_trailing_noise(ch: char) -> bool {
    matches!(ch, ')' | ']' | '}' | '»' | '"' | '\'' | '”')
        || (!ch.is_ascii() && !ch.is_alphanumeric())
}

/// Receipt state attached to one asynchronous attachment delivery.
#[derive(Clone, Copy)]
struct AttachmentFollowup {
    /// Dialogue scope receiving the confirmed message.
    scope: chat_attention::BranchScope,
    /// Sender of the inbound message.
    sender: Option<UserId>,
    /// Whether the turn was an unsolicited intervention.
    initiative: bool,
    /// Admission time of the turn.
    since: Option<time::Instant>,
}

/// Records one assistant message, ignoring storage failures.
async fn record_assistant_reply(
    pool: &SqlitePool,
    chat_id: ChatId,
    user_id: UserId,
    text: &str,
    message_id: i32,
    flags: i64,
    links: AssistantLinks,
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
        .with_flags(flags)
        .with_thread_id(links.thread)
        .with_dialogue_links(links.reply_to, links.trigger),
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
pub(crate) const fn reply_options(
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

/// Prepends a deterministic note without discarding the model text.
fn prepend_text_note(text: &mut String, note: &str) {
    if text.trim().is_empty() {
        text.push_str(note);
        return;
    }
    let mut combined =
        String::with_capacity(note.len().saturating_add(2).saturating_add(text.len()));
    combined.push_str(note);
    combined.push_str("\n\n");
    combined.push_str(text);
    *text = combined;
}

/// Prepends the deterministic unavailable-target notice.
fn prepend_target_note(text: &mut String) {
    prepend_text_note(text, TARGET_UNAVAILABLE_NOTE);
}

/// Delivers a prepared chat reply: archived media, sticker, text, attachments,
/// then followup.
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
    mut stub: Option<rich_message::MessageReceipt>,
) {
    if deliver_pass(bot, message, cfg, followup, &reply, stub).await {
        return;
    }
    let thread_id = reply_target::message_thread_id(message);
    let topic_key = reply_target::topic_key(message);
    let selected_row = reply.reply_target;
    let selection_rejected = reply.reply_target_rejection.is_rejected() && selected_row.is_none();
    let mut anchor = resolve_reply_anchor(cfg, message, topic_key, &mut reply).await;
    let mut action_anchor = dialogue_action::ActionAnchor::for_turn(message, anchor, selected_row)
        .with_selection_rejected(selection_rejected);
    // Editing the stub cannot change its reply anchor, so a chosen target gets
    // a fresh message in the selected position while the stub is removed.
    if matches!(anchor, ReplyAnchor::Target(_)) && stub.is_some() {
        chat_stub::discard(
            bot,
            message.chat.id,
            stub.map(|receipt| MessageId(receipt.message_id)),
        )
        .await;
        stub = None;
    }
    let pending_media = mem::take(&mut reply.pending_media);
    let media = deliver_queued_media(bot, message, cfg, pending_media, action_anchor).await;
    prepend_media_failure_note(&mut reply, media);
    anchor = revalidate_delivery_anchor(cfg, &mut action_anchor, &mut reply).await;
    let sticker_anchor = if selection_rejected {
        ReplyAnchor::Fallback
    } else {
        anchor
    };
    let sticker_message_id =
        deliver_sticker_with_incident(bot, message, cfg, &reply, sticker_anchor, thread_id).await;
    anchor = revalidate_delivery_anchor(cfg, &mut action_anchor, &mut reply).await;
    let text_delivery =
        deliver_text_for_anchor(bot, message, cfg, &mut reply, anchor, stub, thread_id).await;
    let text_message_id = text_delivery.map(|text| text.message_id);
    let text_delivered = text_message_id.is_some();
    let sticker_delivered = sticker_message_id.is_some();
    let media_delivered = media.delivered > 0;
    let attachments_present = !reply.attachments.is_empty();
    let attachments = mem::take(&mut reply.attachments);
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let attachment_followup = (attachments_present
        && !text_delivered
        && !sticker_delivered
        && !media_delivered
        && !reply.pass
        && !is_pass_reply(&reply.text)
        && !is_stop_turn(prompt, followup))
    .then(|| AttachmentFollowup {
        scope: chat_attention::BranchScope::from_message(message),
        sender: message.from.as_ref().map(|user| user.id),
        initiative: reply.initiative,
        since: reply.started_at,
    });
    if attachments_present {
        spawn_attachments(
            bot,
            message,
            chat,
            action_anchor,
            cfg.database.clone(),
            attachments,
            attachment_followup,
        );
    }
    let outcome = DeliveryOutcome {
        message_id: text_message_id
            .or(sticker_message_id)
            .or(media.first_message_id),
        delivered: text_delivered || sticker_delivered || media_delivered,
        asked_question: text_delivery.is_some_and(|text| text.asked_question),
    };
    tracing::debug!(
        message_id = ?outcome.message_id,
        delivered = outcome.delivered,
        "chat reply settled"
    );
    settle_followup(message, chat, followup, outcome, &reply).await;
    chat_reply_delivered(&reply, outcome.delivered, text_delivered, sticker_delivered);
}

/// Rechecks a selected target right before its next side effect.
async fn revalidate_delivery_anchor(
    cfg: &Settings,
    action_anchor: &mut dialogue_action::ActionAnchor,
    reply: &mut ChatReply,
) -> ReplyAnchor {
    match action_anchor.anchor {
        ReplyAnchor::Current | ReplyAnchor::Fallback => action_anchor.anchor,
        ReplyAnchor::Target(expected) => match action_anchor.destination(&cfg.database).await {
            Ok(destination) if destination.reply_to == expected => ReplyAnchor::Target(expected),
            Ok(_) => {
                tracing::info!("chat reply target changed before delivery");
                action_anchor.anchor = ReplyAnchor::Fallback;
                prepend_target_note(&mut reply.text);
                ReplyAnchor::Fallback
            }
            Err(error) => {
                tracing::info!(
                    reason = error.message(),
                    "chat reply target invalidated before delivery"
                );
                action_anchor.anchor = ReplyAnchor::Fallback;
                prepend_target_note(&mut reply.text);
                ReplyAnchor::Fallback
            }
        },
    }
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
    stub: Option<rich_message::MessageReceipt>,
    thread_id: Option<i32>,
) -> Option<DeliveredText> {
    match anchor {
        ReplyAnchor::Target(target) => {
            let outcome = deliver_text_to(
                bot,
                message,
                cfg,
                reply,
                reply_options(anchor, target, false, thread_id),
            )
            .await;
            if outcome.delivery.target_missing && outcome.delivery.first.is_none() {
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
                .delivered()
            } else {
                outcome.delivered()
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
    stub: Option<rich_message::MessageReceipt>,
) -> bool {
    let pass = (reply.pass || is_pass_reply(&reply.text))
        && reply.sticker.is_none()
        && reply.decision.is_none()
        && reply.pending_media.is_empty();
    if !pass {
        return false;
    }
    let stub_id = stub.map(|receipt| MessageId(receipt.message_id));
    let keeps_address = !message.chat.is_private()
        && (followup || addressing::reply_to_bot(message, &cfg.bot_username));
    if keeps_address {
        attachment_send::cleanup(&reply.attachments).await;
        chat_stub::discard(bot, message.chat.id, stub_id).await;
        tracing::debug!("PASS reply delivered silently");
        return true;
    }
    if followup {
        attachment_send::cleanup(&reply.attachments).await;
        chat_stub::discard(bot, message.chat.id, stub_id).await;
        tracing::debug!("followup PASS, nothing delivered");
        return true;
    }
    false
}

/// Note used when no archived media item reached the chat.
const ARCHIVED_MEDIA_NOT_DELIVERED_NOTE: &str = "Медиа из архива не доставлено в чат.";

/// Note used when only part of the queued media reached the chat.
const ARCHIVED_MEDIA_PARTIAL_NOTE: &str = "Не удалось доставить часть медиа из архива в чат.";

/// Note used when Telegram did not confirm an archived media delivery.
const ARCHIVED_MEDIA_AMBIGUOUS_NOTE: &str =
    "Не удалось подтвердить доставку медиа из архива: сообщение могло не дойти.";

/// Delivers queued archived media in call order under the turn anchor.
async fn deliver_queued_media(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    pending: Vec<media_send::PendingArchivedMedia>,
    anchor: dialogue_action::ActionAnchor,
) -> MediaDeliveryReport {
    let mut report = MediaDeliveryReport::default();
    if pending.is_empty() {
        return report;
    }
    if anchor.selection_rejected || matches!(anchor.anchor, ReplyAnchor::Fallback) {
        report.failed = pending.len();
        tracing::info!(
            count = pending.len(),
            "archived media blocked: selected target unavailable"
        );
        return report;
    }
    let garage = garage::GarageClient::from_config();
    for item in &pending {
        match media_send::deliver_pending(
            bot,
            &cfg.database,
            message.chat.id,
            item,
            garage.as_ref(),
            &anchor,
        )
        .await
        {
            Ok((sent, _)) => {
                let receipt = rich_message::MessageReceipt::from_message(message.chat.id, &sent);
                if report.first_message_id.is_none() {
                    report.first_message_id = Some(receipt.message_id);
                }
                let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
                record_assistant_reply(
                    &cfg.database,
                    message.chat.id,
                    user_id,
                    &media_send::delivery_log_text(&item.stored),
                    receipt.message_id,
                    0,
                    AssistantLinks::for_turn(message, Some(&receipt)),
                )
                .await;
                report.delivered = report.delivered.saturating_add(1);
            }
            Err(error) => {
                report.failed = report.failed.saturating_add(1);
                report.ambiguous |= error.ambiguous;
                tracing::warn!(
                    reason = error.message,
                    ambiguous = error.ambiguous,
                    "archived media delivery failed"
                );
            }
        }
    }
    report
}

/// Prepends a deterministic non-delivery notice when media failed.
fn prepend_media_failure_note(reply: &mut ChatReply, media: MediaDeliveryReport) {
    if media.failed == 0 {
        return;
    }
    let note = if media.ambiguous {
        ARCHIVED_MEDIA_AMBIGUOUS_NOTE
    } else if media.delivered > 0 {
        ARCHIVED_MEDIA_PARTIAL_NOTE
    } else {
        ARCHIVED_MEDIA_NOT_DELIVERED_NOTE
    };
    prepend_text_note(&mut reply.text, note);
}

/// Delivers the reply text, using the stub as the first chunk when possible.
async fn deliver_text_with_stub(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    anchor: ReplyAnchor,
    stub: Option<rich_message::MessageReceipt>,
    thread_id: Option<i32>,
) -> Option<DeliveredText> {
    if let Some(receipt) = stub {
        if can_edit_text(reply)
            && let Some(delivered) =
                deliver_edited_text(bot, message, cfg, reply, receipt, thread_id).await
        {
            return Some(delivered);
        }
        chat_stub::discard(bot, message.chat.id, Some(MessageId(receipt.message_id))).await;
    }
    deliver_text_to(
        bot,
        message,
        cfg,
        reply,
        reply_options(anchor, message.id, true, thread_id),
    )
    .await
    .delivered()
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
    stub: rich_message::MessageReceipt,
    thread_id: Option<i32>,
) -> Option<DeliveredText> {
    let chunks = split_message(&reply.text);
    let first = chunks.first()?;
    let stub_id = MessageId(stub.message_id);
    if !message_edit::edit_chat_chunk(bot, message.chat.id, stub_id, first).await {
        return None;
    }
    let mut delivered_chunks = 1_usize;
    for chunk in chunks.iter().skip(1) {
        let sent: Option<i32> = rich_message::send_chat_chunk(
            bot,
            message.chat.id,
            message.id,
            thread_id,
            chunk,
            false,
            None,
        )
        .await;
        if sent.is_none() {
            break;
        }
        delivered_chunks = delivered_chunks.saturating_add(1);
    }
    let delivered_prefix = (delivered_chunks < chunks.len()).then(|| {
        let mut prefix = String::new();
        for chunk in chunks.iter().take(delivered_chunks) {
            prefix.push_str(chunk);
        }
        prefix
    });
    let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
    let delivered_text = delivered_prefix.as_deref().unwrap_or(&reply.text);
    let asked_question = asks_question(delivered_text);
    record_assistant_reply(
        &cfg.database,
        message.chat.id,
        user_id,
        delivered_text,
        stub.message_id,
        0,
        AssistantLinks::for_turn(message, Some(&stub)),
    )
    .await;
    Some(DeliveredText {
        message_id: stub.message_id,
        asked_question,
    })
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
) -> Option<i32> {
    let Some(file_id) = &reply.sticker else {
        return None;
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
            return None;
        }
    };
    let deadline = rich_message::delivery_deadline();
    match sticker_once(deadline, bot, message.chat.id, sticker_anchor, file_id).await {
        Ok(sent) => {
            let receipt = rich_message::MessageReceipt::from_message(message.chat.id, &sent);
            let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
            record_assistant_reply(
                &cfg.database,
                message.chat.id,
                user_id,
                "[стикер]",
                sent.id.0,
                FLAG_JUNK,
                AssistantLinks::for_turn(message, Some(&receipt)),
            )
            .await;
            Some(sent.id.0)
        }
        Err(attempt_failure) => {
            let failure = sticker_failure(&attempt_failure);
            log_sticker_failure(message, failure);
            record_sticker_incident(cfg, message, failure).await;
            None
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

/// Text delivery result consumed by callers.
struct TextDeliveryOutcome {
    /// Public delivery result consumed by callers.
    delivery: rich_message::TextDelivery,
    /// Whether confirmed delivered text asked a question.
    asked_question: bool,
}

impl TextDeliveryOutcome {
    /// Extracts the first confirmed message and whether its text asked a question.
    fn delivered(self) -> Option<DeliveredText> {
        let asked_question = self.asked_question;
        let message_id = self.delivery.first?.0;
        Some(DeliveredText {
            message_id,
            asked_question,
        })
    }
}

/// Sends the reply text with the given anchor options and records what was
/// published.
async fn deliver_text_to(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
    options: rich_message::ReplyOptions,
) -> TextDeliveryOutcome {
    let markup = reply
        .decision
        .as_ref()
        .and_then(self_improve::decision_markup);
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let skip_text = is_pass_reply(&reply.text);
    let (delivered, receipt) = rich_message::deliver_reply_text_with_receipt(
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
        return TextDeliveryOutcome {
            delivery: delivered,
            asked_question: false,
        };
    };
    let record = match output.as_deref() {
        Some(published) => published,
        None if reply.text.trim().is_empty() => "жми кнопку",
        None if !delivered.complete => delivered.delivered_text.as_str(),
        None => &reply.text,
    };
    let asked_question = asks_question(record);
    let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
    record_assistant_reply(
        &cfg.database,
        message.chat.id,
        user_id,
        record,
        *message_id,
        0,
        AssistantLinks::for_turn(message, receipt.as_ref()),
    )
    .await;
    TextDeliveryOutcome {
        delivery: delivered,
        asked_question,
    }
}

/// Sends attachment files from a detached task so the chat lock is released.
fn spawn_attachments(
    bot: &Bot,
    message: &Message,
    chat: &ChatConfig,
    anchor: dialogue_action::ActionAnchor,
    pool: SqlitePool,
    attachments: Vec<research_attachments::ResearchAttachment>,
    followup: Option<AttachmentFollowup>,
) {
    let task_bot = bot.clone();
    let task_chat = chat.clone();
    let fetcher = Arc::clone(&task_chat.attachment_fetcher);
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
            let report = attachment_send::send_interactive(
                &task_bot,
                &anchor,
                &pool,
                &attachments,
                fetcher.as_ref(),
            )
            .await;
            attachment_send::cleanup(&attachments).await;
            if let (Some(receipt_state), Some(first_id)) = (followup, report.first_message_id) {
                let _: bool = task_chat
                    .record_reply(chat_attention::ReplyReceipt {
                        scope: receipt_state.scope,
                        message_id: MessageId(first_id),
                        sender: receipt_state.sender,
                        initiative: receipt_state.initiative,
                        since: receipt_state.since,
                        asked_question: false,
                    })
                    .await;
            }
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
    outcome: DeliveryOutcome,
    reply: &ChatReply,
) {
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let sender = message.from.as_ref().map(|user| user.id);
    if is_stop_turn(prompt, followup) {
        chat.clear_followup_for(chat_attention::BranchScope::from_message(message), sender)
            .await;
        return;
    }
    if !reply.pass
        && let Some(id) = outcome.message_id
    {
        let _: bool = chat
            .record_reply(chat_attention::ReplyReceipt {
                scope: chat_attention::BranchScope::from_message(message),
                message_id: MessageId(id),
                sender,
                initiative: reply.initiative,
                since: reply.started_at,
                asked_question: !reply.initiative && outcome.asked_question,
            })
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
        tracing::info!(reason = %reason, followup, "chat error reply skipped");
        return;
    }
    let msg = turn_error_text(message.chat.is_private(), reason);
    let sent: Option<i32> = rich_message::send_chat_chunk(
        bot,
        message.chat.id,
        message.id,
        reply_target::message_thread_id(message),
        &msg,
        true,
        None,
    )
    .await;
    tracing::info!(
        reason = %reason,
        delivered = sent.is_some(),
        "chat error reply sent"
    );
}
