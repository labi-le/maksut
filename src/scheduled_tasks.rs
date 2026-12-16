#![expect(
    clippy::float_arithmetic,
    reason = "the panel stores spend caps in USD and SQLite stores micro-dollars"
)]

//! Persistent scheduled chat tasks: validation, CRUD, and row mapping.
//!
//! The owner web panel is the only writer in PR1. Every write validates the
//! prompt, cron expression, per-chat active cap, and spend cap before touching
//! SQLite. Run execution lives in `scheduled_runner`.

use crate::scheduled_cron::ScheduledCron;
use crate::*;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteQueryResult, SqliteRow};

/// Maximum due tasks claimed by one worker tick.
pub(crate) const DUE_LIMIT: i64 = 50;
/// High user-id namespace reserved for synthetic scheduled-task actors.
const SCHEDULED_USER_ID_BASE: u64 = 0x1000_0000_0000_0000;

/// Synthetic per-task actor id: distinct from real Telegram users and other tasks.
pub(crate) fn scheduled_user_id(task_id: i64) -> UserId {
    let offset = u64::try_from(task_id).unwrap_or(0);
    UserId(SCHEDULED_USER_ID_BASE.saturating_add(offset))
}

/// Largest accepted spend cap: $1000 per day.
const MAX_SPEND_CAP_MICRODOLLARS: i64 = 1_000_000_000;
/// Trigger label for scheduled runs.
pub(crate) const TRIGGER_SCHEDULED: &str = "scheduled";
/// Trigger label for manual runs.
pub(crate) const TRIGGER_MANUAL: &str = "manual";
/// Run status while a turn is in flight.
pub(crate) const RUN_RUNNING: &str = "running";
/// Run status after a successful turn.
pub(crate) const RUN_SUCCESS: &str = "success";
/// Run status after a failed turn.
pub(crate) const RUN_ERROR: &str = "error";
/// Run status for a slot skipped without a model call.
pub(crate) const RUN_SKIPPED: &str = "skipped";

/// One stored scheduled task.
#[derive(Clone, Debug)]
pub(crate) struct ScheduledTask {
    /// Primary key.
    pub id: i64,
    /// Target Telegram chat.
    pub chat_id: i64,
    /// Telegram user who created the task.
    pub author_id: i64,
    /// Normalized instruction executed by the turn.
    pub prompt: String,
    /// Five-field cron expression.
    pub cron_expr: String,
    /// Whether scheduled execution is enabled.
    pub enabled: bool,
    /// `pending`, `approved`, `rejected`, or `expired`.
    pub approval_status: String,
    /// Per-task daily cap in micro-dollars; zero blocks all spending.
    pub spend_cap_microdollars: i64,
    /// Creation timestamp.
    pub created_at: i64,
    /// Approval timestamp, when approved.
    pub approved_at: Option<i64>,
    /// Last scheduled or manual run start.
    pub last_run_at: Option<i64>,
    /// Next scheduled slot, absent while disabled.
    pub next_run_at: Option<i64>,
}

/// Input for creating one task.
#[derive(Debug)]
pub(crate) struct NewScheduledTask {
    /// Target chat.
    pub chat_id: i64,
    /// Creator.
    pub author_id: i64,
    /// Instruction text.
    pub prompt: String,
    /// Cron expression.
    pub cron_expr: String,
    /// Initial enabled state.
    pub enabled: bool,
    /// Daily cap in micro-dollars.
    pub spend_cap_microdollars: i64,
}

/// Partial update from the web panel.
#[derive(Debug, Default)]
pub(crate) struct ScheduledTaskEdit {
    /// Replacement prompt.
    pub prompt: Option<String>,
    /// Replacement cron expression.
    pub cron_expr: Option<String>,
    /// Replacement enabled state.
    pub enabled: Option<bool>,
    /// Replacement daily cap in micro-dollars.
    pub spend_cap_microdollars: Option<i64>,
}

