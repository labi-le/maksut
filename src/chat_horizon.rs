//! Bounded canonical SQLite reads for selector indexing and retrieval.

use crate::*;
use core::iter::repeat_n;

/// One canonical chat row with SQLite-owned metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CanonicalRow {
    /// SQLite row id.
    pub id: i64,
    /// Effective author id, zero for assistant rows.
    pub author_id: i64,
    /// Author display name.
    pub author_name: String,
    /// Unix timestamp.
    pub created_at: i64,
    /// Telegram message id when known.
    pub telegram_message_id: Option<i64>,
    /// Full message text.
    pub text: String,
}

/// Metadata tuple returned by the horizon length pass.
type HorizonMeta = (i64, i64, String, i64, Option<i64>, i64);

/// Formats a database failure string.
fn db_error(error: &sqlx::Error) -> String {
    format!("database: {error}")
}

/// Builds a comma-separated SQL placeholder list.
fn placeholders(count: usize) -> String {
    repeat_n("?", count).collect::<Vec<_>>().join(",")
}

/// Converts a SQLite byte count to a bounded `usize`.
fn text_bytes(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

/// Loads the newest eligible rows under the row and text byte caps.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_horizon(
    pool: &SqlitePool,
    chat_id: i64,
    max_rows: usize,
    max_bytes: usize,
) -> Result<Vec<CanonicalRow>, String> {
    if max_rows == 0 || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let limit = i64::try_from(max_rows).map_err(|_error| "horizon row limit".to_owned())?;
    let metadata: Vec<HorizonMeta> = sqlx::query_as(
        "SELECT id, CASE WHEN role = 'assistant' THEN 0 ELSE author_id END, \
                author_name, created_at, message_id, length(CAST(text AS BLOB)) \
         FROM chat_messages \
         WHERE chat_id = ? AND flags = 0 AND trim(text) <> '' \
           AND role IN ('user', 'assistant') \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(chat_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| db_error(&error))?;
    let mut selected = Vec::with_capacity(metadata.len());
    let mut bytes = 0_usize;
    for row in metadata {
        if selected.len() >= max_rows {
            break;
        }
        let row_bytes = text_bytes(row.5);
        if bytes.saturating_add(row_bytes) > max_bytes {
            break;
        }
        bytes = bytes.saturating_add(row_bytes);
        selected.push(row);
    }
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = selected.iter().map(|row| row.0).collect();
    let sql = format!(
        "SELECT id, text FROM chat_messages \
         WHERE chat_id = ? AND flags = 0 AND trim(text) <> '' \
           AND role IN ('user', 'assistant') AND id IN ({})",
        placeholders(ids.len())
    );
    let mut query = sqlx::query_as::<_, (i64, String)>(sqlx::AssertSqlSafe(sql)).bind(chat_id);
    for id in &ids {
        query = query.bind(*id);
    }
    let texts: HashMap<i64, String> = query
        .fetch_all(pool)
        .await
        .map_err(|error| db_error(&error))?
        .into_iter()
        .collect();
    let mut rows = Vec::with_capacity(selected.len());
    for (id, author_id, author_name, created_at, telegram_message_id, _) in
        selected.into_iter().rev()
    {
        if let Some(text) = texts.get(&id) {
            rows.push(CanonicalRow {
                id,
                author_id,
                author_name,
                created_at,
                telegram_message_id,
                text: text.clone(),
            });
        }
    }
    Ok(rows)
}

/// Maximum eligible pre-horizon rows scanned for selector context.
pub(crate) const PRIOR_SCAN_LIMIT: usize = 64;

/// Bounded pre-horizon rows plus whether older eligible rows may exist.
pub(crate) struct PriorScan {
    /// Eligible pre-horizon rows in chronological id order.
    pub rows: Vec<CanonicalRow>,
    /// Whether every eligible pre-horizon row was loaded.
    pub complete: bool,
}

/// Loads a bounded suffix of eligible pre-horizon rows with text prefix only.
///
/// Pre-horizon rows serve only as frozen context, which truncates each context
/// row to `CONTEXT_ROW_CHARS`; fetching that prefix keeps bytes explicitly
/// bounded while preserving policy semantics.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_pre_horizon_scan(
    pool: &SqlitePool,
    chat_id: i64,
    before_id: i64,
    limit: usize,
) -> Result<PriorScan, String> {
    if limit == 0 {
        return Ok(PriorScan {
            rows: Vec::new(),
            complete: false,
        });
    }
    let limit_i64 = i64::try_from(limit).map_err(|_error| "prior limit".to_owned())?;
    let mut rows: Vec<(i64, i64, String, i64, Option<i64>, String)> = sqlx::query_as(
        "SELECT id, CASE WHEN role = 'assistant' THEN 0 ELSE author_id END, \
                author_name, created_at, message_id, substr(text, 1, 200) \
         FROM chat_messages \
         WHERE chat_id = ? AND flags = 0 AND trim(text) <> '' \
           AND role IN ('user', 'assistant') AND id < ? \
         ORDER BY id DESC LIMIT ?",
    )
    .bind(chat_id)
    .bind(before_id)
    .bind(limit_i64)
    .fetch_all(pool)
    .await
    .map_err(|error| db_error(&error))?;
    let complete = rows.len() < limit;
    rows.reverse();
    let mapped = rows
        .into_iter()
        .map(
            |(id, author_id, author_name, row_created_at, telegram_message_id, text)| {
                CanonicalRow {
                    id,
                    author_id,
                    author_name,
                    created_at: row_created_at,
                    telegram_message_id,
                    text,
                }
            },
        )
        .collect();
    Ok(PriorScan {
        rows: mapped,
        complete,
    })
}
