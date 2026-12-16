//! Action texts for the thought-cloud stub while a research pass runs.

use crate::tool_progress::bounded_query;

/// Queries named in the first progress line before summarizing the rest.
const PROGRESS_QUERIES_SHOWN: usize = 2;

/// Opening line naming the queries about to run.
pub(crate) fn progress_start_text(queries: &[String]) -> String {
    if queries.is_empty() {
        return "🔎 Ищу".to_owned();
    }
    let shown = queries
        .iter()
        .take(PROGRESS_QUERIES_SHOWN)
        .map(|query| format!("«{}»", bounded_query(query)))
        .collect::<Vec<_>>()
        .join(", ");
    let rest = queries.len().saturating_sub(PROGRESS_QUERIES_SHOWN);
    if rest == 0 {
        format!("🔎 Ищу: {shown}")
    } else {
        format!("🔎 Ищу: {shown} и ещё {rest}")
    }
}

/// Completed-query counter with the running total of distinct sources.
pub(crate) fn progress_count_text(done: usize, total: usize, sources: usize) -> String {
    format!("📚 {done}/{total} запроса · источников: {sources}")
}

/// Tracker pass phase.
pub(crate) fn tracker_progress_text() -> String {
    "🛠 Ищу на трекерах".to_owned()
}
