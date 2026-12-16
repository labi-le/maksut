//! Run history, spend attribution, and joined task views for scheduled tasks.

use crate::scheduled_tasks::{
    RUN_ERROR, RUN_RUNNING, RUN_SKIPPED, RUN_SUCCESS, SCHEDULED_USER_ID_BASE, ScheduledTask,
    TaskError, scheduled_user_id, storage_run, task_from_row, today_bounds,
};
use crate::*;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteQueryResult, SqliteRow};

/// Maximum tasks returned by one listing.
const LIST_LIMIT: i64 = 500;

/// One stored run.
#[derive(Clone, Debug)]
pub(crate) struct ScheduledRun {
    /// Primary key.
    pub id: i64,
    /// Owning task.
    pub task_id: i64,
    /// `scheduled` or `manual`.
    pub trigger: String,
    /// Run status.
    pub status: String,
    /// Static error/skip code.
    pub error_code: String,
    /// Bounded sanitized preview of the delivered answer.
    pub preview: String,
    /// Reported LLM cost in micro-dollars.
    pub cost_microdollars: i64,
    /// Start timestamp.
    pub started_at: i64,
    /// Finish timestamp while running is absent.
    pub finished_at: Option<i64>,
}

/// A task joined with its latest run and today's spend.
#[derive(Clone, Debug)]
pub(crate) struct ScheduledTaskView {
    /// Stored task.
    pub task: ScheduledTask,
    /// Newest run, when one exists.
    pub last_run: Option<ScheduledRun>,
    /// Cost spent by this task in the current display day.
    pub spent_today_microdollars: i64,
}

/// Lists tasks and their latest run, newest first.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn list(
    pool: &SqlitePool,
    chat_filter: Option<i64>,
) -> Result<Vec<ScheduledTaskView>, TaskError> {
    query_views(pool, chat_filter, None).await
}

/// Fetches one task with its latest run and today's spend.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn view(
    pool: &SqlitePool,
    task_id: i64,
) -> Result<Option<ScheduledTaskView>, TaskError> {
    Ok(query_views(pool, None, Some(task_id))
        .await?
        .into_iter()
        .next())
}

/// Runs the joined task-view query with optional chat and task filters.
///
/// # Errors
///
/// Returns a storage error when the query fails.
async fn query_views(
    pool: &SqlitePool,
    chat_filter: Option<i64>,
    task_filter: Option<i64>,
) -> Result<Vec<ScheduledTaskView>, TaskError> {
    let (day_start, day_end) = today_bounds(unix_now());
    let rows = sqlx::query(
        "SELECT t.id, t.chat_id, t.author_id, t.prompt, t.cron_expr, t.enabled, \
                t.approval_status, t.spend_cap_microdollars, t.created_at, t.approved_at, \
                t.last_run_at, t.next_run_at, \
                r.id AS run_id, r.task_id AS run_task_id, r.\"trigger\" AS run_trigger, \
                r.status AS run_status, r.error_code AS run_error_code, \
                r.preview AS run_preview, r.cost_microdollars AS run_cost, \
                r.started_at AS run_started_at, r.finished_at AS run_finished_at, \
                COALESCE(sp.total, 0) AS spent_today \
         FROM scheduled_tasks t \
         LEFT JOIN scheduled_task_runs r ON r.id = ( \
             SELECT MAX(id) FROM scheduled_task_runs WHERE task_id = t.id \
         ) \
         LEFT JOIN ( \
             SELECT task_id, SUM(cost_microdollars) AS total FROM scheduled_task_runs \
             WHERE started_at >= ? AND started_at < ? GROUP BY task_id \
         ) sp ON sp.task_id = t.id \
         WHERE (? IS NULL OR t.chat_id = ?) \
           AND (? IS NULL OR t.id = ?) \
         ORDER BY t.id DESC LIMIT ?",
    )
    .bind(day_start)
    .bind(day_end)
    .bind(chat_filter)
    .bind(chat_filter)
    .bind(task_filter)
    .bind(task_filter)
    .bind(LIST_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled task view query failed");
        TaskError::Storage("не удалось прочитать список задач")
    })?;
    rows.iter().map(task_view_from_row).collect()
}

