//! Progress phase texts for the URL reader.

use crate::prelude::Url;
use crate::tool_progress;

/// First phase shown before opening the sanitized target host.
pub(crate) fn open_phase(url: &Url) -> String {
    format!("🌐 Открываю {}", tool_progress::host_label(url))
}

/// Phase shown after each accepted redirect hop.
pub(crate) fn redirect_phase(redirects: usize, max: usize, url: &Url) -> String {
    format!(
        "🔁 Перенаправление {redirects}/{max} на {}",
        tool_progress::host_label(url)
    )
}

/// Sanitized base content type shown while the response body downloads.
pub(crate) fn content_type_label(content_type: &str) -> String {
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let sanitized = tool_progress::phase_text(&kind);
    if sanitized.is_empty() {
        "ответ".to_owned()
    } else {
        sanitized
    }
}

/// Renderer kind named before parsing the downloaded body.
pub(crate) fn parse_label(content_type: &str, body: &[u8]) -> &'static str {
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if kind.contains("html") || (kind.is_empty() && body.starts_with(b"<")) {
        "HTML"
    } else if kind == "application/json" || kind.ends_with("+json") {
        "JSON"
    } else {
        "текст"
    }
}
