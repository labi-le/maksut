//! Owner chat tools for previewing and creating scheduled tasks.

use crate::*;
use core::fmt::Write as _;

/// Validated schedule parameters parsed from owner chat arguments.
struct TaskDraft {
    /// Target Telegram chat.
    chat_id: i64,
    /// Prompt text validated by the scheduler.
    prompt: String,
    /// Cron expression validated by the scheduler.
    cron_expr: String,
    /// Spend cap in microdollars validated by the scheduler.
    spend_cap_microdollars: i64,
}

/// Parses owner chat arguments into a validated task draft.
///
/// # Errors
///
/// Returns a user-facing message when a required argument is missing or invalid.
fn parse_draft(current_chat_id: i64, args: &Value) -> Result<TaskDraft, String> {
    let prompt_raw = args
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| "укажи prompt".to_owned())?;
    let cron_raw = args
        .get("cron_expr")
        .and_then(Value::as_str)
        .ok_or_else(|| "укажи cron_expr".to_owned())?;
    let prompt = scheduled_tasks::validate_prompt(prompt_raw)?;
    let cron_expr = scheduled_tasks::validate_cron(cron_raw)?;
    let chat_id = match args.get("chat_id") {
        None => current_chat_id,
        Some(value) => match value.as_i64() {
            Some(id) if id > 0 => id,
            _ => return Err("chat_id обязателен".to_owned()),
        },
    };
    let spend_cap_microdollars = match args.get("spend_cap_usd") {
        None => scheduled_tasks::default_spend_cap_microdollars(),
        Some(value) => {
            let usd = value
                .as_f64()
                .ok_or_else(|| "лимит расходов должен быть числом".to_owned())?;
            scheduled_tasks::usd_to_microdollars(usd)?
        }
    };
    scheduled_tasks::validate_spend_cap(spend_cap_microdollars)?;
    Ok(TaskDraft {
        chat_id,
        prompt,
        cron_expr,
        spend_cap_microdollars,
    })
}

/// Formats a daily spend cap for display in owner chat replies.
fn cap_line(microdollars: i64) -> String {
    format!(
        "${:.2} в день",
        scheduled_tasks::microdollars_to_usd(microdollars)
    )
}

/// Validates a scheduled task request and returns a preview without writing.
pub(crate) async fn preview_task(pool: &SqlitePool, current_chat_id: i64, args: &Value) -> String {
    let draft = match parse_draft(current_chat_id, args) {
        Ok(draft) => draft,
        Err(message) => return message,
    };
    if let Err(error) = scheduled_tasks::check_active_limit_for_chat(pool, draft.chat_id).await {
        return error.message();
    }
    let now = unix_now();
    let slots = scheduled_tasks::preview_slots(&draft.cron_expr, now, 3);
    if slots.is_empty() {
        return "cron не имеет ближайшего запуска".to_owned();
    }
    let mut reply = format!(
        "Предпросмотр задачи (ещё не создана):\nчат: {}\nпромпт: {}\ncron: {}\nлимит расходов: {}\nближайшие запуски:",
        draft.chat_id,
        draft.prompt,
        draft.cron_expr,
        cap_line(draft.spend_cap_microdollars),
    );
    for slot in slots {
        _ = write!(reply, "\n- {}", format_weekday_time(slot));
    }
    reply.push_str("\nДля создания подтверди параметры.");
    reply
}

/// Creates an approved enabled task from owner chat arguments.
pub(crate) async fn create_task(
    pool: &SqlitePool,
    current_chat_id: i64,
    author_id: i64,
    args: &Value,
) -> String {
    let draft = match parse_draft(current_chat_id, args) {
        Ok(draft) => draft,
        Err(message) => return message,
    };
    let input = scheduled_tasks::NewScheduledTask {
        chat_id: draft.chat_id,
        author_id,
        prompt: draft.prompt,
        cron_expr: draft.cron_expr,
        enabled: true,
        spend_cap_microdollars: draft.spend_cap_microdollars,
    };
    match scheduled_tasks::create(pool, input).await {
        Ok(task) => {
            let next_run = task
                .next_run_at
                .map_or_else(|| "нет".to_owned(), format_weekday_time);
            let id = task.id;
            let chat_id = task.chat_id;
            let prompt = task.prompt;
            let cron_expr = task.cron_expr;
            let spend_cap = cap_line(task.spend_cap_microdollars);
            format!(
                "Задача создана (id {id}):\nчат: {chat_id}\nпромпт: {prompt}\ncron: {cron_expr}\nлимит расходов: {spend_cap}\nближайший запуск: {next_run}"
            )
        }
        Err(error) => error.message(),
    }
}

/// Truncates a prompt for a compact owner listing.
fn prompt_excerpt(prompt: &str) -> String {
    let mut chars = prompt.chars();
    let head: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Maximum rows fetched for one owner listing.
const LIST_ROW_LIMIT: i64 = 500;

/// Lists scheduled chat tasks for the owner.
///
/// Private chats see every task; group and channel chats are scoped to the
/// current chat so other chats' prompts and ids never leak to participants.
pub(crate) async fn list_tasks(pool: &SqlitePool, current_chat_id: i64) -> String {
    let scoped = current_chat_id < 0;
    let filter = scoped.then_some(current_chat_id);
    let tasks = match scheduled_tasks::list_scheduled(pool, filter, LIST_ROW_LIMIT + 1).await {
        Ok(tasks) => tasks,
        Err(error) => return error.message(),
    };
    let overflow = tasks.len() > usize::try_from(LIST_ROW_LIMIT).unwrap_or(usize::MAX);
    let page: Vec<_> = tasks
        .into_iter()
        .take(usize::try_from(LIST_ROW_LIMIT).unwrap_or(usize::MAX))
        .collect();
    if page.is_empty() {
        return if scoped {
            "В этом чате запланированных задач нет.".to_owned()
        } else {
            "Запланированных задач нет.".to_owned()
        };
    }
    let total = page.len();
    let known_total = total.saturating_add(usize::from(overflow));
    let header = if scoped {
        format!("Запланированные задачи этого чата ({total}):")
    } else {
        format!("Запланированные задачи ({total}):")
    };
    let budget = config().code.max_output_chars;
    let mut reply = header;
    let mut shown = 0_usize;
    for task in page {
        let state = if task.enabled {
            "включена"
        } else {
            "выключена"
        };
        let next = task
            .next_run_at
            .map_or_else(|| "нет".to_owned(), format_weekday_time);
        let entry = format!(
            "\n#{} [{state}; {}] чат {}\ncron: {}; следующий запуск: {next}\nлимит расходов: {}\nпромпт: {}",
            task.id,
            task.approval_status,
            task.chat_id,
            task.cron_expr,
            cap_line(task.spend_cap_microdollars),
            prompt_excerpt(&task.prompt),
        );
        let used = reply.chars().count().saturating_add(entry.chars().count());
        if shown > 0 && used > budget {
            break;
        }
        reply.push_str(&entry);
        shown = shown.saturating_add(1);
    }
    if shown < total || overflow {
        if shown < total && overflow {
            _ = write!(
                reply,
                "\n... truncated: {shown} shown; at least {known_total} tasks exist (list row limit {LIST_ROW_LIMIT}, code.max_output_chars {budget})"
            );
        } else if shown < total {
            _ = write!(
                reply,
                "\n... truncated: {shown} of {total} tasks (code.max_output_chars {budget})"
            );
        } else {
            _ = write!(
                reply,
                "\n... truncated: first {shown} tasks (list row limit {LIST_ROW_LIMIT})"
            );
        }
    }
    reply
}