/// Builds a task view from a joined list row.
///
/// # Errors
///
/// Returns a storage error when a column is missing or mistyped.
fn task_view_from_row(row: &SqliteRow) -> Result<ScheduledTaskView, TaskError> {
    let task = task_from_row(row)?;
    let run_id: Option<i64> = row.try_get("run_id").map_err(|error| {
        tracing::warn!(%error, "scheduled run column failed");
        TaskError::Storage("не удалось прочитать историю запусков")
    })?;
    let spent_today: i64 = row.try_get("spent_today").map_err(|error| {
        tracing::warn!(%error, "scheduled spend column failed");
        TaskError::Storage("не удалось прочитать расход")
    })?;
    let last_run = match run_id {
        Some(id) => Some(ScheduledRun {
            id,
            task_id: row
                .try_get("run_task_id")
                .map_err(|error| storage_run(&error))?,
            trigger: row
                .try_get("run_trigger")
                .map_err(|error| storage_run(&error))?,
            status: row
                .try_get("run_status")
                .map_err(|error| storage_run(&error))?,
            error_code: row
                .try_get("run_error_code")
                .map_err(|error| storage_run(&error))?,
            preview: row
                .try_get("run_preview")
                .map_err(|error| storage_run(&error))?,
            cost_microdollars: row
                .try_get("run_cost")
                .map_err(|error| storage_run(&error))?,
            started_at: row
                .try_get("run_started_at")
                .map_err(|error| storage_run(&error))?,
            finished_at: row
                .try_get("run_finished_at")
                .map_err(|error| storage_run(&error))?,
        }),
        None => None,
    };
    Ok(ScheduledTaskView {
        task,
        last_run,
        spent_today_microdollars: spent_today,
    })
}

/// Lists recent runs of one task, newest first.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn runs_for_task(
    pool: &SqlitePool,
    task_id: i64,
    limit: i64,
) -> Result<Vec<ScheduledRun>, TaskError> {
    let rows = sqlx::query(
        "SELECT id, task_id, \"trigger\", status, error_code, preview, \
                cost_microdollars, started_at, finished_at \
         FROM scheduled_task_runs WHERE task_id = ? ORDER BY id DESC LIMIT ?",
    )
    .bind(task_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled runs read failed");
        TaskError::Storage("не удалось прочитать историю запусков")
    })?;
    rows.iter().map(run_from_row).collect()
}

/// Maps one run row.
///
/// # Errors
///
/// Returns a storage error when a column is missing or mistyped.
fn run_from_row(row: &SqliteRow) -> Result<ScheduledRun, TaskError> {
    Ok(ScheduledRun {
        id: row.try_get("id").map_err(|error| storage_run(&error))?,
        task_id: row
            .try_get("task_id")
            .map_err(|error| storage_run(&error))?,
        trigger: row
            .try_get("trigger")
            .map_err(|error| storage_run(&error))?,
        status: row.try_get("status").map_err(|error| storage_run(&error))?,
        error_code: row
            .try_get("error_code")
            .map_err(|error| storage_run(&error))?,
        preview: row
            .try_get("preview")
            .map_err(|error| storage_run(&error))?,
        cost_microdollars: row
            .try_get("cost_microdollars")
            .map_err(|error| storage_run(&error))?,
        started_at: row
            .try_get("started_at")
            .map_err(|error| storage_run(&error))?,
        finished_at: row
            .try_get("finished_at")
            .map_err(|error| storage_run(&error))?,
    })
}

/// Inserts a run row and returns its id.
///
/// # Errors
///
/// Returns a storage error when the insert fails.
pub(crate) async fn insert_run(
    pool: &SqlitePool,
    task_id: i64,
    trigger: &str,
    status: &str,
    started_at: i64,
    finished_at: Option<i64>,
) -> Result<i64, TaskError> {
    let result: SqliteQueryResult = sqlx::query(
        "INSERT INTO scheduled_task_runs (task_id, \"trigger\", status, error_code, preview, cost_microdollars, started_at, finished_at) \
         VALUES (?, ?, ?, '', '', 0, ?, ?)",
    )
    .bind(task_id)
    .bind(trigger)
    .bind(status)
    .bind(started_at)
    .bind(finished_at)
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled run insert failed");
        TaskError::Storage("не удалось записать запуск")
    })?;
    Ok(result.last_insert_rowid())
}

