use crate::*;
use std::io::Error;

/// Two shapes only: `abc***xy` for a credential of 12+ characters, `***` below
/// that. The width never follows the input, because the length of a key is
/// itself metadata about the secret.
const MASK_SHORT: &str = "***";
/// Ceilings for values that reach a log field. A log line stays greppable
/// without letting one message, prompt or tool argument fill the disk.
pub(crate) const MAX_TEXT_CHARS: usize = 200;
/// Cap for a serialized JSON argument or result logged as one field.
pub(crate) const MAX_JSON_CHARS: usize = 400;

/// `BOT_TOKEN` and `LLM_API_KEY` never reach this helper: callers log only
/// whether they are configured, so no form of the value, not even a mask, can
/// be reconstructed.
///
/// The mask has a fixed shape: three visible leading characters, three stars,
/// two visible trailing characters for a value of 12+ characters, and a bare
/// `***` below that. The length of the secret is never revealed.
pub(crate) fn mask_secret(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 12 {
        return MASK_SHORT.to_owned();
    }
    let head: String = chars.iter().take(3).collect();
    let tail: String = chars.iter().skip(chars.len().saturating_sub(2)).collect();
    format!("{head}***{tail}")
}

/// Masks credential-like tokens and assignment values inside free text and
/// caps the result.
///
/// Ordinary words and identifiers survive, so a trace line stays readable,
/// while credential tokens and values after `key:`/`key=` assignments are
/// masked. This is the `trace` backstop: raw user messages, prompts and model
/// replies must not be logged at `info` or `debug` in the first place.
pub(crate) fn sanitize_text(text: &str) -> String {
    sanitize_text_with_limit(text, MAX_TEXT_CHARS)
}

/// Masks credential-like tokens and assignment values inside free text and
/// caps the result at `max` characters.
///
/// The chat audit needs its own field and artifact limits, which are larger
/// than a log line. Once an assignment separates its value by whitespace, the
/// rest of that field is masked rather than guessing where a space-containing
/// secret ends.
pub(crate) fn sanitize_text_with_limit(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut mask_rest = false;
    let mut pending = None;
    let mut words = text.split_whitespace();
    while let Some(word) = pending.take().or_else(|| words.next()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let probe = trim_token_punctuation(word);
        if mask_rest {
            out.push_str(&mask_secret(probe));
        } else if is_credential(word, probe) {
            out.push_str(&mask_secret(probe));
            mask_rest = ends_with_assignment_separator(word);
        } else if ends_with_key_name(word, "api") {
            let next = words.next();
            if let (Some(next_word), Some(mask_after)) = (next, next.and_then(api_key_continuation))
            {
                out.push_str(&mask_secret(probe));
                out.push(' ');
                out.push_str(&mask_secret(trim_token_punctuation(next_word)));
                mask_rest = mask_after;
            } else {
                pending = next;
                out.push_str(word);
            }
        } else {
            out.push_str(word);
        }
        if out.chars().count() >= max {
            break;
        }
    }
    cap(&out, max)
}

/// Punctuation removed from both sides of a whitespace token before matching.
fn trim_token_punctuation(word: &str) -> &str {
    word.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | ',' | ':' | ';' | '{' | '}' | '[' | ']' | '(' | ')'
        )
    })
}

/// Whether the token or its punctuation-trimmed probe looks like a credential.
fn is_credential(word: &str, probe: &str) -> bool {
    (!probe.is_empty() && memory_guard::credential_like(probe))
        || memory_guard::credential_like(word)
}

/// Whether a credential token ends at its `:`/`=` separator so its value is
/// the next whitespace token.
fn ends_with_assignment_separator(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', ',', ';', '}', ']', ')']);
    trimmed.ends_with(':') || trimmed.ends_with('=')
}

/// Matches `name` at the end of `text` only on a non-alphanumeric boundary.
fn ends_with_key_name(text: &str, name: &str) -> bool {
    let Some(start) = text.len().checked_sub(name.len()) else {
        return false;
    };
    if !text.is_char_boundary(start)
        || !text
            .get(start..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(name))
    {
        return false;
    }
    text.get(..start).is_none_or(|prefix| {
        prefix
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric())
    })
}

/// Parses `key:` / `key=` (with optional quotes) after an `api` token, returning
/// whether the separator had no inline value so the rest of the text masks.
fn api_key_continuation(word: &str) -> Option<bool> {
    let trimmed = word.trim_start_matches(['"', '\'', '{', '[', '(']);
    let after_key = strip_prefix_ignore_ascii_case(trimmed, "key")?;
    let after_quotes = after_key.trim_start_matches(['"', '\'']);
    let after_separator = after_quotes
        .strip_prefix(':')
        .or_else(|| after_quotes.strip_prefix('='))?;
    Some(trim_token_punctuation(after_separator).is_empty())
}

/// Case-insensitive ASCII prefix stripping.
fn strip_prefix_ignore_ascii_case<'text>(text: &'text str, prefix: &str) -> Option<&'text str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| text.get(prefix.len()..))
        .flatten()
}

/// Masks sensitive object fields and credential-like values inside JSON tool
/// arguments without collapsing the whole object into one `***` blob.
pub(crate) fn sanitize_json(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(sanitize_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(sanitize_json).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, entry_value)| {
                    let field = if sensitive_key(key) {
                        Value::String(
                            entry_value
                                .as_str()
                                .map_or_else(|| mask_secret(&entry_value.to_string()), mask_secret),
                        )
                    } else {
                        sanitize_json(entry_value)
                    };
                    (key.clone(), field)
                })
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

/// Serializes sanitized JSON tool data and caps it to one log field.
pub(crate) fn sanitize_json_text(value: &Value) -> String {
    cap(&sanitize_json(value).to_string(), MAX_JSON_CHARS)
}

/// Whether `key` names a field whose value must be masked wholesale.
fn sensitive_key(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    matches!(
        lowered.as_str(),
        "api_key" | "apikey" | "authorization" | "cookie" | "password" | "secret" | "token"
    ) || lowered.ends_with("_key")
        || lowered.ends_with("_token")
        || lowered.ends_with("_secret")
}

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

/// Logs why a media candidate was not selected, with sanitized detail.
pub(crate) fn media_not_selected(stage: &str, detail: &str) {
    tracing::warn!(stage, detail, "media not selected");
}

/// Logs a failed download stage with sanitized detail and elapsed time.
pub(crate) fn download_failed(stage: &str, detail: &str, started: time::Instant) {
    tracing::warn!(
        stage,
        detail,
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
pub(crate) fn chat_context(history: usize, has_summary: bool, prompt: &str) {
    tracing::debug!(
        history,
        has_summary,
        prompt_chars = prompt.chars().count(),
        "chat context loaded"
    );
}

/// Logs one LLM round's token cap and feature state.
pub(crate) fn llm_round(round: usize, max_tokens: u32, reasoning: bool, research: bool) {
    tracing::debug!(round, max_tokens, reasoning, research, "llm round");
}

/// Logs what a delivered chat reply carried.
pub(crate) fn chat_reply_delivered(reply: &ChatReply, delivered: bool, text: bool) {
    tracing::info!(
        delivered,
        text,
        sticker = reply.sticker.is_some(),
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

/// Truncates `text` to `max` characters, marking a cut with an ellipsis.
fn cap(text: &str, max: usize) -> String {
    let mut short: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        short.push('…');
    }
    short
}
