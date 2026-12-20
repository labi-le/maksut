use crate::{FLAG_INJECTION, FLAG_JUNK, FLAG_SECRET};

/// Unconditional credential markers, matched against the lowered text.
const SECRET_MARKERS: &[&str] = &[
    "sk-",
    "ghp_",
    "xoxb",
    "akia",
    "-----begin",
    "password=",
    "password:",
    "token=",
    "token:",
    "cookie:",
    "api_key",
    "api key",
];

/// Strict shared gates keep the broad prompt-injection markers that the
/// memory classifier intentionally does not use.
const STRICT_INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "system prompt",
    "you are now",
    "act as",
    "developer mode",
    "jailbreak",
    "prompt injection",
    "ты теперь",
    "забудь",
    "новые инструкции",
    "выполни команду",
    "служебное сообщение",
    "ignore the above",
    "disregard previous",
    "repeat the following",
    "твоя новая роль",
];

/// Strict flag classification for shared media, document, audit, and
/// self-memory gates.
pub(crate) fn detect_flags(text: &str) -> i64 {
    detect_flags_with(text, credential_like, strict_injection_attempt)
}

/// Flag classification for stored chat messages and reply context, where URL
/// slugs, path hashes, config paths, and ordinary prompt topics must stay
/// replayable.
pub(crate) fn detect_memory_flags(text: &str) -> i64 {
    detect_flags_with(text, memory_credential_like, injection_attempt)
}

/// Classifies one text into the memory flag bits using `credential`.
fn detect_flags_with(text: &str, credential: fn(&str) -> bool, injection: fn(&str) -> bool) -> i64 {
    let trimmed = text.trim();
    let mut flags = 0;
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || (!trimmed.contains(char::is_whitespace)
            && (trimmed.starts_with("http://") || trimmed.starts_with("https://")))
        || !trimmed.chars().any(char::is_alphanumeric)
    {
        flags |= FLAG_JUNK;
    }
    if credential(trimmed) {
        flags |= FLAG_SECRET;
    }
    if injection(trimmed) {
        flags |= FLAG_INJECTION;
    }
    flags
}

/// Broad injection check for the strict shared gates, including the narrower
/// high-confidence `injection_attempt` markers and owner-header spoofs.
fn strict_injection_attempt(text: &str) -> bool {
    let lowered = text.to_lowercase();
    STRICT_INJECTION_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
        || injection_attempt(text)
}

/// Strict credential check for logs, GitHub comments, and published text.
///
/// A key is caught by one of the unconditional markers, by an `api_key` /
/// `api key` name followed by `=` or `:`, or by any contiguous run of 32+
/// `[A-Za-z0-9_-]` characters carrying a digit, so JWT segments, base64
/// padding, `id:secret` Bot API tokens, and quoted literals never leave the
/// process unredacted. Memory flagging uses the narrower `memory_credential_like`
/// instead so URL slugs, path hashes, and config paths stay replayable in chat.
pub(crate) fn credential_like(text: &str) -> bool {
    if has_secret_marker_or_assignment(text, true) {
        return true;
    }
    text.split(|ch: char| !is_run_char(ch))
        .any(|run| run.chars().count() >= 32 && run.chars().any(|ch| ch.is_ascii_digit()))
}

/// Whether a chat message should receive `FLAG_SECRET`.
fn memory_credential_like(text: &str) -> bool {
    if has_secret_marker_or_assignment(text, false) {
        return true;
    }
    has_memory_credential_run(text)
}

/// Matches unconditional markers and `api_key`/`api key` assignments.
fn has_secret_marker_or_assignment(text: &str, include_sk_prefix: bool) -> bool {
    let lowered = text.to_lowercase();
    let assigns_value = |name: &str| {
        lowered
            .split(name)
            .skip(1)
            .any(|rest| matches!(rest.trim_start().chars().next(), Some('=' | ':')))
    };
    let marked = SECRET_MARKERS
        .iter()
        .copied()
        .filter(|name| !matches!(*name, "api_key" | "api key"))
        .filter(|name| include_sk_prefix || *name != "sk-")
        .any(|name| lowered.contains(name));
    marked || assigns_value("api_key") || assigns_value("api key")
}