/// Finishes one run row.
///
/// # Errors
///
/// Returns a storage error when the update fails.
pub(crate) async fn finish_run(
    pool: &SqlitePool,
    id: i64,
    status: &str,
    error_code: &str,
    preview: &str,
    cost_microdollars: i64,
    finished_at: i64,
) -> Result<(), TaskError> {
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE scheduled_task_runs SET status = ?, error_code = ?, preview = ?, \
                cost_microdollars = ?, finished_at = ? WHERE id = ?",
    )
    .bind(status)
    .bind(error_code)
    .bind(preview)
    .bind(cost_microdollars)
    .bind(finished_at)
    .bind(id)
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled run finish failed");
        TaskError::Storage("не удалось завершить запуск")
    })?;
    Ok(())
}

/// Records a skipped slot without executing a model turn.
///
/// # Errors
///
/// Returns a storage error when either write fails.
pub(crate) async fn record_skip(
    pool: &SqlitePool,
    task_id: i64,
    trigger: &str,
    error_code: &str,
    now: i64,
) -> Result<i64, TaskError> {
    let id = insert_run(pool, task_id, trigger, RUN_SKIPPED, now, Some(now)).await?;
    finish_run(pool, id, RUN_SKIPPED, error_code, "", 0, now).await?;
    Ok(id)
}

/// Reclaims runs left `running` by a killed process and attributes their spend.
///
/// # Errors
///
/// Returns a storage error when the read or update fails.
pub(crate) async fn recover_interrupted(pool: &SqlitePool, now: i64) -> Result<u64, TaskError> {
    let rows = sqlx::query(
        "SELECT r.id, r.task_id, r.started_at, t.chat_id \
         FROM scheduled_task_runs r \
         LEFT JOIN scheduled_tasks t ON t.id = r.task_id \
         WHERE r.status = ?",
    )
    .bind(RUN_RUNNING)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled run recovery read failed");
        TaskError::Storage("не удалось восстановить запуски")
    })?;
    let mut recovered: u64 = 0;
    for row in rows {
        let id: i64 = row.try_get("id").map_err(|error| storage_run(&error))?;
        let task_id: i64 = row
            .try_get("task_id")
            .map_err(|error| storage_run(&error))?;
        let started_at: i64 = row
            .try_get("started_at")
            .map_err(|error| storage_run(&error))?;
        let chat_id: Option<i64> = row
            .try_get("chat_id")
            .map_err(|error| storage_run(&error))?;
        let cost = match chat_id {
            Some(chat) => recovered_cost(pool, task_id, chat, started_at).await?,
            None => 0,
        };
        let result: SqliteQueryResult = sqlx::query(
            "UPDATE scheduled_task_runs SET status = ?, error_code = 'interrupted', \
             finished_at = ?, cost_microdollars = ? WHERE id = ? AND status = ?",
        )
        .bind(RUN_ERROR)
        .bind(now)
        .bind(cost)
        .bind(id)
        .bind(RUN_RUNNING)
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled run recovery update failed");
            TaskError::Storage("не удалось восстановить запуски")
        })?;
        recovered = recovered.saturating_add(result.rows_affected());
    }
    Ok(recovered)
}

/// Sums scheduled-task usage attributed to an interrupted task run.
///
/// # Errors
///
/// Returns a storage error when the usage query fails.
async fn recovered_cost(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: i64,
    started_at: i64,
) -> Result<i64, TaskError> {
    let actor = i64::try_from(scheduled_user_id(task_id).0).unwrap_or(i64::MAX);
    let (exact_count, exact_cost): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(cost_microdollars), 0) FROM llm_usage \
         WHERE chat_id = ? AND user_id = ? AND kind = ? AND created_at >= ?",
    )
    .bind(chat_id)
    .bind(actor)
    .bind(KIND_SCHEDULED_TASK)
    .bind(started_at)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled recovered usage query failed");
        TaskError::Storage("не удалось восстановить расход")
    })?;
    if exact_count > 0 {
        return Ok(exact_cost);
    }
    let base = i64::try_from(SCHEDULED_USER_ID_BASE).unwrap_or(i64::MAX);
    let fallback: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cost_microdollars), 0) FROM llm_usage \
         WHERE chat_id = ? AND kind = ? AND created_at >= ? AND user_id < ?",
    )
    .bind(chat_id)
    .bind(KIND_SCHEDULED_TASK)
    .bind(started_at)
    .bind(base)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled recovered fallback usage query failed");
        TaskError::Storage("не удалось восстановить расход")
    })?;
    Ok(fallback)
}

