use crate::chat_text::is_bidi_or_control;
use crate::memory_credential;

use super::{MAX_TEXT_CHARS, TextMask, cap_chars, sensitive_key};

/// A matched sensitive-key assignment inside free text.
struct Assignment<'text> {
    /// End of the untouched key/quote/separator prefix.
    prefix_end: usize,
    /// Value to replace with a mask, when the value is bounded.
    value: Option<&'text str>,
    /// Closing quote to keep after a masked quoted value.
    closing: Option<char>,
    /// Index after the consumed value or separator.
    end: usize,
    /// Mask every following whitespace-separated token.
    mask_rest: bool,
}

/// Masks credential-like tokens and assignment values inside free text and
/// caps the result.
///
/// Ordinary words and identifiers survive, so a trace line stays readable,
/// while credential tokens and values after `key:`/`key=` assignments (with
/// optional whitespace around the key and separator) are masked. This is the
/// `trace` backstop: raw user messages, prompts and model replies must not be
/// logged at `info` or `debug` in the first place.
pub(crate) fn sanitize_text(text: &str) -> String {
    sanitize_text_with_limit(text, MAX_TEXT_CHARS)
}

/// Masks credential-like tokens and assignment values inside free text and
/// caps the result at `max` characters.
///
/// The chat audit needs its own field and artifact limits, which are larger
/// than a log line. An unquoted assignment value separated by whitespace masks
/// the rest of that field rather than guessing where a space-containing secret
/// ends; a quoted value masks through its closing quote.
pub(crate) fn sanitize_text_with_limit(text: &str, max: usize) -> String {
    sanitize_text_with_mode(text, max, TextMask::Partial)
}

/// Masks every credential or assignment value with a whole `[redacted]` token.
///
/// Used for log lines served by `read_logs`: a returned line must not expose a
/// fragment of a secret, including the leading/trailing characters kept by the
/// partial mask for ordinary log fields.
pub(crate) fn sanitize_text_redacted(text: &str, max: usize) -> String {
    sanitize_text_with_mode(text, max, TextMask::Full)
}

/// Masks credentials and assignments in free text with the selected mask
/// style and caps the result at `max`.
pub(super) fn sanitize_text_with_mode(text: &str, max: usize, mode: TextMask) -> String {
    let mut out = String::new();
    let mut mask_rest = false;
    let mut offset = 0_usize;
    while let Some(rest) = text.get(offset..) {
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            let skip = rest
                .find(|candidate: char| !candidate.is_whitespace())
                .unwrap_or(rest.len());
            if !out.is_empty() {
                out.push(' ');
            }
            offset = offset.saturating_add(skip);
            continue;
        }
        let token_end = rest
            .find(char::is_whitespace)
            .map_or(text.len(), |skip| offset.saturating_add(skip));
        let Some(token) = text.get(offset..token_end) else {
            break;
        };
        let probe = trim_token_punctuation(token);
        let masked = if probe.is_empty() { token } else { probe };
        if mask_rest {
            out.push_str(&mode.apply(masked));
            offset = token_end;
        } else if let Some((pos, assignment)) = find_assignment(text, offset, token_end) {
            let Some(before) = text.get(offset..pos) else {
                break;
            };
            push_checked_fragment(&mut out, before, mode, max);
            let Some(prefix) = text.get(pos..assignment.prefix_end) else {
                break;
            };
            push_assignment_prefix(&mut out, prefix, mode, max);
            if let Some(value) = assignment.value {
                out.push_str(&mask_value(value, mode));
                if let Some(quote) = assignment.closing {
                    out.push(quote);
                }
            }
            mask_rest = assignment.mask_rest;
            offset = assignment.end;
        } else if credential_token(token, probe) {
            out.push_str(&mode.apply(masked));
            offset = token_end;
        } else {
            push_fragment(&mut out, token, max);
            offset = token_end;
        }
        if out.chars().count() >= max {
            break;
        }
    }
    if out.ends_with(' ') {
        let _: Option<char> = out.pop();
    }
    cap_chars(&out, max)
}

/// Whether `text` is credential-like after ignoring bidi/control characters.
///
/// A format character inside a credential marker must not split the marker
/// into ordinary tokens before `credential_like` inspects it.
fn credential_like_ignoring_controls(text: &str) -> bool {
    if text.chars().any(is_bidi_or_control) {
        let cleaned: String = text.chars().filter(|ch| !is_bidi_or_control(*ch)).collect();
        memory_credential::credential_like(&cleaned)
    } else {
        memory_credential::credential_like(text)
    }
}

/// Whether a whitespace token or its punctuation-trimmed probe is a credential.
fn credential_token(token: &str, probe: &str) -> bool {
    (!probe.is_empty() && credential_like_ignoring_controls(probe))
        || credential_like_ignoring_controls(token)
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

/// Appends free-text fragments with whitespace, bidi, and control characters
/// collapsed to one space, capped at one character past `max`.
///
/// That extra character lets `cap_chars` mark truncation without copying a
/// huge token into `out`.
fn push_fragment(out: &mut String, fragment: &str, max: usize) {
    let limit = max.saturating_add(1);
    let mut count = out.chars().count();
    for ch in fragment.chars() {
        if count >= limit {
            break;
        }
        if ch.is_whitespace() || is_bidi_or_control(ch) {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
                count = count.saturating_add(1);
            }
        } else {
            out.push(ch);
            count = count.saturating_add(1);
        }
    }
}

/// Appends a fragment before an assignment, masking it when it carries a
/// credential-like token.
fn push_checked_fragment(out: &mut String, fragment: &str, mode: TextMask, max: usize) {
    let probe = trim_token_punctuation(fragment);
    let checked = if probe.is_empty() { fragment } else { probe };
    if credential_token(fragment, probe) {
        out.push_str(&mode.apply(checked));
    } else {
        push_fragment(out, fragment, max);
    }
}