/// Domain error mapped to HTTP status codes by the web layer.
#[derive(Debug)]
pub(crate) enum TaskError {
    /// Caller-supplied value failed validation.
    Rejected(String),
    /// Row did not exist.
    NotFound,
    /// SQLite failure, logged with detail and never echoed.
    Storage(&'static str),
}

impl TaskError {
    /// Human-facing message safe to return to the panel.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Rejected(message) => message.clone(),
            Self::NotFound => "задача не найдена".to_owned(),
            Self::Storage(message) => (*message).to_owned(),
        }
    }
}

/// Converts a USD cap to micro-dollars, rejecting non-finite or negative values.
///
/// # Errors
///
/// Returns a Russian message when the value is negative, non-finite, or above
/// the supported daily cap.
pub(crate) fn usd_to_microdollars(usd: f64) -> Result<i64, String> {
    if !usd.is_finite() || usd < 0.0_f64 {
        return Err("лимит расходов должен быть неотрицательным числом".to_owned());
    }
    let micros = (usd * 1_000_000.0_f64).round();
    if micros > f64_of_i64(MAX_SPEND_CAP_MICRODOLLARS) {
        return Err("лимит расходов больше $1000 в день".to_owned());
    }
    format!("{micros:.0}")
        .parse::<i64>()
        .ok()
        .ok_or_else(|| "лимит расходов вне диапазона".to_owned())
}

/// Exact conversion from micro-dollars to USD for the wire shape.
pub(crate) fn microdollars_to_usd(micros: i64) -> f64 {
    f64_of_i64(micros.max(0)) / 1_000_000.0_f64
}

/// `f64` conversion for the cap bound; caps are far below 2^53.
fn f64_of_i64(value: i64) -> f64 {
    let magnitude = u64::try_from(value).unwrap_or_default();
    let high = u32::try_from(magnitude >> 32_i32).unwrap_or_default();
    let low = u32::try_from(magnitude & 0xFFFF_FFFF).unwrap_or_default();
    f64::from(high).mul_add(4_294_967_296.0_f64, f64::from(low))
}

/// Default per-task daily cap from configuration.
pub(crate) fn default_spend_cap_microdollars() -> i64 {
    usd_to_microdollars(config().scheduled.task_spend_cap_usd).unwrap_or(200_000)
}

/// Chat-wide daily cap from configuration.
pub(crate) fn chat_spend_cap_microdollars() -> i64 {
    usd_to_microdollars(config().scheduled.chat_spend_cap_usd).unwrap_or(500_000)
}

/// Display-day boundaries `[start, end)` for a timestamp and offset.
pub(crate) const fn day_bounds(now: i64, offset_secs: i64) -> (i64, i64) {
    let shifted = now.saturating_add(offset_secs);
    let start_shifted = shifted.div_euclid(86_400).saturating_mul(86_400);
    let start = start_shifted.saturating_sub(offset_secs);
    (start, start.saturating_add(86_400))
}

/// Current display-day boundaries.
pub(crate) fn today_bounds(now: i64) -> (i64, i64) {
    day_bounds(now, time_fmt::offset_seconds_at(now))
}

/// Trims and validates a prompt against the configured character cap.
///
/// # Errors
///
/// Returns a Russian message when the prompt is blank or too long.
pub(crate) fn validate_prompt(raw: &str) -> Result<String, String> {
    let prompt = raw.trim();
    if prompt.is_empty() {
        return Err("промпт не должен быть пустым".to_owned());
    }
    let limit = config().scheduled.max_prompt_chars;
    if prompt.chars().count() > limit {
        return Err(format!("промпт длиннее {limit} символов"));
    }
    Ok(prompt.to_owned())
}

