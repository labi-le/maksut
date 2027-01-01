//! Isolated execution and delivery of one scheduled task run.

use crate::log_sanitize::text::sanitize_text_redacted;
use crate::scheduled_delivery::{
    deliver_attachments, deliver_sticker, finish_chat_unavailable, finish_delivery_error,
    finish_empty_error, notify_attachment_failure, record_delivered_text,
};
use crate::scheduled_queue::spend_cap_skipped_today;
use crate::scheduled_runner::{chat_is_disabled, notify_owner, spend_cap_exceeded};
use crate::scheduled_runs::{finish_run, mark_started, recent_previews, usage_cost_since};
use crate::scheduled_tasks::{
    RUN_ERROR, RUN_SKIPPED, RUN_SUCCESS, ScheduledTask, TRIGGER_SCHEDULED, TaskError, today_bounds,
};
use crate::*;
use tokio::sync::OwnedSemaphorePermit;

/// Timing and cost of a finished model turn.
pub(crate) struct RunFinish {
    /// Run row being finished.
    pub run_id: i64,
    /// Reported LLM cost in micro-dollars.
    pub cost: i64,
    /// Finish timestamp.
    pub finished_at: i64,
}

/// Executes one claimed run that already owns a concurrency slot.
pub(crate) async fn execute_run_with_permit(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    run_id: i64,
    trigger: &'static str,
    _permit: OwnedSemaphorePermit,
) {
    let Some(chat) = cfg.chat.as_ref() else {
        let _finished: Result<(), TaskError> = finish_run(
            &cfg.database,
            run_id,
            RUN_ERROR,
            "no_model",
            "",
            0,
            unix_now(),
        )
        .await;
        return;
    };
    // Serialize the whole run per chat so the state checks, spend checks, usage
    // delta, and final cost write are one critical section.
    let chat_lock = cfg.scheduled_chat_lock(task.chat_id).await;
    let _chat_guard = chat_lock.lock().await;
    let started_at = unix_now();
    let current = match prepare_run(cfg, bot, task, run_id, trigger, started_at).await {
        Ok(Some(current)) => current,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(reason = %error.message(), "scheduled task preparation failed");
            finish_failed(cfg, run_id, started_at).await;
            return;
        }
    };
    let previews = recent_previews(&cfg.database, current.id)
        .await
        .unwrap_or_default();
    let prompt = build_run_prompt(&current, &previews);
    let Some(baseline) = usage_baseline(cfg, current.chat_id, run_id, started_at).await else {
        return;
    };
    let result = run_turn(cfg, bot, chat, &current, &prompt).await;
    let Some(after) = usage_after(cfg, current.chat_id, run_id, started_at, &result).await else {
        return;
    };
    let cost = after.saturating_sub(baseline).max(0);
    let finish = RunFinish {
        run_id,
        cost,
        finished_at: unix_now(),
    };
    match result {
        Ok(reply) => {
            finish_success(cfg, bot, chat, &current, reply, &prompt, finish).await;
        }
        Err(reason) => {
            let code = error_code(&reason);
            let _finished: Result<(), TaskError> = finish_run(
                &cfg.database,
                finish.run_id,
                RUN_ERROR,
                code,
                "",
                finish.cost,
                finish.finished_at,
            )
            .await;
        }
    }
}

/// Records the execution start time and re-checks chat state, task state, and daily spend caps under lock.
///
/// # Errors
///
/// Returns a storage error when a state, spend, or start-time query fails.
async fn prepare_run(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    run_id: i64,
    trigger: &'static str,
    now: i64,
) -> Result<Option<ScheduledTask>, TaskError> {
    mark_started(&cfg.database, run_id, now).await?;
    let Some(current) = scheduled_tasks::get(&cfg.database, task.id).await? else {
        let _finished: Result<(), TaskError> =
            finish_run(&cfg.database, run_id, RUN_ERROR, "deleted", "", 0, now).await;
        return Ok(None);
    };
    if chat_is_disabled(&cfg.database, current.chat_id).await? {
        let _finished: Result<(), TaskError> =
            finish_run(&cfg.database, run_id, RUN_SKIPPED, "disabled", "", 0, now).await;
        return Ok(None);
    }
    if trigger == TRIGGER_SCHEDULED && !current.enabled {
        let _finished: Result<(), TaskError> =
            finish_run(&cfg.database, run_id, RUN_SKIPPED, "paused", "", 0, now).await;
        return Ok(None);
    }
    if let Some(scope) = spend_cap_exceeded(cfg, &current, now).await? {
        skip_spend_cap(cfg, bot, &current, run_id, scope, now).await;
        return Ok(None);
    }
    Ok(Some(current))
}

