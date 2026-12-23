//! Bounded backfill for the derived `chat_authors` membership table.

use crate::*;
use core::iter;
use sqlx::sqlite::SqliteQueryResult;

/// Prefix of per-chat backfill markers in `memory_meta`.
const CHAT_MARKER_PREFIX: &str = "chat_authors_backfill:chat:";
/// Marker naming the chat currently being backfilled.
const ACTIVE_KEY: &str = "chat_authors_backfill:active";
/// Global completion marker for the initial sweep.
const GLOBAL_MARKER_KEY: &str = "chat_authors_backfill:global";
/// Cursor holding the last chat id whose backfill completed.
const CURSOR_KEY: &str = "chat_authors_backfill:cursor";
/// Marker value recorded after a chat or the global sweep completes.
const DONE: &str = "done";
/// Canonical rows selected per keyset batch.
const BATCH_ROWS: usize = 256;
/// Canonical rows processed in one maintenance tick.
const TICK_MAX_ROWS: usize = 1024;
/// Estimated row bytes processed in one maintenance tick.
const TICK_MAX_BYTES: usize = 16 * 1024;
/// Wall-time budget for one maintenance tick.
const TICK_MAX_TIME: Duration = Duration::from_millis(100);
/// Maximum SQLite busy wait inside one tick; leaves margin before the outer deadline.
const LOCK_WAIT_MAX: Duration = Duration::from_millis(25);
/// Delay between background maintenance ticks.
const TICK_INTERVAL: Duration = Duration::from_secs(5);
/// Fixed per-row byte estimate for two ids and the eligibility flag.
const ROW_BYTES: usize = 24;

/// Outcome summary for one bounded backfill tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BackfillTick {
    /// Canonical rows selected in this tick.
    pub rows: usize,
    /// Estimated bytes represented by those rows.
    pub bytes: usize,
    /// Chats marked complete in this tick.
    pub chats: usize,
    /// Whether the global initial sweep is complete.
    pub complete: bool,
}

/// One tick step outcome.
enum StepOutcome {
    /// More batches fit inside the current tick budget.
    Continue,
    /// The tick stopped after completing the global sweep.
    Done,
}

/// Runs bounded maintenance ticks until the initial backfill completes.
pub(crate) async fn maintenance(cfg: Arc<Settings>) {
    loop {
        match backfill_tick(&cfg.database).await {
            Ok(report) if report.complete => return,
            Ok(report) => tracing::debug!(
                rows = report.rows,
                bytes = report.bytes,
                chats = report.chats,
                "chat author backfill tick"
            ),
            Err(error) => tracing::warn!(%error, "chat author backfill failed"),
        }
        time::sleep(TICK_INTERVAL).await;
    }
}

/// Advances the resumable membership backfill within one bounded tick.
///
/// # Errors
///
/// Returns the SQLite error when a marker, cursor, scan, or insert fails.
pub(crate) async fn backfill_tick(pool: &SqlitePool) -> Result<BackfillTick, sqlx::Error> {
    let started = time::Instant::now();
    let mut report = BackfillTick::default();
    let Some(initial_remaining) = remaining_budget(started) else {
        return Ok(report);
    };
    let mut conn = match time::timeout(initial_remaining, pool.acquire()).await {
        Ok(Ok(conn)) => conn,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Ok(report),
    };
    conn.close_on_drop();
    loop {
        if report.rows >= TICK_MAX_ROWS || TICK_MAX_BYTES.saturating_sub(report.bytes) < ROW_BYTES {
            break;
        }
        let Some(remaining) = remaining_budget(started) else {
            break;
        };
        let query_limit = batch_limit(&report);
        if query_limit == 0 {
            break;
        }
        match time::timeout(remaining, run_step(&mut conn, remaining, query_limit)).await {
            Ok(Ok((StepOutcome::Continue, step))) => merge_report(&mut report, &step),
            Ok(Ok((StepOutcome::Done, step))) => {
                merge_report(&mut report, &step);
                report.complete = true;
                break;
            }
            Err(_) => {
                report.complete = false;
                break;
            }
            Ok(Err(error)) if is_lock_error(&error) => {
                report.complete = false;
                break;
            }
            Ok(Err(error)) => return Err(error),
        }
    }
    Ok(report)
}

/// Merges one committed step's counters into the tick report.
const fn merge_report(report: &mut BackfillTick, step: &BackfillTick) {
    report.rows = report.rows.saturating_add(step.rows);
    report.bytes = report.bytes.saturating_add(step.bytes);
    report.chats = report.chats.saturating_add(step.chats);
}