/// Trims and validates a cron expression.
///
/// # Errors
///
/// Returns a Russian message when the cron syntax, frequency, or horizon fails.
pub(crate) fn validate_cron(raw: &str) -> Result<String, String> {
    let expr = raw.trim();
    if expr.len() > 128 {
        return Err("cron слишком длинный".to_owned());
    }
    let cron = ScheduledCron::parse(expr)?;
    cron.validate(config().scheduled.min_interval_minutes)?;
    Ok(expr.to_owned())
}

/// Validates a spend cap.
///
/// # Errors
///
/// Returns a Russian message when the cap is outside the supported range.
pub(crate) fn validate_spend_cap(micros: i64) -> Result<(), String> {
    if !(0..=MAX_SPEND_CAP_MICRODOLLARS).contains(&micros) {
        return Err("лимит расходов должен быть от 0 до $1000 в день".to_owned());
    }
    Ok(())
}

/// Next local slot for a cron expression after `from`.
pub(crate) fn next_slot(expr: &str, from: i64) -> Option<i64> {
    ScheduledCron::parse(expr).ok()?.next_after(from)
}

/// Upcoming slots for the panel preview.
pub(crate) fn preview_slots(expr: &str, from: i64, count: usize) -> Vec<i64> {
    ScheduledCron::parse(expr)
        .map(|cron| cron.next_runs(from, count))
        .unwrap_or_default()
}

/// Rejects creation/enabling when the chat already has the active cap.
///
/// # Errors
///
/// Returns a validation error at the active limit or a storage error.
async fn check_active_limit(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    chat_id: i64,
    exclude_id: Option<i64>,
    adding: bool,
) -> Result<(), TaskError> {
    if !adding {
        return Ok(());
    }
    let limit = i64::try_from(config().scheduled.max_tasks_per_chat).unwrap_or(i64::MAX);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scheduled_tasks WHERE chat_id = ? AND enabled = 1 AND approval_status = 'approved' AND id != ?",
    )
    .bind(chat_id)
    .bind(exclude_id.unwrap_or(0))
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task count failed");
        TaskError::Storage("не удалось проверить лимит задач")
    })?;
    if count >= limit {
        return Err(TaskError::Rejected(format!(
            "в чате уже {limit} активных задач"
        )));
    }
    Ok(())
}

/// Creates an owner-approved task and computes its first slot.
///
/// # Errors
///
/// Returns a validation, active-limit, or storage error.
pub(crate) async fn create(
    pool: &SqlitePool,
    input: NewScheduledTask,
) -> Result<ScheduledTask, TaskError> {
    if input.chat_id == 0 {
        return Err(TaskError::Rejected("chat_id обязателен".to_owned()));
    }
    let prompt = validate_prompt(&input.prompt).map_err(TaskError::Rejected)?;
    let cron_expr = validate_cron(&input.cron_expr).map_err(TaskError::Rejected)?;
    validate_spend_cap(input.spend_cap_microdollars).map_err(TaskError::Rejected)?;
    let now = unix_now();
    let next_run_at = if input.enabled {
        Some(
            next_slot(&cron_expr, now)
                .ok_or_else(|| TaskError::Rejected("cron не имеет ближайшего запуска".into()))?,
        )
    } else {
        None
    };
    let mut tx = pool.begin().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task create begin failed");
        TaskError::Storage("не удалось создать задачу")
    })?;
    check_active_limit(&mut tx, input.chat_id, None, input.enabled).await?;
    let inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO scheduled_tasks (chat_id, author_id, prompt, cron_expr, enabled, approval_status, spend_cap_microdollars, created_at, approved_at, last_run_at, next_run_at) \
         VALUES (?, ?, ?, ?, ?, 'approved', ?, ?, ?, NULL, ?)",
    )
    .bind(input.chat_id)
    .bind(input.author_id)
    .bind(&prompt)
    .bind(&cron_expr)
    .bind(i64::from(input.enabled))
    .bind(input.spend_cap_microdollars)
    .bind(now)
    .bind(now)
    .bind(next_run_at)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task insert failed");
        TaskError::Storage("не удалось создать задачу")
    })?;
    tx.commit().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task create commit failed");
        TaskError::Storage("не удалось создать задачу")
    })?;
    let id = inserted.last_insert_rowid();
    get(pool, id)
        .await?
        .ok_or(TaskError::Storage("не удалось прочитать задачу"))
}

