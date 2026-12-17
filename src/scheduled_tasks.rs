//! Persistent scheduled chat tasks: CRUD, active caps, and row mapping.
//! Created by the owner web panel and owner chat tools; run execution lives in `scheduled_runner`.

use crate::*;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteQueryResult, SqliteRow};

pub(crate) use crate::scheduled_budget::{
    chat_spend_cap_microdollars, default_spend_cap_microdollars, microdollars_to_usd, today_bounds,
    usd_to_microdollars, validate_spend_cap,
};
pub(crate) use crate::scheduled_cron::{next_slot, preview_slots};
pub(crate) use crate::scheduled_validation::{validate_cron, validate_prompt};

/// Maximum due tasks claimed by one worker tick.
pub(crate) const DUE_LIMIT: i64 = 50;
/// High user-id namespace reserved for synthetic scheduled-task actors.
const SCHEDULED_USER_ID_BASE: u64 = 0x1000_0000_0000_0000;

/// Synthetic per-task actor id: distinct from real Telegram users and other tasks.
pub(crate) fn scheduled_user_id(task_id: i64) -> UserId {
    let offset = u64::try_from(task_id).unwrap_or(0);
    UserId(SCHEDULED_USER_ID_BASE.saturating_add(offset))
}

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

/// Rejects a chat preview when the chat already has the active cap.
///
/// # Errors
///
/// Returns a validation error at the active limit or a storage error.
pub(crate) async fn check_active_limit_for_chat(
    pool: &SqlitePool,
    chat_id: i64,
) -> Result<(), TaskError> {
    let limit = i64::try_from(config().scheduled.max_tasks_per_chat).unwrap_or(i64::MAX);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scheduled_tasks WHERE chat_id = ? AND enabled = 1 AND approval_status = 'approved'",
    )
    .bind(chat_id)
    .fetch_one(pool)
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

/// Lists scheduled tasks ordered by id, optionally scoped to one chat.
///
/// # Errors
///
/// Returns a storage error when the rows cannot be read.
pub(crate) async fn list_scheduled(
    pool: &SqlitePool,
    chat_id: Option<i64>,
    limit: i64,
) -> Result<Vec<ScheduledTask>, TaskError> {
    let rows = match chat_id {
        Some(chat) => {
            sqlx::query(
                "SELECT id, chat_id, author_id, prompt, cron_expr, enabled, approval_status, \
                        spend_cap_microdollars, created_at, approved_at, last_run_at, next_run_at \
                 FROM scheduled_tasks WHERE chat_id = ? ORDER BY id LIMIT ?",
            )
            .bind(chat)
            .bind(limit)
            .fetch_all(pool)
            .await
        }
        None => {
            sqlx::query(
                "SELECT id, chat_id, author_id, prompt, cron_expr, enabled, approval_status, \
                        spend_cap_microdollars, created_at, approved_at, last_run_at, next_run_at \
                 FROM scheduled_tasks ORDER BY id LIMIT ?",
            )
            .bind(limit)
            .fetch_all(pool)
            .await
        }
    }
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task list failed");
        TaskError::Storage("не удалось прочитать список задач")
    })?;
    rows.iter().map(task_from_row).collect()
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
    let enabled = edit.enabled.unwrap_or(current.enabled);
    let enabling = enabled && !current.enabled;
    let prompt = match edit.prompt {
        Some(raw) => validate_prompt(&raw).map_err(TaskError::Rejected)?,
        None if enabling => validate_prompt(&current.prompt).map_err(TaskError::Rejected)?,
        None => current.prompt,
    };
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

/// Deletes a task while retaining its run history for chat spend and retention.
///
/// # Errors
///
/// Returns a storage error when the transaction fails.
pub(crate) async fn delete(pool: &SqlitePool, id: i64) -> Result<bool, TaskError> {
    let mut tx = pool.begin().await.map_err(|error| {
        tracing::warn!(%error, "scheduled task delete begin failed");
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
