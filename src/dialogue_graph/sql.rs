//! SQL reads and row clipping for bounded dialogue graph traversal.

use super::{RawRow, Request};
use crate::time;
use core::iter::repeat_n;

/// Raw row columns clipped to the caller's scalar limits before crossing into Rust.
fn raw_columns(author_limit: usize, body_limit: usize) -> String {
    format!(
        "m.id, m.message_id, \
         CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, \
         substr(m.author_name, 1, {author_limit}), m.role, \
         CASE WHEN ? THEN substr(m.text, 1, {body_limit}) ELSE '' END, \
         m.flags, m.created_at, m.thread_id, \
         m.reply_to_message_id, m.trigger_message_id, \
         CASE WHEN (trim(m.text) <> '' \
             AND instr(m.text, '<tool_call') = 0 \
             AND instr(m.text, '</tool_call') = 0 \
             AND instr(m.text, char(65372)) = 0) THEN 1 ELSE 0 END"
    )
}

/// SQLite row tuple decoded into [`RawRow`].
type RawTuple = (
    i64,
    Option<i64>,
    i64,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    i64,
);

impl From<RawTuple> for RawRow {
    fn from(row: RawTuple) -> Self {
        let (
            id,
            message_id,
            author_id,
            author_name,
            role,
            text,
            flags,
            created_at,
            thread_id,
            reply_to,
            trigger,
            text_ok,
        ) = row;
        Self {
            id,
            message_id,
            author_id,
            author_name,
            role,
            text,
            flags,
            created_at,
            thread_id,
            reply_to,
            trigger,
            text_ok,
        }
    }
}

/// Awaits one SQL future under the remaining shared deadline.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn bounded_query<T, F>(
    deadline: time::Instant,
    future: F,
) -> Result<T, &'static str>
where
    F: Future<Output = Result<T, sqlx::Error>>,
{
    let left = deadline.saturating_duration_since(time::Instant::now());
    if left.is_zero() {
        return Err(super::ERR_TIMEOUT);
    }
    match time::timeout(left, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err(super::ERR_STORAGE),
        Err(_) => Err(super::ERR_TIMEOUT),
    }
}

/// Builds a comma-separated SQL placeholder list.
fn placeholders(count: usize) -> String {
    repeat_n("?", count).collect::<Vec<_>>().join(",")
}

/// Fetches stored rows by canonical id within one chat.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn fetch_seed_rows(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    ids: &[i64],
    request: &Request<'_>,
) -> Result<Vec<RawRow>, &'static str> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let columns = raw_columns(request.author_limit, request.body_limit);
    let sql = format!(
        "SELECT {columns} FROM chat_messages m \
         WHERE m.chat_id = ? AND m.id IN ({})",
        placeholders(ids.len())
    );
    let load_text = request.load_text && request.seed_text;
    let mut query = sqlx::query_as::<_, RawTuple>(sqlx::AssertSqlSafe(sql))
        .bind(i64::from(load_text))
        .bind(chat_id);
    for id in ids {
        query = query.bind(*id);
    }
    let rows = bounded_query(request.deadline, query.fetch_all(&mut *conn)).await?;
    Ok(rows.into_iter().map(RawRow::from).collect())
}

/// Fetches raw rows for each Telegram key, capping matches per key at two.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn fetch_rows_by_keys(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    keys: &[i64],
    request: &Request<'_>,
) -> Result<Vec<RawRow>, &'static str> {
    let columns = raw_columns(request.author_limit, request.body_limit);
    let part = format!(
        "SELECT * FROM (SELECT {columns} FROM chat_messages m \
         WHERE m.chat_id = ? AND m.message_id = ? LIMIT 2)"
    );
    let sql = repeat_n(part.as_str(), keys.len())
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let load_text = request.load_text;
    let mut query = sqlx::query_as::<_, RawTuple>(sqlx::AssertSqlSafe(sql));
    for key in keys {
        query = query.bind(i64::from(load_text)).bind(chat_id).bind(*key);
    }
    let rows = bounded_query(request.deadline, query.fetch_all(&mut *conn)).await?;
    Ok(rows.into_iter().map(RawRow::from).collect())
}

/// Resolves Telegram key owners, capping matches per key at two.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn fetch_key_identities(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    keys: &[i64],
    deadline: time::Instant,
) -> Result<Vec<(Option<i64>, i64)>, &'static str> {
    let part = "SELECT message_id, id FROM (SELECT message_id, id FROM chat_messages \
                WHERE chat_id = ? AND message_id = ? LIMIT 2)";
    let sql = repeat_n(part, keys.len())
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let mut query = sqlx::query_as::<_, (Option<i64>, i64)>(sqlx::AssertSqlSafe(sql));
    for key in keys {
        query = query.bind(chat_id).bind(*key);
    }
    bounded_query(deadline, query.fetch_all(&mut *conn)).await
}

/// Fetches up to `limit` newest raw replies for each seed key.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn fetch_reverse_rows(
    conn: &mut sqlx::SqliteConnection,
    chat_id: i64,
    seed_keys: &[i64],
    limit: usize,
    request: &Request<'_>,
) -> Result<Vec<RawRow>, &'static str> {
    let limit_i64 = i64::try_from(limit).unwrap_or(1);
    let columns = raw_columns(request.author_limit, request.body_limit);
    let part = if request.max_row_id.is_some() {
        format!(
            "SELECT * FROM (SELECT {columns} FROM chat_messages m \
             WHERE m.chat_id = ? AND m.reply_to_message_id = ? AND m.id <= ? \
             ORDER BY m.id DESC LIMIT ?)"
        )
    } else {
        format!(
            "SELECT * FROM (SELECT {columns} FROM chat_messages m \
             WHERE m.chat_id = ? AND m.reply_to_message_id = ? \
             ORDER BY m.id DESC LIMIT ?)"
        )
    };
    let sql = repeat_n(part.as_str(), seed_keys.len())
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let load_text = request.load_text;
    let mut query = sqlx::query_as::<_, RawTuple>(sqlx::AssertSqlSafe(sql));
    for seed_key in seed_keys {
        query = query
            .bind(i64::from(load_text))
            .bind(chat_id)
            .bind(*seed_key);
        if let Some(max_id) = request.max_row_id {
            query = query.bind(max_id);
        }
        query = query.bind(limit_i64);
    }
    let rows = bounded_query(request.deadline, query.fetch_all(&mut *conn)).await?;
    Ok(rows.into_iter().map(RawRow::from).collect())
}