/// Deletes runs older than retention and keeps only the newest per task.
///
/// # Errors
///
/// Returns a storage error when either delete fails.
pub(crate) async fn prune_runs(pool: &SqlitePool, now: i64) -> Result<(), TaskError> {
    let retention = i64::try_from(config().scheduled.retention_days)
        .unwrap_or(i64::MAX)
        .saturating_mul(86_400);
    let cutoff = now.saturating_sub(retention);
    let _: SqliteQueryResult = sqlx::query("DELETE FROM scheduled_task_runs WHERE started_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled run retention failed");
            TaskError::Storage("не удалось очистить историю запусков")
        })?;
    let keep = i64::try_from(config().scheduled.history_limit).unwrap_or(i64::MAX);
    let _: SqliteQueryResult = sqlx::query(
        "DELETE FROM scheduled_task_runs WHERE id NOT IN ( \
             SELECT id FROM ( \
                 SELECT id, ROW_NUMBER() OVER (PARTITION BY task_id ORDER BY id DESC) AS rn \
                 FROM scheduled_task_runs \
             ) WHERE rn <= ? \
         )",
    )
    .bind(keep)
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled run history cap failed");
        TaskError::Storage("не удалось очистить историю запусков")
    })?;
    Ok(())
}

/// Today's spend for one task and its chat.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn spend_today(
    pool: &SqlitePool,
    task_id: i64,
    chat_id: i64,
    day_start: i64,
    day_end: i64,
) -> Result<(i64, i64), TaskError> {
    let row = sqlx::query(
        "SELECT \
             COALESCE((SELECT SUM(cost_microdollars) FROM scheduled_task_runs \
                       WHERE task_id = ? AND started_at >= ? AND started_at < ?), 0) AS task_spent, \
             COALESCE((SELECT SUM(r.cost_microdollars) FROM scheduled_task_runs r \
                       JOIN scheduled_tasks t ON t.id = r.task_id \
                       WHERE t.chat_id = ? AND r.started_at >= ? AND r.started_at < ?), 0) AS chat_spent",
    )
    .bind(task_id)
    .bind(day_start)
    .bind(day_end)
    .bind(chat_id)
    .bind(day_start)
    .bind(day_end)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled spend query failed");
        TaskError::Storage("не удалось посчитать расход")
    })?;
    Ok((
        row.try_get("task_spent")
            .map_err(|error| storage_run(&error))?,
        row.try_get("chat_spent")
            .map_err(|error| storage_run(&error))?,
    ))
}

/// Last two successful previews for a task, oldest first, for run context.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn recent_previews(
    pool: &SqlitePool,
    task_id: i64,
) -> Result<Vec<String>, TaskError> {
    let rows = sqlx::query(
        "SELECT preview FROM scheduled_task_runs \
         WHERE task_id = ? AND status = ? AND preview != '' \
         ORDER BY id DESC LIMIT 2",
    )
    .bind(task_id)
    .bind(RUN_SUCCESS)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled preview query failed");
        TaskError::Storage("не удалось прочитать прошлые запуски")
    })?;
    let mut previews = Vec::with_capacity(rows.len());
    for row in rows {
        previews.push(
            row.try_get::<String, _>("preview")
                .map_err(|error| storage_run(&error))?,
        );
    }
    previews.reverse();
    Ok(previews)
}

/// Sum of scheduled-task usage cost for a chat since `since`.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn usage_cost_since(
    pool: &SqlitePool,
    chat_id: i64,
    since: i64,
) -> Result<i64, TaskError> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cost_microdollars), 0) FROM llm_usage \
         WHERE chat_id = ? AND kind = ? AND created_at >= ?",
    )
    .bind(chat_id)
    .bind(KIND_SCHEDULED_TASK)
    .bind(since)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled usage cost query failed");
        TaskError::Storage("не удалось посчитать расход модели")
    })?;
    Ok(total)
}
