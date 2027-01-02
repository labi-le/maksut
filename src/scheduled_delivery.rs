//! Delivery, chat recording, and terminal error helpers for scheduled runs.

use crate::scheduled_exec::RunFinish;
use crate::scheduled_queue::disable;
use crate::scheduled_runner::notify_owner;
use crate::scheduled_runs::finish_run;
use crate::scheduled_tasks::{RUN_ERROR, ScheduledTask, TaskError};
use crate::*;

/// Records the portion of the reply text that actually reached the chat.
pub(crate) async fn record_delivered_text(
    cfg: &Settings,
    chat_id: i64,
    delivery: &rich_message::PlainDelivery,
    skip_text: bool,
    text: &str,
) {
    if let Some(message_id) = delivery.message_id
        && !skip_text
    {
        let delivered = if delivery.complete {
            text
        } else {
            delivery.delivered_text.as_str()
        };
        record_assistant(cfg, chat_id, message_id, None, delivered).await;
    }
}

/// Tells the chat how many attachments could not be delivered.
pub(crate) async fn notify_attachment_failure(bot: &Bot, chat_id: i64, failed: usize) {
    let _sent: bool = rich_message::send_quiet_message(
        bot,
        ChatId(chat_id),
        format!("не удалось приложить файлов: {failed}"),
    )
    .await;
}

/// Records a scheduled turn that produced no visible output.
pub(crate) async fn finish_empty_error(cfg: &Settings, run_id: i64, cost: i64, finished_at: i64) {
    tracing::warn!(run_id, "scheduled turn finished with empty reply");
    let _finished: Result<(), TaskError> = finish_run(
        &cfg.database,
        run_id,
        RUN_ERROR,
        "empty",
        "",
        cost,
        finished_at,
    )
    .await;
}

/// Records a run whose reply could not be fully delivered.
pub(crate) async fn finish_delivery_error(
    cfg: &Settings,
    run_id: i64,
    cost: i64,
    finished_at: i64,
) {
    tracing::warn!(run_id, "scheduled turn reply delivery failed");
    let _finished: Result<(), TaskError> = finish_run(
        &cfg.database,
        run_id,
        RUN_ERROR,
        "delivery",
        "",
        cost,
        finished_at,
    )
    .await;
}

/// Disables a task whose target chat permanently rejected Telegram delivery.
pub(crate) async fn finish_chat_unavailable(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    finish: RunFinish,
) {
    tracing::warn!(
        run_id = finish.run_id,
        task_id = task.id,
        "scheduled chat unavailable"
    );
    let _disabled: Result<(), TaskError> = disable(&cfg.database, task.id).await;
    notify_owner(
        bot,
        cfg,
        format!(
            "Задача #{} в чате {} остановлена: Telegram недоступен для чата",
            task.id, task.chat_id
        ),
    )
    .await;
    let _finished: Result<(), TaskError> = finish_run(
        &cfg.database,
        finish.run_id,
        RUN_ERROR,
        "chat_unavailable",
        "",
        finish.cost,
        finish.finished_at,
    )
    .await;
}

/// Sends one sticker reply without a reply anchor.
pub(crate) async fn deliver_sticker(
    cfg: &Settings,
    bot: &Bot,
    chat_id: i64,
    file_id: &FileId,
) -> bool {
    match bot
        .send_sticker(ChatId(chat_id), InputFile::file_id(file_id.clone()))
        .disable_notification(true)
        .await
    {
        Ok(message) => {
            let receipt = rich_message::MessageReceipt::from_message(ChatId(chat_id), &message);
            record_assistant(
                cfg,
                chat_id,
                receipt.message_id,
                receipt.reply_to,
                "[стикер]",
            )
            .await;
            true
        }
        Err(error) => {
            tracing::warn!(%error, chat_id, "scheduled sticker delivery failed");
            false
        }
    }
}

/// Sends any attachments queued by `read_url`/`research` in this turn.
pub(crate) async fn deliver_attachments(
    bot: &Bot,
    chat: &ChatConfig,
    task: &ScheduledTask,
    reply: &ChatReply,
) -> attachment_send::AttachmentReport {
    if reply.attachments.is_empty() {
        return attachment_send::AttachmentReport::default();
    }
    let report = attachment_send::send(
        bot,
        ChatId(task.chat_id),
        &reply.attachments,
        chat.attachment_fetcher.as_ref(),
    )
    .await;
    attachment_send::cleanup(&reply.attachments).await;
    report
}

/// Records the delivered assistant message for later chat context.
async fn record_assistant(
    cfg: &Settings,
    chat_id: i64,
    message_id: i32,
    reply_to_message_id: Option<i32>,
    text: &str,
) {
    let record = RecordMessage::new(ChatId(chat_id), 0, "максут", "assistant", text)
        .with_message_id(Some(message_id))
        .with_dialogue_links(reply_to_message_id, None);
    if let Err(error) = record_message(&cfg.database, record).await {
        tracing::debug!(%error, "scheduled assistant message record failed");
    }
}