/// Fetches one task by id.
///
/// # Errors
///
/// Returns a storage error when the row cannot be read.
pub(crate) async fn get(pool: &SqlitePool, id: i64) -> Result<Option<ScheduledTask>, TaskError> {
    let row = sqlx::query(
        "SELECT id, chat_id, author_id, prompt, cron_expr, enabled, approval_status, \
                spend_cap_microdollars, created_at, approved_at, last_run_at, next_run_at \
         FROM scheduled_tasks WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task read failed");
        TaskError::Storage("не удалось прочитать задачу")
    })?;
    row.as_ref().map(task_from_row).transpose()
}

/// Maps a SQLite row into a task; joined columns are ignored.
///
/// # Errors
///
/// Returns a storage error when a required column is missing or mistyped.
pub(crate) fn task_from_row(row: &SqliteRow) -> Result<ScheduledTask, TaskError> {
    let text = |name: &str| {
        row.try_get::<String, _>(name).map_err(|error| {
            tracing::warn!(%error, "scheduled task column failed");
            TaskError::Storage("не удалось прочитать задачу")
        })
    };
    let optional = |name: &str| {
        row.try_get::<Option<i64>, _>(name).map_err(|error| {
            tracing::warn!(%error, "scheduled task column failed");
            TaskError::Storage("не удалось прочитать задачу")
        })
    };
    let integer = |name: &str| {
        row.try_get::<i64, _>(name).map_err(|error| {
            tracing::warn!(%error, "scheduled task column failed");
            TaskError::Storage("не удалось прочитать задачу")
        })
    };
    let enabled: i64 = integer("enabled")?;
    Ok(ScheduledTask {
        id: integer("id")?,
        chat_id: integer("chat_id")?,
        author_id: integer("author_id")?,
        prompt: text("prompt")?,
        cron_expr: text("cron_expr")?,
        enabled: enabled != 0,
        approval_status: text("approval_status")?,
        spend_cap_microdollars: integer("spend_cap_microdollars")?,
        created_at: integer("created_at")?,
        approved_at: optional("approved_at")?,
        last_run_at: optional("last_run_at")?,
        next_run_at: optional("next_run_at")?,
    })
}

/// Storage error helper for run columns.
pub(crate) fn storage_run(error: &sqlx::Error) -> TaskError {
    tracing::warn!(%error, "scheduled run column failed");
    TaskError::Storage("не удалось прочитать историю запусков")
}

