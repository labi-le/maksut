//! Phase texts for the «думаю» stub while a research pass runs.

use crate::chat_stub::STUB_TEXT;
use crate::research::sanitize_research_text;

/// Character cap for one query echoed in the progress line.
const PROGRESS_QUERY_CHARS: usize = 60;

/// Queries named in the first progress line before summarizing the rest.
const PROGRESS_QUERIES_SHOWN: usize = 2;

/// Opening line naming the queries about to run.
pub(crate) fn progress_start_text(queries: &[String]) -> String {
    if queries.is_empty() {
        return format!("{STUB_TEXT} ищу");
    }
    let shown = queries
        .iter()
        .take(PROGRESS_QUERIES_SHOWN)
        .map(|query| format!("«{}»", progress_query(query)))
        .collect::<Vec<_>>()
        .join(", ");
    let rest = queries.len().saturating_sub(PROGRESS_QUERIES_SHOWN);
    if rest == 0 {
        format!("{STUB_TEXT} ищу: {shown}")
    } else {
        format!("{STUB_TEXT} ищу: {shown} и ещё {rest}")
    }
}

/// Completed-query counter with the running total of distinct sources.
pub(crate) fn progress_count_text(done: usize, total: usize, sources: usize) -> String {
    format!("{STUB_TEXT} {done}/{total} запросов, источников: {sources}")
}

/// Tracker pass phase.
pub(crate) fn tracker_progress_text() -> String {
    format!("{STUB_TEXT} ищу на трекерах")
}

/// Terminal phase shown right before the answer replaces the stub.
pub(crate) fn answer_progress_text() -> String {
    format!("{STUB_TEXT} пишу ответ")
}

/// One query for the status line, sanitized and capped.
///
/// The cap cuts on a word boundary, so the truncated text can be shorter than
/// `PROGRESS_QUERY_CHARS`; whether it lost content is decided by sanitizing
/// the whole query and comparing its length with the cap.
fn progress_query(query: &str) -> String {
    let mut text = sanitize_research_text(query, PROGRESS_QUERY_CHARS);
    let full = sanitize_research_text(query, query.chars().count().max(PROGRESS_QUERY_CHARS));
    if full.chars().count() > PROGRESS_QUERY_CHARS {
        text.push('…');
    }
    text
}
