use crate::*;
use std::io::Error;

/// Milliseconds elapsed since `start`, saturating at `u64::MAX`.
pub(crate) fn elapsed_ms(start: time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Request line for a search provider: the query itself stays out, only its
/// length does.
pub(crate) fn search_request(provider: &'static str, url: &Url, query: &str) {
    tracing::debug!(
        provider,
        host = url.host_str(),
        query_len = query.chars().count(),
        "search request"
    );
}

/// Logs a provider response without the response body.
pub(crate) fn search_response(provider: &'static str, status: u16, bytes: usize) {
    tracing::debug!(provider, status, bytes, "search response");
}

/// The recency value when the schema allows it, `None` otherwise.
fn known_recency(recency: Option<&str>) -> Option<&str> {
    recency.filter(|value| matches!(*value, "day" | "week" | "month" | "year"))
}

/// Only schema-approved values reach a log field; anything else keeps its
/// length and collapses to `None`.
pub(crate) fn content_kind(content_type: &str) -> &'static str {
    let lowered = content_type.to_ascii_lowercase();
    if lowered.contains("html") {
        "html"
    } else if lowered.contains("json") {
        "json"
    } else if lowered.contains("xml") {
        "xml"
    } else if lowered.starts_with("image/") {
        "image"
    } else if lowered.starts_with("text/") {
        "text"
    } else {
        "other"
    }
}

/// Stable label for a provider finish reason.
pub(crate) fn finish_kind(reason: &str) -> &'static str {
    match reason {
        "stop" => "stop",
        "length" => "length",
        "tool_calls" => "tool_calls",
        "content_filter" => "content_filter",
        _ => "other",
    }
}

/// Logs a completed search without the query text.
pub(crate) fn search_finished(
    provider: SearchProvider,
    recency: Option<&str>,
    hits: usize,
    elapsed: u64,
) {
    tracing::info!(
        provider = ?provider,
        recency = known_recency(recency),
        recency_len = recency.map_or(0, |value| value.chars().count()),
        hits,
        elapsed_ms = elapsed,
        "search finished"
    );
}

/// Logs a failed search with the classified failure and no query text.
pub(crate) fn search_failed(
    provider: SearchProvider,
    recency: Option<&str>,
    error: SearchFailure,
    elapsed: u64,
) {
    tracing::warn!(
        provider = ?provider,
        recency = known_recency(recency),
        recency_len = recency.map_or(0, |value| value.chars().count()),
        error = ?error,
        elapsed_ms = elapsed,
        "search failed"
    );
}

/// Logs how many files and matches a confined code inspection found.
pub(crate) fn code_inspect_finished(files: usize, matches: usize, started: time::Instant) {
    tracing::debug!(
        files,
        matches,
        elapsed_ms = elapsed_ms(started),
        "code inspection finished"
    );
}

/// Logs the size of an extracted `read_url` page.
pub(crate) fn read_url_extracted(chars: usize, links: usize) {
    tracing::debug!(chars, links, "read_url extracted");
}

/// Logs the sanitized kind and length of a `read_url` content type.
pub(crate) fn read_url_response_type(content_type: &str) {
    tracing::debug!(
        content_type = content_kind(content_type),
        content_type_len = content_type.chars().count(),
        "read_url response type"
    );
}

/// Logs one delivery batch outcome.
pub(crate) fn delivery_batch(delivered: usize, failed: bool) {
    tracing::info!(delivered, failed, "batch result");
}

/// Logs a failed queue-file write with its error kind.
pub(crate) fn queue_write_failed(path: &Path, error: &Error) {
    tracing::warn!(file = ?path.file_name(), kind = ?error.kind(), "queue write failed");
}

/// Logs only the key names of one tool-call argument object.
pub(crate) fn tool_call_args(args: &Value, args_len: usize) {
    tracing::debug!(
        args = ?args
            .as_object()
            .map(|map| map.keys().map(String::as_str).collect::<Vec<_>>()),
        args_len,
        "tool call"
    );
}

/// One line per dispatched tool call: `info` because a turn's latency and token
/// cost are read from these, and the tool name is the only identifier needed.
pub(crate) fn tool_finished(
    tool: &str,
    result_bytes: usize,
    elapsed_ms: u64,
    outcome: &'static str,
) {
    tracing::info!(tool, result_bytes, elapsed_ms, outcome, "tool finished");
}

