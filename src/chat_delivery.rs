use crate::retryable;
use crate::*;
use core::mem;
use tracing::Instrument as _;

/// Sends one sticker reply attempt under the `Delivery` retry plan.
///
/// # Errors
///
/// Returns the delivery failure when Telegram rejects the sticker.
#[retryable(plan = Delivery, at_most_once)]
pub(crate) async fn sticker_once(
    ctx: AttemptCtx,
    deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    file_id: &FileId,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let _: AttemptCtx = ctx;
    let _: time::Instant = deadline;
    bot.send_sticker(chat_id, InputFile::file_id(file_id.clone()))
        .reply_parameters(ReplyParameters::new(reply_to).allow_sending_without_reply())
        .disable_notification(true)
        .await
        .map_err(rich_message::delivery_failure)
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

/// Delivers a prepared chat reply: sticker, text, attachments, then followup.
pub(crate) async fn deliver_chat_reply(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    chat: &ChatConfig,
    followup: bool,
    mut reply: ChatReply,
) {
    if (reply.pass || is_pass_reply(&reply.text))
        && reply.sticker.is_none()
        && reply.decision.is_none()
    {
        if !message.chat.is_private()
            && (followup || addressing::reply_to_bot(message, &cfg.bot_username))
        {
            attachment_send::cleanup(&reply.attachments).await;
            chat.note_reply(message.chat.id, message.from.as_ref().map(|user| user.id))
                .await;
            tracing::debug!("PASS reply kept followup active, nothing delivered");
            return;
        }
        if followup {
            attachment_send::cleanup(&reply.attachments).await;
            tracing::debug!("followup PASS, nothing delivered");
            return;
        }
    }
    let mut delivered = deliver_sticker_with_incident(bot, message, cfg, &reply).await;
    let delivered_text_present = deliver_text(bot, message, cfg, &reply).await;
    if delivered_text_present {
        delivered = true;
    }
    let attachments = mem::take(&mut reply.attachments);
    if !attachments.is_empty() {
        delivered = true;
        spawn_attachments(bot, message, chat, attachments);
    }
    settle_followup(message, chat, followup, delivered).await;
    chat_reply_delivered(&reply, delivered, delivered_text_present);
}

/// Sends the sticker reply when present and records it.
///
/// Returns whether a sticker was delivered.
async fn deliver_sticker(bot: &Bot, message: &Message, cfg: &Settings, reply: &ChatReply) -> bool {
    let Some(file_id) = &reply.sticker else {
        return false;
    };
    let deadline = rich_message::delivery_deadline();
    let Ok(sent) = sticker_once(deadline, bot, message.chat.id, message.id, file_id).await else {
        return false;
    };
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

/// Sends the sticker and records a requested sticker that never arrived.
async fn deliver_sticker_with_incident(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    reply: &ChatReply,
) -> bool {
    let expected = reply.sticker.is_some();
    let delivered = deliver_sticker(bot, message, cfg, reply).await;
    if expected && !delivered {
        chat_incidents::record(
            &cfg.database,
            chat_incidents::Incident {
                chat_id: message.chat.id.0,
                message_id: message.id.0,
                kind: "sticker_nothing_delivered",
                detail: "telegram",
                value: i64::from(message.id.0),
            },
        )
        .await;
    }
    delivered
}

/// Sends the reply text and records what was published.
///
/// Returns whether a text message was delivered.
async fn deliver_text(bot: &Bot, message: &Message, cfg: &Settings, reply: &ChatReply) -> bool {
    let markup = reply
        .decision
        .as_ref()
        .and_then(self_improve::decision_markup);
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    let skip_text = is_pass_reply(&reply.text);
    let delivered = rich_message::deliver_reply_text(
        bot,
        message.chat.id,
        message.id,
        prompt,
        skip_text,
        markup,
        reply,
    )
    .await;
    let Some((message_id, output)) = delivered else {
        return false;
    };
    let record = match output.as_deref() {
        Some(published) => published,
        None if reply.text.trim().is_empty() => "жми кнопку",
        None => &reply.text,
    };
    let user_id = message.from.as_ref().map_or(UserId(0), |user| user.id);
    record_assistant_reply(
        &cfg.database,
        message.chat.id,
        user_id,
        record,
        message_id,
        0,
    )
    .await;
    true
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
                let _sent: Option<i32> =
                    rich_message::send_chat_chunk(&task_bot, chat_id, reply_to, &note, true, None)
                        .await;
            }
        }
        .instrument(span),
    ));
}

/// Clears or refreshes the followup window after a delivery.
async fn settle_followup(message: &Message, chat: &ChatConfig, followup: bool, delivered: bool) {
    let prompt = message.text().or_else(|| message.caption()).unwrap_or("");
    if is_stop_followup(prompt) && (followup || prompt.split_whitespace().count() <= 7) {
        chat.clear_followup(message.chat.id).await;
        return;
    }
    if delivered {
        chat.note_reply(message.chat.id, message.from.as_ref().map(|user| user.id))
            .await;
    }
}

/// Sends the user-facing failure text for a turn.
pub(crate) async fn send_turn_error_reply(
    bot: &Bot,
    message: &Message,
    followup: bool,
    reason: &str,
) {
    if !message.chat.is_private() && followup {
        return;
    }
    let msg = match (message.chat.is_private(), reason.strip_prefix("http_")) {
        (true, _) => "Не получилось ответить, попробуй ещё раз.".to_owned(),
        (false, Some(code)) => format!("ллмка вернула ошибку {code}, повтори ещё раз"),
        (false, None) if reason == "timeout" => {
            "ллмка отвалилась по таймауту, повтори ещё раз".to_owned()
        }
        (false, None) => "ллмка временно отвалилась, повтори ещё раз".to_owned(),
    };
    let _sent: Option<i32> =
        rich_message::send_chat_chunk(bot, message.chat.id, message.id, &msg, true, None).await;
}