/// Returns the tick time left, or `None` when the budget is exhausted.
fn remaining_budget(started: time::Instant) -> Option<Duration> {
    TICK_MAX_TIME
        .checked_sub(started.elapsed())
        .filter(|remaining| !remaining.is_zero())
}

/// Returns whether a database error is SQLite busy/locked.
fn is_lock_error(error: &sqlx::Error) -> bool {
    let sqlx::Error::Database(database) = error else {
        return false;
    };
    let Some(code) = database.code() else {
        return false;
    };
    let Ok(parsed) = code.as_ref().parse::<i64>() else {
        return false;
    };
    matches!(parsed & 0xff, 5 | 6)
}

/// Sets the connection-local SQLite busy timeout for the remaining tick budget.
///
/// # Errors
///
/// Returns the SQLite error when the busy-timeout PRAGMA fails.
async fn set_busy_timeout(
    conn: &mut sqlx::SqliteConnection,
    remaining: Duration,
) -> Result<(), sqlx::Error> {
    let wait = remaining.min(LOCK_WAIT_MAX);
    let millis = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX).max(1);
    let sql = format!("PRAGMA busy_timeout = {millis}");
    let _: SqliteQueryResult = sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Runs one transaction step inside the remaining tick budget.
///
/// # Errors
///
/// Returns the SQLite error when lock setup, commit, or the step fails.
async fn run_step(
    conn: &mut sqlx::SqliteConnection,
    remaining: Duration,
    query_limit: usize,
) -> Result<(StepOutcome, BackfillTick), sqlx::Error> {
    set_busy_timeout(conn, remaining).await?;
    let _: SqliteQueryResult = sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let mut step = BackfillTick::default();
    match step_in_transaction(conn, &mut step, query_limit).await {
        Ok(outcome) => {
            let _: SqliteQueryResult = sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok((outcome, step))
        }
        Err(error) => {
            let _rollback: Result<SqliteQueryResult, sqlx::Error> =
                sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(error)
        }
    }
}

/// Performs one marker/discovery/batch step inside an immediate transaction.
///
/// # Errors
///
/// Returns the SQLite error when a marker, lookup, or batch write fails.
async fn step_in_transaction(
    conn: &mut sqlx::SqliteConnection,
    report: &mut BackfillTick,
    query_limit: usize,
) -> Result<StepOutcome, sqlx::Error> {
    if marker(conn, GLOBAL_MARKER_KEY).await?.as_deref() == Some(DONE) {
        return Ok(StepOutcome::Done);
    }
    let (chat_id, resumed) = if let Some(chat_id) = active_chat(conn).await? {
        (chat_id, true)
    } else {
        let cursor = cursor_value(conn).await?;
        let Some(chat_id) = next_chat(conn, cursor).await? else {
            write_marker(conn, GLOBAL_MARKER_KEY, DONE).await?;
            return Ok(StepOutcome::Done);
        };
        (chat_id, false)
    };
    let key = chat_marker_key(chat_id);
    let state = marker(conn, &key).await?;
    if state.as_deref() == Some(DONE) {
        if resumed {
            delete_marker(conn, ACTIVE_KEY).await?;
        }
        advance_cursor(conn, chat_id).await?;
        return Ok(StepOutcome::Continue);
    }
    let last_id = state
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    fill_batch(conn, chat_id, &key, last_id, query_limit, report).await?;
    Ok(StepOutcome::Continue)
}

/// Reads and validates the active chat marker, clearing invalid values.
///
/// # Errors
///
/// Returns the SQLite error when reading or clearing the marker fails.
async fn active_chat(conn: &mut sqlx::SqliteConnection) -> Result<Option<i64>, sqlx::Error> {
    let Some(value) = marker(conn, ACTIVE_KEY).await? else {
        return Ok(None);
    };
    if let Ok(chat_id) = value.parse::<i64>() {
        Ok(Some(chat_id))
    } else {
        delete_marker(conn, ACTIVE_KEY).await?;
        Ok(None)
    }
}

/// Reads the persisted sweep cursor.
///
/// # Errors
///
/// Returns the SQLite error when the cursor lookup fails.
async fn cursor_value(conn: &mut sqlx::SqliteConnection) -> Result<Option<i64>, sqlx::Error> {
    Ok(marker(conn, CURSOR_KEY)
        .await?
        .and_then(|value| value.parse::<i64>().ok()))
}

/// Returns rows allowed by both the row and estimated byte budgets.
fn batch_limit(report: &BackfillTick) -> usize {
    let remaining_rows = TICK_MAX_ROWS.saturating_sub(report.rows);
    let remaining_bytes = TICK_MAX_BYTES.saturating_sub(report.bytes);
    let byte_rows = remaining_bytes.checked_div(ROW_BYTES).unwrap_or(0);
    remaining_rows.min(BATCH_ROWS).min(byte_rows)
}