/// Reads the pre-turn usage baseline, or finishes the run as a usage error.
async fn usage_baseline(cfg: &Settings, chat_id: i64, run_id: i64, started_at: i64) -> Option<i64> {
    match usage_cost_since(&cfg.database, chat_id, started_at).await {
        Ok(cost) => Some(cost),
        Err(error) => {
            tracing::warn!(reason = %error.message(), "scheduled usage baseline failed");
            let _finished: Result<(), TaskError> =
                finish_run(&cfg.database, run_id, RUN_ERROR, "usage", "", 0, started_at).await;
            None
        }
    }
}

/// Reads post-turn usage, or finishes the run as an accounting error.
async fn usage_after(
    cfg: &Settings,
    chat_id: i64,
    run_id: i64,
    started_at: i64,
    result: &Result<ChatReply, String>,
) -> Option<i64> {
    match usage_cost_since(&cfg.database, chat_id, started_at).await {
        Ok(cost) => Some(cost),
        Err(error) => {
            tracing::warn!(reason = %error.message(), "scheduled usage accounting failed");
            if let Ok(reply) = result {
                attachment_send::cleanup(&reply.attachments).await;
            }
            let code = match result {
                Ok(_) => "usage",
                Err(reason) => error_code(reason),
            };
            let _finished: Result<(), TaskError> =
                finish_run(&cfg.database, run_id, RUN_ERROR, code, "", 0, unix_now()).await;
            None
        }
    }
}

/// Marks one run as failed after a pre-execution storage error.
async fn finish_failed(cfg: &Settings, run_id: i64, now: i64) {
    let _finished: Result<(), TaskError> =
        finish_run(&cfg.database, run_id, RUN_ERROR, "failed", "", 0, now).await;
}

/// Records a capped run as skipped and notifies the owner once per day.
async fn skip_spend_cap(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    run_id: i64,
    scope: &'static str,
    now: i64,
) {
    let (day_start, day_end) = today_bounds(now);
    let already = spend_cap_skipped_today(&cfg.database, task.id, day_start, day_end)
        .await
        .unwrap_or(true);
    let _finished: Result<(), TaskError> =
        finish_run(&cfg.database, run_id, RUN_SKIPPED, "spend_cap", "", 0, now).await;
    if already {
        return;
    }
    let suffix = if scope == "task" {
        "задачи"
    } else {
        "чата"
    };
    notify_owner(
        bot,
        cfg,
        format!(
            "Задача #{} в чате {} пропущена: дневной лимит расходов {suffix} исчерпан",
            task.id, task.chat_id
        ),
    )
    .await;
}

/// Runs the isolated model turn against one task.
///
/// # Errors
///
/// Returns the raw turn failure reason; callers map it through [`error_code`] before storing or showing it.
async fn run_turn(
    cfg: &Settings,
    bot: &Bot,
    chat: &ChatConfig,
    task: &ScheduledTask,
    prompt: &str,
) -> Result<ChatReply, String> {
    let Some(_permit) = chat.acquire().await else {
        return Err("cancelled".to_owned());
    };
    let user_id = scheduled_tasks::scheduled_user_id(task.id);
    let catalog = cfg.sticker_catalog.read().await;
    let turn = ChatTurn {
        chat_id: ChatId(task.chat_id),
        user_id,
        sender_name: "плановый запуск",
        username: None,
        message_id: 0,
        reply_user_id: None,
        owner: true,
        prompt,
        original_prompt_blank: prompt.trim().is_empty(),
        image: None,
        effort: None,
        followup: false,
        mode: TurnMode::Scheduled,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: Some(bot),
    };
    let result = chat_reply_with_proposal(
        chat,
        &cfg.database,
        &cfg.sticker_replies,
        &catalog,
        &turn,
        None,
        None,
    )
    .await;
    drop(catalog);
    result
}