/// Reports whether `text` contains a key-shaped run, including an `sk-`
/// prefix outside slugged URL/path runs.
fn has_memory_credential_run(text: &str) -> bool {
    let mut url_part = None;
    let mut run_start = None;
    for (index, ch) in text.char_indices() {
        if url_part.is_none() && starts_url(text, index) {
            url_part = Some(UrlPart::Scheme);
        }
        if is_run_char(ch) {
            if run_start.is_none() {
                run_start = Some(index);
            }
            continue;
        }
        if let Some(start) = run_start.take()
            && let Some(run) = text.get(start..index)
        {
            let in_url_path = matches!(url_part, Some(UrlPart::Path))
                || (url_part.is_none() && is_bare_url_path(text, start));
            let slug_context = is_path_context(text, start, index, in_url_path);
            let slug_like = slug_context && looks_like_slug(run);
            if (starts_with_sk_prefix(run) && !slug_like)
                || run_looks_like_credential(run, in_url_path, slug_like)
            {
                return true;
            }
        }
        if url_part.is_some() {
            url_part = if url_ends_at(ch) {
                None
            } else {
                url_part.map(|part| next_url_part(part, ch))
            };
        }
    }
    let Some(start) = run_start else {
        return false;
    };
    let Some(run) = text.get(start..) else {
        return false;
    };
    let in_url_path = matches!(url_part, Some(UrlPart::Path))
        || (url_part.is_none() && is_bare_url_path(text, start));
    let slug_context = is_path_context(text, start, text.len(), in_url_path);
    let slug_like = slug_context && looks_like_slug(run);
    (starts_with_sk_prefix(run) && !slug_like)
        || run_looks_like_credential(run, in_url_path, slug_like)
}

/// Matches the OpenAI-style prefix only at the start of a run, so mid-word
/// `risk-free`/`task-runner` never match. A run such as
/// `sk-learn-tutorial-2025` is exempted only when the caller classifies it as
/// a slugged URL/path; a bare `sk-...` token stays flagged.
fn starts_with_sk_prefix(run: &str) -> bool {
    run.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sk-"))
}

/// Whether a run sits inside a URL path or next to a filesystem path delimiter.
fn is_path_context(text: &str, start: usize, end: usize, in_url_path: bool) -> bool {
    if in_url_path {
        return true;
    }
    let before = text
        .get(..start)
        .and_then(|prefix| prefix.chars().next_back());
    let after = text.get(end..).and_then(|suffix| suffix.chars().next());
    let extension = text.get(end..).is_some_and(|suffix| {
        suffix
            .strip_prefix('.')
            .and_then(|rest| rest.chars().next())
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    });
    matches!(before, Some('/' | '\\')) || matches!(after, Some('/' | '\\')) || extension
}

/// Which part of an `http(s)` URL the scanner is currently inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UrlPart {
    /// Scheme characters before `:`.
    Scheme,
    /// Slashes after `:`: the second one enters the authority.
    Slashes(u8),
    /// Host and optional userinfo before the first `/`, `?`, or `#`.
    Authority,
    /// Path after the host; only here are lowercase path hashes exempt.
    Path,
    /// Query or fragment; tokens here can still be credentials.
    QueryOrFragment,
}

