//! Canonical recall row selection and bounded JSON data-block rendering.

use crate::*;
use core::slice::from_ref;
use serde_json::json;
use std::collections::HashSet;

/// Maximum canonical rows rendered into the prompt.
const SELECT_LIMIT: usize = 5;
/// Character cap for one rendered row text.
const ROW_MAX_CHARS: usize = 400;
/// Character cap for the serialized JSON data block.
const BLOCK_MAX_CHARS: usize = 4000;

/// One Qdrant hit reduced to canonical row id and score.
pub(crate) struct ScoredHit {
    /// SQLite `chat_messages.id` read from the payload.
    pub row_id: i64,
    /// Qdrant similarity score.
    pub score: f32,
}

/// One canonical chat row rebuilt from SQLite columns.
pub(crate) struct CanonicalRow {
    /// SQLite row id.
    pub id: i64,
    /// Author id, normalized to zero for assistant rows.
    pub author_id: i64,
    /// Author display name.
    pub author_name: String,
    /// Unix timestamp in seconds.
    pub created_at: i64,
    /// Full stored text.
    pub text: String,
}

/// Selects bounded canonical rows and serializes the JSON data block.
pub(crate) fn render_selected(
    candidates: &[ScoredHit],
    rows_by_id: &HashMap<i64, CanonicalRow>,
) -> (Option<String>, usize) {
    let mut selected_rows: Vec<Value> = Vec::new();
    let mut seen_texts = HashSet::new();
    for candidate in candidates {
        if selected_rows.len() >= SELECT_LIMIT {
            break;
        }
        let Some(row) = rows_by_id.get(&candidate.row_id) else {
            continue;
        };
        if !seen_texts.insert(normalize_dedupe_text(&row.text)) {
            continue;
        }
        let truncated = truncate_text(&row.text, ROW_MAX_CHARS);
        let entry = render_row(row, &truncated);
        selected_rows.push(entry);
        if block_len(&selected_rows) <= BLOCK_MAX_CHARS {
            continue;
        }
        drop(selected_rows.pop());
        if selected_rows.is_empty()
            && let Some(fitted) = fit_single_row(row)
        {
            selected_rows.push(fitted);
        }
        break;
    }
    if selected_rows.is_empty() {
        return (None, 0);
    }
    let selected = selected_rows.len();
    (Some(render_block(&selected_rows)), selected)
}

/// Renders one canonical row with every dynamic field as a JSON string.
fn render_row(row: &CanonicalRow, text: &str) -> Value {
    json!({
        "message_id": row.id.to_string(),
        "author": row.author_name.as_str(),
        "author_id": row.author_id.to_string(),
        "created_at": row.created_at.to_string(),
        "date": format_weekday_time(row.created_at),
        "text": text,
    })
}

/// Serializes the selected rows as one JSON object.
fn render_block(rows: &[Value]) -> String {
    json!({"rows": rows}).to_string()
}

/// Serialized character length of a candidate block.
fn block_len(rows: &[Value]) -> usize {
    render_block(rows).chars().count()
}

/// Shrinks a single oversized row until its block fits the total cap.
fn fit_single_row(row: &CanonicalRow) -> Option<Value> {
    let mut max_chars = ROW_MAX_CHARS;
    while max_chars > 0 {
        let truncated = truncate_text(&row.text, max_chars);
        let entry = render_row(row, &truncated);
        if block_len(from_ref(&entry)) <= BLOCK_MAX_CHARS {
            return Some(entry);
        }
        max_chars = max_chars.saturating_sub(8);
    }
    let entry = render_row(row, "");
    (block_len(from_ref(&entry)) <= BLOCK_MAX_CHARS).then_some(entry)
}

/// Lowercases and collapses whitespace so duplicate text is filtered deterministically.
fn normalize_dedupe_text(text: &str) -> String {
    let mut normalized = String::new();
    for word in text.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(&word.to_lowercase());
    }
    normalized
}