/// Applies a partial update and recomputes the next slot when needed.
///
/// # Errors
///
/// Returns a validation, not-found, active-limit, or storage error.
pub(crate) async fn update(
    pool: &SqlitePool,
    id: i64,
    edit: ScheduledTaskEdit,
) -> Result<ScheduledTask, TaskError> {
    let current = get(pool, id).await?.ok_or(TaskError::NotFound)?;
    let prompt = match edit.prompt {
        Some(raw) => validate_prompt(&raw).map_err(TaskError::Rejected)?,
        None => current.prompt,
    };
    let enabled = edit.enabled.unwrap_or(current.enabled);
    let enabling = enabled && !current.enabled;
    let cron_expr = match edit.cron_expr {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed == current.cron_expr && !enabling {
                current.cron_expr.clone()
            } else {
                validate_cron(trimmed).map_err(TaskError::Rejected)?
            }
        }
        None if enabling => validate_cron(&current.cron_expr).map_err(TaskError::Rejected)?,
        None => current.cron_expr.clone(),
    };
    let cron_changed = cron_expr != current.cron_expr;
    let spend_cap = match edit.spend_cap_microdollars {
        Some(cap) => {
            validate_spend_cap(cap).map_err(TaskError::Rejected)?;
            cap
        }
        None => current.spend_cap_microdollars,
    };
    let now = unix_now();
    let next_run_at = if !enabled {
        None
    } else if cron_changed || !current.enabled || current.next_run_at.is_none() {
        Some(
            next_slot(&cron_expr, now)
                .ok_or_else(|| TaskError::Rejected("cron не имеет ближайшего запуска".into()))?,
        )
    } else {
        current.next_run_at
    };
    let mut tx = pool.begin().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task update begin failed");
        TaskError::Storage("не удалось сохранить задачу")
    })?;
    check_active_limit(
        &mut tx,
        current.chat_id,
        Some(id),
        enabled && !current.enabled,
    )
    .await?;
    let result: SqliteQueryResult = sqlx::query(
        "UPDATE scheduled_tasks SET prompt = ?, cron_expr = ?, enabled = ?, \
                spend_cap_microdollars = ?, next_run_at = ? WHERE id = ?",
    )
    .bind(&prompt)
    .bind(&cron_expr)
    .bind(i64::from(enabled))
    .bind(spend_cap)
    .bind(next_run_at)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task update failed");
        TaskError::Storage("не удалось сохранить задачу")
    })?;
    tx.commit().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task update commit failed");
        TaskError::Storage("не удалось сохранить задачу")
    })?;
    if result.rows_affected() == 0 {
        return Err(TaskError::NotFound);
    }
    get(pool, id)
        .await?
        .ok_or(TaskError::Storage("не удалось прочитать задачу"))
}

/// Records the start time of a manual run on the task row.
///
/// # Errors
///
/// Returns `NotFound` when the task disappeared or a storage error.
pub(crate) async fn touch_last_run(pool: &SqlitePool, id: i64, now: i64) -> Result<(), TaskError> {
    let result: SqliteQueryResult =
        sqlx::query("UPDATE scheduled_tasks SET last_run_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "scheduled task last_run update failed");
                TaskError::Storage("не удалось обновить задачу")
            })?;
    if result.rows_affected() == 0 {
        return Err(TaskError::NotFound);
    }
    Ok(())
}

/// Deletes a task and its run history.
///
/// # Errors
///
/// Returns a storage error when the transaction fails.
pub(crate) async fn delete(pool: &SqlitePool, id: i64) -> Result<bool, TaskError> {
    let mut tx = pool.begin().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task delete begin failed");
        TaskError::Storage("не удалось удалить задачу")
    })?;
    let _: SqliteQueryResult = sqlx::query("DELETE FROM scheduled_task_runs WHERE task_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled task runs delete failed");
            TaskError::Storage("не удалось удалить задачу")
        })?;
    let result: SqliteQueryResult = sqlx::query("DELETE FROM scheduled_tasks WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled task delete failed");
            TaskError::Storage("не удалось удалить задачу")
        })?;
    tx.commit().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task delete commit failed");
        TaskError::Storage("не удалось удалить задачу")
    })?;
    Ok(result.rows_affected() > 0)
}

/// Task counts per chat for the chats tab.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn counts_by_chat(pool: &SqlitePool) -> Result<HashMap<i64, i64>, TaskError> {
    let rows =
        sqlx::query("SELECT chat_id, COUNT(*) AS total FROM scheduled_tasks GROUP BY chat_id")
            .fetch_all(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "scheduled task counts failed");
                TaskError::Storage("не удалось прочитать задачи чатов")
            })?;
    let mut counts = HashMap::new();
    for row in rows {
        let chat_id: i64 = row
            .try_get("chat_id")
            .map_err(|error| storage_run(&error))?;
        let total: i64 = row.try_get("total").map_err(|error| storage_run(&error))?;
        let _: Option<i64> = counts.insert(chat_id, total);
    }
    Ok(counts)
}