/// Delivers and records one successful reply, or records its failure.
pub(crate) async fn finish_success(
    cfg: &Settings,
    bot: &Bot,
    chat: &ChatConfig,
    task: &ScheduledTask,
    reply: ChatReply,
    prompt: &str,
    finish: RunFinish,
) {
    let RunFinish {
        run_id,
        cost,
        finished_at,
    } = finish;
    let skip_text = reply.text.trim().is_empty() || is_pass_reply(&reply.text);
    let delivery = if skip_text && reply.attachments.is_empty() {
        rich_message::PlainDelivery {
            message_id: None,
            permanent_failure: false,
            complete: true,
            delivered_text: String::new(),
        }
    } else {
        rich_message::deliver_plain_reply(
            bot,
            ChatId(task.chat_id),
            prompt,
            skip_text,
            None,
            &reply,
        )
        .await
    };
    record_delivered_text(cfg, task.chat_id, &delivery, skip_text, &reply.text).await;
    if delivery.permanent_failure {
        attachment_send::cleanup(&reply.attachments).await;
        finish_chat_unavailable(
            cfg,
            bot,
            task,
            RunFinish {
                run_id,
                cost,
                finished_at,
            },
        )
        .await;
        return;
    }
    let sticker_requested = reply.sticker.is_some();
    let sticker_delivered = match reply.sticker.as_ref() {
        Some(file_id) => deliver_sticker(cfg, bot, task.chat_id, file_id).await,
        None => false,
    };
    let attachments = deliver_attachments(bot, chat, task, &reply).await;
    if attachments.permanent_failure {
        finish_chat_unavailable(
            cfg,
            bot,
            task,
            RunFinish {
                run_id,
                cost,
                finished_at,
            },
        )
        .await;
        return;
    }
    if attachments.failed > 0 {
        notify_attachment_failure(bot, task.chat_id, attachments.failed).await;
    }
    if skip_text && !sticker_requested && attachments.sent == 0 && attachments.failed == 0 {
        finish_empty_error(cfg, run_id, cost, finished_at).await;
        return;
    }
    let text_failed = !skip_text && (delivery.message_id.is_none() || !delivery.complete);
    if text_failed
        || attachments.failed > 0
        || (delivery.message_id.is_none() && attachments.sent == 0 && !sticker_delivered)
    {
        finish_delivery_error(cfg, run_id, cost, finished_at).await;
        return;
    }
    let delivery_log = DeliveryLog {
        run_id,
        delivered_text: !skip_text && delivery.message_id.is_some(),
        delivered_sticker: sticker_delivered,
        delivered_attachments: attachments.sent,
    };
    let preview = delivery_log.preview(&reply);
    log_delivery(&delivery_log);
    let _finished: Result<(), TaskError> = finish_run(
        &cfg.database,
        run_id,
        RUN_SUCCESS,
        "",
        &preview,
        cost,
        finished_at,
    )
    .await;
}

/// Which parts of one scheduled reply reached the chat.
struct DeliveryLog {
    /// Scheduled task run identifier.
    run_id: i64,
    /// Whether reply text reached the chat.
    delivered_text: bool,
    /// Whether a sticker reached the chat.
    delivered_sticker: bool,
    /// Number of attachments delivered to the chat.
    delivered_attachments: usize,
}

impl DeliveryLog {
    /// Builds the preview stored with the run result.
    fn preview(&self, reply: &ChatReply) -> String {
        if self.delivered_text {
            sanitize_text_redacted(&reply.text, 500)
        } else if self.delivered_sticker && self.delivered_attachments == 0 {
            "[стикер]".to_owned()
        } else {
            "вложение".to_owned()
        }
    }
}

/// Logs which parts of a scheduled reply reached the chat.
fn log_delivery(delivery: &DeliveryLog) {
    tracing::info!(
        run_id = delivery.run_id,
        delivered_text = delivery.delivered_text,
        delivered_sticker = delivery.delivered_sticker,
        delivered_attachments = delivery.delivered_attachments,
        "scheduled turn reply delivered"
    );
}

/// Builds the explicit service wrapper around the stored instruction.
pub(crate) fn build_run_prompt(task: &ScheduledTask, previews: &[String]) -> String {
    let mut prompt = format!(
        "Это плановый запуск задачи #{} по расписанию. Выполни инструкцию прямо сейчас и не создавай новых напоминаний.\n\nИспользуй только инструменты из текущего набора, включая Python. Твой финальный ответ автоматически доставляется в чат задачи; вложения из `/tmp/out` и `read_url` отправляются вместе с ответом — временные/сырые файлы скриптов пиши в `/tmp`, а в `/tmp/out` сохраняй файлы только если инструкция задачи явно просит прислать файл или картинку. Не утверждай, что у тебя нет инструмента для отправки сообщений в Telegram.\n\n<instruction>\n{}\n</instruction>",
        task.id, task.prompt
    );
    if !previews.is_empty() {
        prompt.push_str("\n\n<previous_runs type=\"data\">\n");
        for preview in previews {
            prompt.push_str("- ");
            push_escaped_data(&mut prompt, preview);
            prompt.push('\n');
        }
        prompt.push_str("</previous_runs>");
    }
    prompt
}

/// Escapes angle brackets so a preview cannot close the data wrapper.
fn push_escaped_data(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

/// Maps a turn failure to a static code safe for SQLite and the panel.
pub(crate) fn error_code(reason: &str) -> &'static str {
    let lowered = reason.to_ascii_lowercase();
    if lowered.is_empty() {
        "failed"
    } else if lowered == "empty" {
        "empty"
    } else if lowered == "markup" {
        "markup"
    } else if lowered == "tools" || lowered.starts_with("tools:") {
        "tools"
    } else if lowered.starts_with("context:") {
        "context"
    } else if lowered == "cancelled" {
        "cancelled"
    } else if lowered.contains("timeout") {
        "timeout"
    } else if lowered.starts_with("http_") || lowered == "rejected" || lowered == "model" {
        "provider"
    } else {
        "failed"
    }
}