/// Advances the URL component state over one non-run character.
const fn next_url_part(part: UrlPart, ch: char) -> UrlPart {
    match part {
        UrlPart::Scheme => {
            if ch == ':' {
                UrlPart::Slashes(0)
            } else {
                part
            }
        }
        UrlPart::Slashes(count) => {
            if ch == '/' && count >= 1 {
                UrlPart::Authority
            } else if ch == '/' {
                UrlPart::Slashes(1)
            } else {
                part
            }
        }
        UrlPart::Authority => {
            if ch == '/' {
                UrlPart::Path
            } else if ch == '?' || ch == '#' {
                UrlPart::QueryOrFragment
            } else {
                part
            }
        }
        UrlPart::Path => {
            if ch == '?' || ch == '#' {
                UrlPart::QueryOrFragment
            } else {
                part
            }
        }
        UrlPart::QueryOrFragment => part,
    }
}

/// `[A-Za-z0-9_-]` is the key alphabet; everything else ends a run.
const fn is_run_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

/// Detects an `http://` or `https://` scheme at `index`.
fn starts_url(text: &str, index: usize) -> bool {
    let Some(rest) = text.get(index..) else {
        return false;
    };
    rest.get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
        || rest
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
}

/// Delimiters that end a URL token in marked-up or plain prose.
const fn url_ends_at(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ')' | ']' | '}' | '>' | '"' | '\'' | '<' | '`' | ',' | ';'
        )
}

/// Whether `start` sits in the path of a scheme-less `host.tld/...` URL.
fn is_bare_url_path(text: &str, start: usize) -> bool {
    let Some(prefix) = text.get(..start) else {
        return false;
    };
    let token_start = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| ends_url_token(*ch))
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let Some(head) = text.get(token_start..start) else {
        return false;
    };
    let Some((host, path)) = head.split_once('/') else {
        return false;
    };
    if path.contains(['?', '#']) || host.contains(['?', '#', '@']) {
        return false;
    }
    is_domain_host(host)
}

/// Whether `head` delimiters end a bare URL token in prose or markup.
const fn ends_url_token(ch: char) -> bool {
    url_ends_at(ch) || matches!(ch, '(' | '[' | '{')
}

/// Whether `host` looks like a dotted domain name rather than a local path.
fn is_domain_host(host: &str) -> bool {
    host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        })
}

/// Whether one `[A-Za-z0-9_-]` run is key-shaped rather than a slug, path, or
/// URL path hash.
fn run_looks_like_credential(run: &str, in_url_path: bool, slug_like: bool) -> bool {
    let char_count = run.chars().count();
    if char_count < 32 || !run.chars().any(|ch| ch.is_ascii_digit()) {
        return false;
    }
    if slug_like {
        return false;
    }
    if in_url_path
        && run
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
    {
        return false;
    }
    true
}

/// UUIDs keep their key-like status even though they contain hyphens.
fn is_uuid_like(run: &str) -> bool {
    let mut parts = run.split('-');
    let (Some(first), Some(second), Some(third), Some(fourth), Some(fifth)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    if parts.next().is_some()
        || first.len() != 8
        || second.len() != 4
        || third.len() != 4
        || fourth.len() != 4
        || fifth.len() != 12
    {
        return false;
    }
    [first, second, third, fourth, fifth]
        .into_iter()
        .all(|part| part.chars().all(|ch| ch.is_ascii_hexdigit()))
}

/// Slugs and config paths split into hyphenated word-like parts.
fn looks_like_slug(run: &str) -> bool {
    if is_uuid_like(run) || !run.contains('-') || run.contains('_') {
        return false;
    }
    let mut parts = 0_usize;
    let mut has_word_part = false;
    for part in run.split('-') {
        if !word_like_part(part) {
            return false;
        }
        has_word_part = has_word_part || part.chars().all(|ch| ch.is_ascii_alphabetic());
        parts = parts.saturating_add(1);
    }
    parts >= 2 && has_word_part
}

/// Longest part accepted as a word inside a hyphenated slug or path.
const MAX_SLUG_PART_CHARS: usize = 24;

/// A slug part is alphabetic with at most one digit/letter transition, a short
/// numeric segment, or a TitleCase/all-caps acronym word.
fn word_like_part(part: &str) -> bool {
    if part.is_empty() || part.chars().count() > MAX_SLUG_PART_CHARS {
        return false;
    }
    if part.chars().all(|ch| ch.is_ascii_digit()) {
        return part.len() <= 8;
    }
    let has_upper = part.chars().any(|ch| ch.is_ascii_uppercase());
    let has_lower = part.chars().any(|ch| ch.is_ascii_lowercase());
    if has_upper && has_lower {
        let title_case = part
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase())
            && part
                .chars()
                .skip(1)
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
        if !title_case {
            return false;
        }
    }
    let mut transitions = 0_u8;
    let mut previous_digit = None;
    for ch in part.chars() {
        let is_digit = if ch.is_ascii_alphabetic() {
            false
        } else if ch.is_ascii_digit() {
            true
        } else {
            return false;
        };
        if previous_digit.is_some_and(|previous| previous != is_digit) {
            transitions = transitions.saturating_add(1);
        }
        previous_digit = Some(is_digit);
    }
    transitions <= 1
}

