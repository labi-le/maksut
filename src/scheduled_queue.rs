//! Due-task queries, atomic slot claims, defensive disable, and startup reanchor.

use crate::scheduled_tasks::{
    DUE_LIMIT, RUN_SKIPPED, ScheduledTask, TaskError, next_slot, storage_run, task_from_row,
};
use crate::*;
use sqlx::Row as _;
use sqlx::sqlite::SqliteQueryResult;

/// Disables a task defensively after a bad stored schedule or permanent chat error.
///
/// # Errors
///
/// Returns a storage error when the update fails.
pub(crate) async fn disable(pool: &SqlitePool, id: i64) -> Result<(), TaskError> {
    let _: SqliteQueryResult =
        sqlx::query("UPDATE scheduled_tasks SET enabled = 0, next_run_at = NULL WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "scheduled task disable failed");
                TaskError::Storage("не удалось выключить задачу")
            })?;
    Ok(())
}

/// Whether a spend-cap skip was already recorded for this task today.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn spend_cap_skipped_today(
    pool: &SqlitePool,
    task_id: i64,
    day_start: i64,
    day_end: i64,
) -> Result<bool, TaskError> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scheduled_task_runs WHERE task_id = ? AND status = ? \
         AND error_code = 'spend_cap' AND started_at >= ? AND started_at < ?",
    )
    .bind(task_id)
    .bind(RUN_SKIPPED)
    .bind(day_start)
    .bind(day_end)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled spend skip lookup failed");
        TaskError::Storage("не удалось посчитать уведомления")
    })?;
    Ok(count > 0)
}

/// Lists due tasks for one worker tick.
///
/// # Errors
///
/// Returns a storage error when the query fails.
pub(crate) async fn due_tasks(
    pool: &SqlitePool,
    now: i64,
) -> Result<Vec<ScheduledTask>, TaskError> {
    let rows = sqlx::query(
        "SELECT id, chat_id, author_id, prompt, cron_expr, enabled, approval_status, \
                spend_cap_microdollars, created_at, approved_at, last_run_at, next_run_at \
         FROM scheduled_tasks \
         WHERE enabled = 1 AND approval_status = 'approved' \
           AND next_run_at IS NOT NULL AND next_run_at <= ? \
         ORDER BY next_run_at ASC, id ASC LIMIT ?",
    )
    .bind(now)
    .bind(DUE_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled due query failed");
        TaskError::Storage("не удалось прочитать задачи")
    })?;
    rows.iter().map(task_from_row).collect()
}

/// Atomically claims one due slot and advances `next_run_at`.
///
/// # Errors
///
/// Returns a storage error when the update fails.
pub(crate) async fn claim_due(
    pool: &SqlitePool,
    task_id: i64,
    expected_next_run_at: i64,
    new_next_run_at: i64,
    now: i64,
) -> Result<bool, TaskError> {
    let result = sqlx::query(
        "UPDATE scheduled_tasks SET next_run_at = ?, last_run_at = ? \
         WHERE id = ? AND enabled = 1 AND approval_status = 'approved' AND next_run_at = ?",
    )
    .bind(new_next_run_at)
    .bind(now)
    .bind(task_id)
    .bind(expected_next_run_at)
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled slot claim failed");
        TaskError::Storage("не удалось захватить задачу")
    })?;
    Ok(result.rows_affected() == 1)
}

/// Recomputes every enabled task's slot under the current display zone.
///
/// # Errors
///
/// Returns a storage error when a read or update fails.
pub(crate) async fn reanchor(pool: &SqlitePool, now: i64) -> Result<(), TaskError> {
    let rows = sqlx::query(
        "SELECT id, cron_expr FROM scheduled_tasks WHERE enabled = 1 AND approval_status = 'approved'",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "scheduled reanchor read failed");
        TaskError::Storage("не удалось пересчитать расписание")
    })?;
    for row in rows {
        let id: i64 = row.try_get("id").map_err(|error| storage_run(&error))?;
        let cron_expr: String = row
            .try_get("cron_expr")
            .map_err(|error| storage_run(&error))?;
        if let Some(next) = next_slot(&cron_expr, now) {
            let _: SqliteQueryResult = sqlx::query(
                "UPDATE scheduled_tasks SET next_run_at = ? WHERE id = ? AND enabled = 1",
            )
            .bind(next)
            .bind(id)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "scheduled reanchor update failed");
                TaskError::Storage("не удалось пересчитать расписание")
            })?;
        } else {
            tracing::warn!(task_id = id, "scheduled task disabled: invalid cron");
            let _: SqliteQueryResult = sqlx::query(
                "UPDATE scheduled_tasks SET enabled = 0, next_run_at = NULL WHERE id = ?",
            )
            .bind(id)
            .execute(pool)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "scheduled reanchor disable failed");
                TaskError::Storage("не удалось пересчитать расписание")
            })?;
        }
    }
    Ok(())
}
