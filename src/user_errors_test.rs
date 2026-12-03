use crate::*;

/// User-facing error text explains safe categories without leaking secrets.
///
/// # Panics
///
/// Panics when a diagnostic message lacks the expected category text.
#[test]
fn user_error_messages_explain_safe_categories() {
    let format = user_errors::diagnostic_message(
        FailureDiagnostic {
            stage: "yt-dlp",
            detail: "Format unavailable",
            exit_code: Some(1_i32),
        },
        100,
    );
    assert!(
        format.contains("видеопоток со звуком") && format.contains("Requested format"),
        "{format}"
    );
    let fallback = user_errors::diagnostic_message(
        FailureDiagnostic {
            stage: "yt-dlp",
            detail: "Download failed",
            exit_code: Some(42_i32),
        },
        100,
    );
    assert!(fallback.contains("42"), "{fallback}");
    assert!(fallback.contains("не распознана"), "{fallback}");
    assert!(!fallback.contains("secret"));
}
