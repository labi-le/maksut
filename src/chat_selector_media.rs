//! Media-only compatibility results for the selector chat search path.

use crate::*;
use core::iter::repeat_n;
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;

/// Maximum media compatibility rows.
const MEDIA_LIMIT: usize = 5;
/// Raw media overfetch bound.
const MEDIA_OVERFETCH: usize = 15;
/// Media text display cap.
const MEDIA_TEXT_MAX: usize = 400;

/// One media compatibility row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct MediaResult {
    /// SQLite row id.
    pub message_id: i64,
    /// Unix timestamp.
    pub created_at: i64,
    /// Display date.
    pub date: String,
    /// Author display name.
    pub author: String,
    /// Effective author id.
    pub author_id: i64,
    /// Capped message text.
    pub text: String,
    /// Telegram message id.
    pub telegram_message_id: i64,
    /// Archived media kind.
    pub media_kind: String,
    /// Content-addressed storage key.
    pub storage_key: String,
    /// Vision description when non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_description: Option<String>,
}

/// Canonical media row tuple.
type MediaRow = (i64, i64, String, i64, String, i64, String, String, String);

/// Inputs for one media-only compatibility query.
pub(crate) struct MediaQuery<'query> {
    /// Chat client holding the raw media index client.
    pub chat: &'query ChatConfig,
    /// SQLite pool.
    pub pool: &'query SqlitePool,
    /// Current chat id.
    pub chat_id: i64,
    /// Triggering Telegram message id.
    pub current_message_id: i32,
    /// Replayed SQLite row ids.
    pub replay_ids: &'query [i64],
    /// Dedicated selector query vector.
    pub query_vector: &'query [f32],
    /// Selector candidate row ids excluded from media results.
    pub excluded: &'query HashSet<i64>,
    /// Shared local selector deadline.
    pub deadline: time::Instant,
}

/// Queries the legacy media index and rechecks canonical SQLite media rows.
///
/// # Errors
///
/// Returns `"media_unavailable"` when the raw client, index, deadline, or SQL fails.
pub(crate) async fn media_results(
    query: &MediaQuery<'_>,
) -> Result<Vec<MediaResult>, &'static str> {
    let chat_id = query.chat_id;
    let current_message_id = query.current_message_id;
    let deadline = query.deadline;
    let remaining = deadline.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err("media_unavailable");
    }
    let Some(client) = query.chat.qdrant.as_ref() else {
        return Err("media_unavailable");
    };
    let model = config().memory.embedding_model.trim();
    if model.is_empty() {
        return Err("media_unavailable");
    }
    let filter = media_filter(chat_id, model, current_message_id);
    let Ok(Ok(hits)) = time::timeout(
        remaining,
        client.query(
            query.query_vector,
            filter,
            MEDIA_OVERFETCH,
            config().memory.search_min_score,
        ),
    )
    .await
    else {
        return Err("media_unavailable");
    };
    let ids: Vec<i64> = hits
        .iter()
        .filter_map(|hit| hit.payload.get("message_id").and_then(Value::as_i64))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let current = i64::from(current_message_id);
    let rows = load_media_rows(
        query.pool,
        chat_id,
        &ids,
        query.replay_ids,
        current,
        deadline,
    )
    .await?;
    Ok(build_media_results(ids, rows, query.excluded))
}

/// Builds the raw media Qdrant filter.
fn media_filter(chat_id: i64, model: &str, current_message_id: i32) -> Value {
    let mut must_not = Vec::new();
    if current_message_id != 0_i32 {
        must_not.push(qdrant::key_match(
            "telegram_message_id",
            json!(i64::from(current_message_id)),
        ));
    }
    qdrant::filter(
        vec![
            qdrant::key_match("kind", json!("media")),
            qdrant::key_match("chat_id", json!(chat_id)),
            qdrant::key_match("model", json!(model)),
        ],
        must_not,
    )
}

/// Loads canonical media rows under the local deadline.
///
/// # Errors
///
/// Returns `"media_unavailable"` when the deadline expires or SQL fails.
async fn load_media_rows(
    pool: &SqlitePool,
    chat_id: i64,
    ids: &[i64],
    replay_ids: &[i64],
    current: i64,
    deadline: time::Instant,
) -> Result<Vec<MediaRow>, &'static str> {
    let mut sql = String::from(
        "SELECT m.id, CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, \
                m.author_name, m.created_at, m.text, c.message_id, c.kind, c.storage_key, \
                COALESCE(b.description, '') \
         FROM chat_messages m \
         JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE m.chat_id = ? AND (m.flags & 16) = 0 \
           AND (m.flags = 0 OR m.flags = 4) AND m.id IN (",
    );
    sql.push_str(&repeat_n("?", ids.len()).collect::<Vec<_>>().join(","));
    sql.push_str(") AND (? = 0 OR m.message_id IS NULL OR m.message_id <> ?)");
    if !replay_ids.is_empty() {
        sql.push_str(" AND m.id NOT IN (");
        sql.push_str(
            &repeat_n("?", replay_ids.len())
                .collect::<Vec<_>>()
                .join(","),
        );
        sql.push(')');
    }
    let mut sql_query = sqlx::query_as::<_, MediaRow>(sqlx::AssertSqlSafe(sql)).bind(chat_id);
    for id in ids {
        sql_query = sql_query.bind(*id);
    }
    sql_query = sql_query.bind(current).bind(current);
    for replay_id in replay_ids {
        sql_query = sql_query.bind(*replay_id);
    }
    let left = deadline.saturating_duration_since(time::Instant::now());
    if left.is_zero() {
        return Err("media_unavailable");
    }
    let Ok(Ok(rows)) = time::timeout(left, sql_query.fetch_all(pool)).await else {
        return Err("media_unavailable");
    };
    Ok(rows)
}

/// Rechecks media rows in hit order and builds bounded display rows.
fn build_media_results(
    ids: Vec<i64>,
    rows: Vec<MediaRow>,
    excluded: &HashSet<i64>,
) -> Vec<MediaResult> {
    let mut by_id: HashMap<i64, MediaRow> = rows.into_iter().map(|row| (row.0, row)).collect();
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for id in ids {
        if results.len() >= MEDIA_LIMIT {
            break;
        }
        if excluded.contains(&id) || !seen.insert(id) {
            continue;
        }
        let Some(row) = by_id.remove(&id) else {
            continue;
        };
        let description = row.8.trim();
        let media_description = (!description.is_empty()).then(|| description.to_owned());
        results.push(MediaResult {
            message_id: row.0,
            created_at: row.3,
            date: format_weekday_time(row.3),
            author: row.2,
            author_id: row.1,
            text: truncate_text(&row.4, MEDIA_TEXT_MAX),
            telegram_message_id: row.5,
            media_kind: row.6,
            storage_key: row.7,
            media_description,
        });
    }
    results
}
