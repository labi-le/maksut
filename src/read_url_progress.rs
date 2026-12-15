//! Progress timing and phase texts shared by `read_url` and its attachments.

use crate::chat_stub::TurnProgress;
use crate::prelude::{Duration, Url, time};
use crate::tool_progress;
use core::sync::atomic::{AtomicU64, Ordering};

/// Time spent on best-effort progress edits, excluded from the read deadline.
#[derive(Default)]
pub(crate) struct ProgressDelay {
    /// Accumulated progress time in nanoseconds.
    nanos: AtomicU64,
}

impl ProgressDelay {
    /// Adds one progress edit's elapsed time.
    pub(crate) fn add(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let _: u64 = self.nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    /// Total progress time to re-add to the configured network deadline.
    pub(crate) fn spent(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::Relaxed))
    }

    /// Extends `base` by recorded progress time.
    pub(crate) fn extend(&self, base: time::Instant) -> time::Instant {
        base.checked_add(self.spent()).unwrap_or(base)
    }
}

/// Runs one progress phase and returns how long it took.
pub(crate) async fn timed_progress(
    progress: Option<&TurnProgress>,
    phase: &str,
    begin: bool,
) -> Duration {
    let Some(writer) = progress else {
        return Duration::ZERO;
    };
    let started = time::Instant::now();
    if begin {
        writer.begin(phase).await;
    } else {
        writer.show(phase).await;
    }
    started.elapsed()
}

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
