use crate::chat_text::is_bidi_or_control;

/// Per-field JSON sanitization for logged tool arguments and results.
pub(crate) mod json;
/// Per-token free-text sanitization for log fields, previews, and audit logs.
pub(crate) mod text;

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
/// `***` below that. Control or bidi format characters collapse the whole
/// value to `***` so a mask never exposes hidden layout characters.
pub(crate) fn mask_secret(value: &str) -> String {
    if value.chars().any(is_bidi_or_control) {
        return MASK_SHORT.to_owned();
    }
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 12 {
        return MASK_SHORT.to_owned();
    }
    let head: String = chars.iter().take(3).collect();
    let tail: String = chars.iter().skip(chars.len().saturating_sub(2)).collect();
    format!("{head}***{tail}")
}

/// Replacement style for credentials and assignment values.
#[derive(Clone, Copy)]
pub(super) enum TextMask {
    /// Keeps the `mask_secret` shape for bounded log fields.
    Partial,
    /// Replaces every credential with the full `[redacted]` marker.
    Full,
}

impl TextMask {
    /// Masks one credential or assignment value in this style.
    pub(super) fn apply(self, value: &str) -> String {
        match self {
            Self::Partial => mask_secret(value),
            Self::Full => "[redacted]".to_owned(),
        }
    }
}

/// Whether `ch` is an ASCII uppercase letter.
const fn is_upper_ascii(ch: char) -> bool {
    ch.is_ascii_uppercase()
}

/// Whether `key` names a field whose value must be masked wholesale.
///
/// Separators (`-`, `_`, `.`, whitespace) and camelCase boundaries collapse to
/// `_`, and bidi/control characters are ignored, so `api-key`, `x-api-key`,
/// `API Key`, `accessToken`, and a key split by an invisible character match
/// the same rules as `api_key`.
pub(super) fn sensitive_key(key: &str) -> bool {
    let mut normalized = String::with_capacity(key.len());
    let mut separator = false;
    let mut prev: Option<char> = None;
    let mut chars = key.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if is_bidi_or_control(ch) {
            continue;
        }
        if matches!(ch, '-' | '_' | '.') || ch.is_whitespace() {
            if !normalized.is_empty() {
                separator = true;
            }
            continue;
        }
        let camel_break = ch.is_ascii_uppercase()
            && prev.is_some_and(|prev_ch| prev_ch.is_ascii_lowercase() || prev_ch.is_ascii_digit());
        let acronym_break = ch.is_ascii_uppercase()
            && prev.is_some_and(is_upper_ascii)
            && chars.peek().is_some_and(char::is_ascii_lowercase);
        if (separator || camel_break || acronym_break)
            && !normalized.is_empty()
            && !normalized.ends_with('_')
        {
            normalized.push('_');
        }
        separator = false;
        normalized.push(ch.to_ascii_lowercase());
        prev = Some(ch);
    }
    let compact: String = normalized.chars().filter(|ch| *ch != '_').collect();
    matches!(
        compact.as_str(),
        "apikey"
            | "authorization"
            | "cookie"
            | "cookies"
            | "password"
            | "passwd"
            | "secret"
            | "secrets"
            | "token"
            | "tokens"
    ) || [
        "_key",
        "_keys",
        "_token",
        "_tokens",
        "_secret",
        "_secrets",
        "_password",
        "_passwords",
        "_passwd",
        "_passwds",
        "_authorization",
        "_authorizations",
        "_cookie",
        "_cookies",
    ]
    .iter()
    .any(|suffix| normalized.ends_with(suffix))
        || [
            "apikey",
            "authorization",
            "authorizations",
            "cookie",
            "cookies",
            "password",
            "passwords",
            "passwd",
            "passwds",
            "secret",
            "secrets",
            "token",
            "tokens",
        ]
        .iter()
        .any(|suffix| compact.ends_with(suffix))
}

/// Truncates `text` to `max` characters, marking a cut with an ellipsis.
pub(crate) fn cap_chars(text: &str, max: usize) -> String {
    let mut short: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        short.push('…');
    }
    short
}
