//! Bounded canonical recent exact-phrase rows for selector search.

use crate::chat_search_selector_policy::RENDER_BLOCK_MAX;
use crate::chat_search_selector_render::{CanonicalOutputRow, ContextOutputRow, RenderedSelection};
use crate::*;
use core::slice::from_ref;
use serde::Serialize;
use std::collections::HashSet;

/// Newest raw same-chat rows considered, matching the replay window bound.
const RAW_ROWS: i64 = 200;

/// One canonical recent exact-phrase row in the ordinary `recent` shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct RecentOutputRow {
    /// SQLite row id eligible for `select_reply_target`.
    pub message_id: i64,
    /// Unix timestamp of the message.
    pub created_at: i64,
    /// Display timestamp.
    pub date: String,
    /// Author display name.
    pub author: String,
    /// Telegram author id.
    pub author_id: i64,
    /// Excerpt around the matched phrase.
    pub text: String,
}

/// Inputs for one bounded recent exact-phrase lookup.
pub(crate) struct RecentQuery<'query> {
    /// SQLite pool.
    pub pool: &'query SqlitePool,
    /// Current chat id.
    pub chat_id: ChatId,
    /// Triggering Telegram message id.
    pub current_message_id: i32,
    /// Search query.
    pub query: &'query str,
    /// Turn-start unix timestamp.
    pub now: i64,
    /// Newest published selector snapshot row id.
    pub snapshot_max_id: Option<i64>,
    /// Replayed prompt row ids excluded from selector candidates.
    pub replay_ids: &'query [i64],
    /// Row ids already present in selector rows, context, and media.
    pub exclude_ids: &'query HashSet<i64>,
    /// Author-scoped text keys already shown by the selector.
    pub exclude_texts: HashSet<(i64, String)>,
}

/// Fold the same way for the query, deduplication and excerpt offsets.
fn fold(ch: char) -> impl Iterator<Item = char> {
    ch.to_lowercase()
        .map(|lower| if lower == 'ё' { 'е' } else { lower })
}

/// Author-scoped text key for duplicate suppression.
pub(crate) fn dedupe_key(author_id: i64, text: &str) -> (i64, String) {
    (author_id, text.chars().flat_map(fold).collect())
}

/// Map only the matched span back to source characters. A full offset table
/// would cost more than the text itself, even for rows with no match.
fn excerpt(text: &str, start: usize, end: usize, cap: usize) -> Option<String> {
    let mut offset = 0_usize;
    let mut first = 0_usize;
    for (i, ch) in text.chars().enumerate() {
        if offset <= start {
            first = i;
        }
        offset = offset.saturating_add(fold(ch).map(char::len_utf8).sum::<usize>());
        if offset >= end {
            let width = i.saturating_add(1).saturating_sub(first);
            let spare = cap.checked_sub(width)?;
            let begin = first
                .saturating_sub(spare.checked_div(2).unwrap_or_default())
                .min(text.chars().count().saturating_sub(cap));
            return Some(text.chars().skip(begin).take(cap).collect());
        }
    }
    None
}