/// Appends an assignment key/separator prefix, masking a credential-like key
/// name while preserving the separator tail.
fn push_assignment_prefix(out: &mut String, prefix: &str, mode: TextMask, max: usize) {
    if let Some(sep) = prefix.find([':', '=']) {
        let key = prefix
            .get(..sep)
            .map_or("", |head| head.trim().trim_matches(['"', '\'']));
        if !key.is_empty() && credential_like_ignoring_controls(key) {
            out.push_str(&mode.apply(key));
            if let Some(tail) = prefix.get(sep..) {
                push_fragment(out, tail, max);
            }
            return;
        }
    }
    push_fragment(out, prefix, max);
}

/// Masks a bounded assignment value; values carrying whitespace or
/// bidi/control characters collapse to the shortest mask so no layout
/// character escapes.
fn mask_value(value: &str, mode: TextMask) -> String {
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || is_bidi_or_control(ch))
    {
        mode.apply("")
    } else {
        mode.apply(value)
    }
}

/// Finds the first sensitive-key assignment starting within one whitespace
/// token; a quoted value may still extend past `token_end`.
fn find_assignment(text: &str, start: usize, token_end: usize) -> Option<(usize, Assignment<'_>)> {
    let segment = text.get(start..token_end)?;
    let mut prev = text.get(..start)?.chars().next_back();
    for (skip, ch) in segment.char_indices() {
        let pos = start.checked_add(skip)?;
        if !prev.is_some_and(is_key_char)
            && let Some(assignment) = match_assignment(text, pos)
        {
            return Some((pos, assignment));
        }
        prev = Some(ch);
    }
    None
}

/// Matches `key`, optional quotes, `:`/`=`, and a value starting at `pos`.
fn match_assignment(text: &str, pos: usize) -> Option<Assignment<'_>> {
    let rest = text.get(pos..)?;
    let first = rest.chars().next()?;
    let (open, mut cursor) = if matches!(first, '"' | '\'') {
        (Some(first), pos.checked_add(first.len_utf8())?)
    } else {
        (None, pos)
    };
    let prev = text.get(..pos)?.chars().next_back();
    let key_len = assignment_key_length(text.get(cursor..)?, prev)?;
    cursor = cursor.checked_add(key_len)?;
    if let Some(quote) = open {
        let trimmed = text.get(cursor..)?.trim_start();
        let after_quote = trimmed.strip_prefix(quote)?;
        cursor = text.len().checked_sub(after_quote.len())?;
    }
    let after_key = text.get(cursor..)?;
    let trimmed = after_key.trim_start();
    let separator = trimmed.chars().next()?;
    if !matches!(separator, ':' | '=') {
        return None;
    }
    let key_whitespace = after_key.len().checked_sub(trimmed.len())?;
    cursor = cursor
        .checked_add(key_whitespace)?
        .checked_add(separator.len_utf8())?;
    let after_sep = text.get(cursor..)?;
    let trimmed_value = after_sep.trim_start();
    let sep_whitespace = after_sep.len().checked_sub(trimmed_value.len())?;
    let value_start = cursor.checked_add(sep_whitespace)?;
    let separator_whitespace = sep_whitespace != 0;
    let value_rest = text.get(value_start..)?;
    if value_rest.is_empty() {
        return Some(Assignment {
            prefix_end: cursor,
            value: None,
            closing: None,
            end: cursor,
            mask_rest: false,
        });
    }
    if let Some(quote @ ('"' | '\'')) = value_rest.chars().next() {
        let content_start = value_start.checked_add(quote.len_utf8())?;
        let content = text.get(content_start..)?;
        let mut escaped = false;
        for (skip, ch) in content.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                let close = content_start.checked_add(skip)?;
                let end = close.checked_add(quote.len_utf8())?;
                let value = text.get(content_start..close)?;
                return Some(Assignment {
                    prefix_end: content_start,
                    value: Some(value),
                    closing: Some(quote),
                    end,
                    mask_rest: false,
                });
            }
        }
        return Some(Assignment {
            prefix_end: content_start,
            value: None,
            closing: None,
            end: content_start,
            mask_rest: true,
        });
    }
    if separator_whitespace {
        return Some(Assignment {
            prefix_end: value_start,
            value: None,
            closing: None,
            end: value_start,
            mask_rest: true,
        });
    }
    let end = value_rest
        .find(char::is_whitespace)
        .map_or(text.len(), |skip| value_start.saturating_add(skip));
    let value = text.get(value_start..end)?;
    Some(Assignment {
        prefix_end: value_start,
        value: Some(value),
        closing: None,
        end,
        mask_rest: false,
    })
}

/// Length of a sensitive key at the start of `rest`; keys cannot start inside
/// another identifier.
fn assignment_key_length(rest: &str, prev: Option<char>) -> Option<usize> {
    if prev.is_some_and(is_key_char) {
        return None;
    }
    let mut key_end = 0;
    for (index, ch) in rest.char_indices().take(MAX_KEY_CHARS) {
        if !is_key_continuation(ch) {
            break;
        }
        key_end = index.checked_add(ch.len_utf8())?;
    }
    if key_end > 0 && sensitive_key(rest.get(..key_end)?) {
        return Some(key_end);
    }
    None
}

/// Maximum characters scanned for a free-text assignment key.
const MAX_KEY_CHARS: usize = 128;

/// Whether `ch` continues an unquoted identifier.
const fn is_key_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

/// Whether `ch` can belong to a key that `sensitive_key` normalizes.
fn is_key_continuation(ch: char) -> bool {
    is_key_char(ch) || matches!(ch, '.') || ch.is_whitespace() || is_bidi_or_control(ch)
}