/// Reads one keyset batch, inserts membership in one statement, and stores progress.
///
/// # Errors
///
/// Returns the SQLite error when the batch or progress write fails.
async fn fill_batch(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    key: &str,
    last_id: i64,
    query_limit: usize,
    report: &mut BackfillTick,
) -> Result<(), sqlx::Error> {
    let query_limit_i64 = i64::try_from(query_limit).unwrap_or(i64::MAX);
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT id, author_id, \
                CASE WHEN role = 'user' AND author_id > 0 AND flags = 0 THEN 1 ELSE 0 END \
         FROM chat_messages WHERE chat_id = ? AND id > ? ORDER BY id LIMIT ?",
    )
    .bind(chat_id)
    .bind(last_id)
    .bind(query_limit_i64)
    .fetch_all(&mut *conn)
    .await?;
    let last_row_id = rows.last().map_or(last_id, |row| row.0);
    fill_membership(conn, chat_id, &rows, report).await?;
    if rows.len() < query_limit {
        write_marker(conn, key, DONE).await?;
        advance_cursor(conn, chat_id).await?;
        delete_marker(conn, ACTIVE_KEY).await?;
        report.chats = report.chats.saturating_add(1);
    } else {
        write_marker(conn, key, &last_row_id.to_string()).await?;
        write_marker(conn, ACTIVE_KEY, &chat_id.to_string()).await?;
    }
    Ok(())
}

/// Inserts all eligible authors from one batch with a single statement.
///
/// # Errors
///
/// Returns the SQLite error when the membership insert fails.
async fn fill_membership(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    rows: &[(i64, i64, i64)],
    report: &mut BackfillTick,
) -> Result<(), sqlx::Error> {
    report.bytes = report
        .bytes
        .saturating_add(rows.len().saturating_mul(ROW_BYTES));
    report.rows = report.rows.saturating_add(rows.len());
    let mut authors: Vec<i64> = rows
        .iter()
        .filter(|row| row.2 != 0)
        .map(|row| row.1)
        .collect();
    authors.sort_unstable();
    authors.dedup();
    if authors.is_empty() {
        return Ok(());
    }
    let values = iter::repeat_n("(?, ?)", authors.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("INSERT OR IGNORE INTO chat_authors (chat_id, author_id) VALUES {values}");
    let mut request = sqlx::query(sqlx::AssertSqlSafe(sql));
    for author_id in authors {
        request = request.bind(chat_id).bind(author_id);
    }
    let _: SqliteQueryResult = request.execute(conn).await?;
    Ok(())
}

/// Advances the sweep cursor only past its current value.
///
/// # Errors
///
/// Returns the SQLite error when reading or writing the cursor fails.
async fn advance_cursor(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
) -> Result<(), sqlx::Error> {
    let current = cursor_value(conn).await?;
    if current.is_none_or(|cursor| chat_id > cursor) {
        write_marker(conn, CURSOR_KEY, &chat_id.to_string()).await?;
    }
    Ok(())
}

/// Returns the next chat id greater than the persisted cursor.
///
/// # Errors
///
/// Returns the SQLite error when the chat discovery query fails.
async fn next_chat(
    conn: &mut sqlx::SqliteConnection,
    after_chat: Option<i64>,
) -> Result<Option<i64>, sqlx::Error> {
    let Some(last_chat) = after_chat else {
        return sqlx::query_scalar("SELECT chat_id FROM chat_messages ORDER BY chat_id LIMIT 1")
            .fetch_optional(conn)
            .await;
    };
    sqlx::query_scalar(
        "SELECT chat_id FROM chat_messages WHERE chat_id > ? ORDER BY chat_id LIMIT 1",
    )
    .bind(last_chat)
    .fetch_optional(conn)
    .await
}

/// Builds the `memory_meta` key for one chat's backfill marker.
fn chat_marker_key(chat_id: i64) -> String {
    format!("{CHAT_MARKER_PREFIX}{chat_id}")
}

/// Reads one marker from `memory_meta`.
///
/// # Errors
///
/// Returns the SQLite error when the marker lookup fails.
async fn marker(
    conn: &mut sqlx::SqliteConnection,
    key: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(conn)
        .await
}

/// Writes one marker to `memory_meta`.
///
/// # Errors
///
/// Returns the SQLite error when the marker write fails.
async fn write_marker(
    conn: &mut sqlx::SqliteConnection,
    key: &str,
    value: &str,
) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(conn)
    .await?;
    Ok(())
}

/// Deletes one marker from `memory_meta`.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
async fn delete_marker(conn: &mut sqlx::SqliteConnection, key: &str) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query("DELETE FROM memory_meta WHERE key = ?")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}
