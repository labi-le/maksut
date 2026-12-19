use crate::Value;
use crate::chat_text::is_bidi_or_control;

use super::text::sanitize_text_with_mode;
use super::{MAX_JSON_CHARS, MAX_TEXT_CHARS, TextMask, cap_chars, sensitive_key};

/// Strips bidi and control characters before logging a JSON key.
fn scrub_key(key: &str) -> String {
    if key.chars().any(is_bidi_or_control) {
        key.chars().filter(|ch| !is_bidi_or_control(*ch)).collect()
    } else {
        key.to_owned()
    }
}

/// Strips bidi and control characters before sanitizing a JSON string value.
fn sanitize_json_string(text: &str, mode: TextMask) -> String {
    if text.chars().any(is_bidi_or_control) {
        let stripped: String = text.chars().filter(|ch| !is_bidi_or_control(*ch)).collect();
        sanitize_text_with_mode(&stripped, MAX_TEXT_CHARS, mode)
    } else {
        sanitize_text_with_mode(text, MAX_TEXT_CHARS, mode)
    }
}

/// Masks sensitive object fields and credential-like values inside JSON data.
///
/// Bidi and control characters are stripped from keys and strings before
/// matching so they cannot split a sensitive key past the mask.
pub(crate) fn sanitize_json(value: &Value) -> Value {
    sanitize_json_with_mode(value, TextMask::Partial)
}

/// Masks sensitive JSON fields and credential-like values with `[redacted]`.
///
/// Used for data that crosses a public log boundary, where no prefix or suffix
/// of a secret may survive.
pub(crate) fn sanitize_json_redacted(value: &Value) -> Value {
    sanitize_json_with_mode(value, TextMask::Full)
}

/// Recursively masks JSON data in the selected mask style.
fn sanitize_json_with_mode(value: &Value, mode: TextMask) -> Value {
    match value {
        Value::String(text) => Value::String(sanitize_json_string(text, mode)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_json_with_mode(item, mode))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, entry_value)| {
                    let cleaned_key = scrub_key(key);
                    let field = if sensitive_key(&cleaned_key) {
                        Value::String(entry_value.as_str().map_or_else(
                            || mode.apply(&entry_value.to_string()),
                            |text| mode.apply(text),
                        ))
                    } else {
                        sanitize_json_with_mode(entry_value, mode)
                    };
                    (cleaned_key, field)
                })
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

/// Serializes sanitized JSON tool data and caps it to one log field.
pub(crate) fn sanitize_json_text(value: &Value) -> String {
    cap_chars(&sanitize_json(value).to_string(), MAX_JSON_CHARS)
}