/// Tool result prefixes that mark a failed call.
const ERROR_PREFIXES: &[&str] = &[
    "ошибка",
    "не удалось",
    "не отправлено",
    "лимит",
    "недоступ",
    "некоррект",
    "таймаут",
    "можно ",
    "укажи ",
    "нужен ",
    "нужна ",
    "файл не ",
    "ссылка не",
    "хост ",
    "инструмент ",
    "статистика ",
    "поиск ",
    "пусто",
    "ничего ",
    "read_url:",
    "chat_search:",
];

/// Tool results are unstructured text, so this is a best-effort log label, not
/// a control-flow decision: a failed tool still returns its own WARN line.
pub(crate) fn tool_outcome(text: &str) -> &'static str {
    let trimmed = text.trim_start();
    if trimmed.is_empty()
        || ERROR_PREFIXES
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
    {
        "error"
    } else {
        "ok"
    }
}

/// Logs the start of a Telegraph publish.
pub(crate) fn telegraph_start(host: Option<&str>, chars: usize, nodes: usize) {
    tracing::info!(host, chars, nodes, "telegraph publish start");
}

/// Logs a finished Telegraph publish with its elapsed time.
pub(crate) fn telegraph_finished(host: Option<&str>, started: time::Instant) {
    tracing::info!(
        host,
        elapsed_ms = elapsed_ms(started),
        "telegraph publish finished"
    );
}

/// Logs that a Telegraph publish failed and the reply falls back to chunks.
pub(crate) fn telegraph_fallback(chars: usize) {
    tracing::warn!(
        chars,
        "telegraph publish unavailable; falling back to chunks"
    );
}

/// Logs why a media candidate was not selected, with sanitized detail and URL
/// path (never query).
pub(crate) fn media_not_selected(stage: &str, detail: &str, url: &Url) {
    tracing::warn!(
        stage,
        detail,
        host = url.host_str(),
        path = url.path(),
        "media not selected"
    );
}

/// Logs a failed download stage with sanitized detail, URL path (never query),
/// internal reason and elapsed time.
pub(crate) fn download_failed(
    stage: &str,
    detail: &str,
    url: &Url,
    reason: &str,
    started: time::Instant,
) {
    let sanitized = sanitize_text(reason);
    tracing::warn!(
        stage,
        detail,
        host = url.host_str(),
        path = url.path(),
        reason = sanitized.as_str(),
        elapsed_ms = elapsed_ms(started),
        "download failed"
    );
}

/// Logs how many media files were found, skipped and delivered.
pub(crate) fn media_finished(
    found: usize,
    skipped: usize,
    delivered: usize,
    started: time::Instant,
) {
    tracing::info!(
        found,
        skipped,
        delivered,
        elapsed_ms = elapsed_ms(started),
        "media handled"
    );
}

/// Logs the replayed context size without the prompt text.
pub(crate) fn chat_context(history: usize, prompt: &str) {
    tracing::debug!(
        history,
        prompt_chars = prompt.chars().count(),
        "chat context loaded"
    );
}

/// Logs one LLM round's token cap and feature state.
pub(crate) fn llm_round(round: usize, max_tokens: u32, reasoning: bool, research: bool) {
    tracing::debug!(round, max_tokens, reasoning, research, "llm round");
}

/// Logs what a delivered chat reply carried; `sticker` is the requested flag
/// while `sticker_delivered` records the Telegram outcome.
pub(crate) fn chat_reply_delivered(
    reply: &ChatReply,
    delivered: bool,
    text: bool,
    sticker_delivered: bool,
) {
    tracing::info!(
        delivered,
        text,
        sticker = reply.sticker.is_some(),
        sticker_delivered,
        decision = reply.decision.is_some(),
        "chat reply delivered"
    );
}

/// Logs the built request's shape without its body.
pub(crate) fn llm_request_built(messages: usize, bytes: usize, temperature: f64) {
    tracing::debug!(messages, bytes, temperature, "llm request built");
}

/// Logs a completed LLM response with its token usage.
pub(crate) fn llm_response(
    started: time::Instant,
    finish_reason: &str,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
) {
    tracing::info!(
        elapsed_ms = elapsed_ms(started),
        finish_reason = finish_kind(finish_reason),
        input_tokens,
        output_tokens,
        "llm response"
    );
}
