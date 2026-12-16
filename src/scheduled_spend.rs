//! Scheduled run spend totals, recent previews, and usage cost queries.

use crate::scheduled_tasks::{RUN_SUCCESS, TaskError, storage_run};
use crate::*;
use sqlx::Row as _;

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