/// Reads the trigger, eligibility and text in one SQLite snapshot. Apply the
/// raw row limit before filtering and the cumulative byte cap before returning text.
///
/// # Errors
///
/// Returns a static reason if the canonical read fails.
pub(crate) async fn load(mut query: RecentQuery<'_>) -> Result<Vec<RecentOutputRow>, &'static str> {
    let memory = &config().memory;
    let phrase: String = query.query.trim().chars().flat_map(fold).collect();
    if phrase.is_empty() || query.current_message_id <= 0_i32 || memory.search_recent_messages == 0
    {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "WITH trigger_row AS (SELECT id, thread_id FROM chat_messages \
           WHERE chat_id = ? AND message_id = ? AND role = 'user' ORDER BY id DESC LIMIT 1), \
         tail AS (SELECT id FROM chat_messages WHERE chat_id = ? ORDER BY id DESC LIMIT ?), \
         eligible AS (SELECT m.id, SUM(length(CAST(m.text AS BLOB))) OVER (ORDER BY m.id DESC) AS bytes \
           FROM tail JOIN chat_messages m ON m.id = tail.id CROSS JOIN trigger_row t \
           WHERE m.id < t.id AND m.thread_id IS t.thread_id AND (t.thread_id IS NULL OR t.thread_id BETWEEN 0 AND 2147483647) \
           AND m.role = 'user' AND m.author_id > 0 AND m.flags = 0 AND m.created_at <= ? \
           AND m.message_id BETWEEN 1 AND 2147483647 AND m.message_id <> ? \
           AND NOT EXISTS (SELECT 1 FROM chat_media c WHERE c.chat_id = m.chat_id AND c.message_id = m.message_id) \
           AND (m.id > ?",
    );
    if !query.replay_ids.is_empty() {
        sql.push_str(" OR m.id IN (");
        sql.push_str(&chat_selector_store::placeholders(query.replay_ids.len()));
        sql.push(')');
    }
    sql.push_str(
        ")) SELECT m.id, m.author_id, m.author_name, m.created_at, m.text \
        FROM eligible e JOIN chat_messages m ON m.id = e.id WHERE e.bytes <= ? ORDER BY m.id DESC",
    );
    let mut read = sqlx::query_as::<_, (i64, i64, String, i64, String)>(sqlx::AssertSqlSafe(sql))
        .bind(query.chat_id.0)
        .bind(query.current_message_id)
        .bind(query.chat_id.0)
        .bind(RAW_ROWS)
        .bind(query.now)
        .bind(query.current_message_id)
        .bind(query.snapshot_max_id.unwrap_or(0));
    for id in query.replay_ids {
        read = read.bind(*id);
    }
    let rows = read
        .bind(i64::try_from(memory.chat_search_window_bytes).unwrap_or(i64::MAX))
        .fetch_all(query.pool)
        .await
        .map_err(|_error| "selector_recent_unavailable")?;
    let mut hits = Vec::new();
    for (id, author_id, author, created_at, text) in rows {
        if query.exclude_ids.contains(&id) || matches!(text.trim(), "" | "[вложение]") {
            continue;
        }
        let key = dedupe_key(author_id, &text);
        let Some(start) = key.1.find(&phrase) else {
            continue;
        };
        if !query.exclude_texts.insert(key) {
            continue;
        }
        let Some(snippet) = excerpt(
            &text,
            start,
            start.saturating_add(phrase.len()),
            memory.search_chunk_chars,
        ) else {
            continue;
        };
        hits.push(RecentOutputRow {
            message_id: id,
            created_at,
            date: format_weekday_time(created_at),
            author,
            author_id,
            text: snippet,
        });
        if hits.len() >= memory.search_recent_messages.min(5) {
            break;
        }
    }
    Ok(hits)
}

/// Serializes the evidence sections for budget accounting.
fn evidence_chars_parts(
    rows: &[CanonicalOutputRow],
    context_rows: &[ContextOutputRow],
    linked_evidence: Option<&str>,
    recent: &[RecentOutputRow],
) -> usize {
    #[derive(Serialize)]
    struct Envelope<'rows> {
        rows: &'rows [CanonicalOutputRow],
        context_rows: &'rows [ContextOutputRow],
        #[serde(skip_serializing_if = "Option::is_none")]
        linked_evidence: Option<&'rows str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        recent: Option<&'rows [RecentOutputRow]>,
    }
    serde_json::to_string(&Envelope {
        rows,
        context_rows,
        linked_evidence,
        recent: (!recent.is_empty()).then_some(recent),
    })
    .map_or(usize::MAX, |value| value.chars().count())
}

/// Compact evidence character count including recent exact hits.
pub(crate) fn evidence_chars(rendered: &RenderedSelection, recent: &[RecentOutputRow]) -> usize {
    evidence_chars_parts(
        &rendered.rows,
        &rendered.context_rows,
        rendered.linked_evidence.as_deref(),
        recent,
    )
}

/// Keep selected sources intact. Reserve space for the newest matching
/// original before optional evidence, then fit further matches if possible.
pub(crate) fn fit_evidence_budget(
    rendered: &mut RenderedSelection,
    recent: &mut Vec<RecentOutputRow>,
) {
    let Some(first) = recent.first() else { return };
    let one = from_ref(first);
    if evidence_chars(rendered, one) > RENDER_BLOCK_MAX {
        if evidence_chars_parts(&rendered.rows, &[], None, one) > RENDER_BLOCK_MAX {
            recent.clear();
            return;
        }
        rendered.linked_evidence = None;
        let mut low = 0_usize;
        let mut high = rendered.context_rows.len();
        while low < high {
            let mid = low.saturating_add(high.saturating_sub(low).div_ceil(2));
            let context = rendered.context_rows.get(..mid).unwrap_or_default();
            if evidence_chars_parts(&rendered.rows, context, None, one) <= RENDER_BLOCK_MAX {
                low = mid;
            } else {
                high = mid.saturating_sub(1);
            }
        }
        rendered.context_rows.truncate(low);
    }
    while recent.len() > 1 && evidence_chars(rendered, recent) > RENDER_BLOCK_MAX {
        drop(recent.pop());
    }
}