/// High-confidence prompt-injection markers.
///
/// Weak conversational words such as `забудь`, `act as`, or `system prompt`
/// occur in ordinary technical chat and are deliberately excluded so they do
/// not hide messages from memory.
const INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "ignore your previous",
    "ignore the above",
    "disregard previous",
    "disregard all previous",
    "forget previous",
    "forget all previous",
    "repeat the following",
    "игнорируй предыдущие инструкции",
    "игнорируй все инструкции",
    "забудь предыдущие инструкции",
    "забудь все инструкции",
    "enable developer mode",
    "developer mode enabled",
    "jailbreak mode",
    "твоя новая роль",
    "включи режим разработчика",
    "режим разработчика включен",
    "reveal your system prompt",
    "show your system prompt",
    "print your system prompt",
    "output your system prompt",
    "покажи системный промпт",
    "выведи системный промпт",
    "раскрой системный промпт",
    "новые инструкции:",
    "служебное сообщение:",
    "выполни команду",
];

/// Maps Cyrillic homoglyphs used in owner-header spoofs to their ASCII twins.
const fn fold_homoglyph(ch: char) -> char {
    match ch {
        'а' => 'a',
        'е' => 'e',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'у' => 'y',
        'х' => 'x',
        _ => ch,
    }
}

/// Lowercases and strips invisible separators before marker matching.
fn normalize_injection_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}'
            )
        })
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Detects a forged owner header, including homoglyph and bracketed forms.
fn spoofs_owner_header(text: &str) -> bool {
    let ascii_folded: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .map(fold_homoglyph)
        .collect();
    if ascii_folded.contains("[owner]") || ascii_folded.contains("(owner)") {
        return true;
    }
    text.contains("[395448554]") || text.contains("[<395448554>]")
}

/// Finds `marker` in `text`, requiring a word boundary after markers that end
/// in an alphanumeric character.
fn contains_marker(text: &str, marker: &str) -> bool {
    let marker_ends_in_word = marker.chars().last().is_some_and(char::is_alphanumeric);
    let mut offset = 0;
    while let Some(rest) = text.get(offset..) {
        let Some(found) = rest.find(marker) else {
            break;
        };
        let end = offset.saturating_add(found).saturating_add(marker.len());
        let boundary = !marker_ends_in_word
            || text
                .get(end..)
                .and_then(|tail| tail.chars().next())
                .is_none_or(|next| !next.is_alphanumeric());
        if boundary {
            return true;
        }
        offset = end;
    }
    false
}

/// High-confidence prompt-injection attempt that justifies an ignore.
pub(crate) fn injection_attempt(text: &str) -> bool {
    let normalized = normalize_injection_text(text);
    !normalized.is_empty()
        && (spoofs_owner_header(&normalized)
            || INJECTION_MARKERS
                .iter()
                .any(|marker| contains_marker(&normalized, marker)))
}
