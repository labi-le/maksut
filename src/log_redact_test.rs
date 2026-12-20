use crate::log_redact::{LINE_MAX_CHARS, sanitize_line};

fn sanitize(line: &str) -> String {
    sanitize_line(line, &[])
}

/// Masks query strings in every URL on a log line.
///
/// # Panics
///
/// Panics when the sanitized line differs from the expected mask.
#[test]
fn url_query_strings_become_a_mask() {
    assert_eq!(
        sanitize("read_url GET https://example.com/page?token=abc&x=1 done"),
        "read_url GET https://example.com/page?[redacted] done",
    );
}

/// Masks the query of every URL on a line with several URLs.
///
/// # Panics
///
/// Panics when the sanitized line differs from the expected masks.
#[test]
fn every_url_in_a_line_loses_its_query() {
    assert_eq!(
        sanitize("a https://one.example/x?q=1 b http://two.example/y?z=2"),
        "a https://one.example/x?[redacted] b http://two.example/y?[redacted]",
    );
}

/// Leaves URLs without a query string untouched.
///
/// # Panics
///
/// Panics when the line is altered.
#[test]
fn urls_without_query_stay_intact() {
    assert_eq!(
        sanitize("GET https://example.com/path ok"),
        "GET https://example.com/path ok",
    );
}

/// Masks the configured secret values wherever they appear.
///
/// # Panics
///
/// Panics when the secret survives or the line differs from the expected mask.
#[test]
fn configured_secret_values_are_masked() {
    let secrets = vec!["s3cr3t-token-value".to_owned()];
    assert_eq!(
        sanitize_line("auth s3cr3t-token-value used", &secrets),
        "auth [redacted] used",
    );
}

/// Masks credential-like tokens and assignment values even without
/// configuration.
///
/// # Panics
///
/// Panics when a token survives or the line differs from the expected mask.
#[test]
fn credential_like_tokens_are_masked() {
    assert_eq!(sanitize("db token=abc123 done"), "db [redacted] done");
    let masked = sanitize("llm error sk-live-1234567890abcdef body");
    assert_eq!(masked, "llm error [redacted] body");
    assert_eq!(
        sanitize("GET https://api.example.com/0123456789abcdef0123456789abcdef ok"),
        "GET [redacted] ok",
        "strict log redaction still masks a long lowercase token in a URL path"
    );
}

/// Replaces free-text assignment tokens and values with `[redacted]`.
///
/// # Panics
///
/// Panics when a secret survives, the redaction marker is missing, or a
/// bidi/control character remains.
#[test]
fn free_text_assignments_and_key_variants_are_masked() {
    for (line, secret) in [
        ("password: hunter2 done", "hunter2"),
        ("password = hunter2 done", "hunter2"),
        ("api-key: shortsecret done", "shortsecret"),
        ("API Key: shortsecret done", "shortsecret"),
        ("pass\u{200b}word: hunter2 done", "hunter2"),
        ("api.key: shortsecret done", "shortsecret"),
    ] {
        let out = sanitize(line);
        assert!(!out.contains(secret), "{line} -> {out}");
        assert!(out.contains("[redacted]"), "{line} -> {out}");
        assert!(!out.contains('\u{200b}'), "{line} -> {out}");
    }
    let json = sanitize("{\"error\":{\"message\":\"left\u{202e}right\",\"password\":\"hunter2\"}}");
    assert!(!json.contains("hunter2"), "{json}");
    assert!(!json.contains('\u{202e}'), "{json}");
    assert!(json.contains("\"password\":\"[redacted]\""), "{json}");
    let bidi_token = sanitize("ghp_\u{202e}ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    assert_eq!(bidi_token, "[redacted]");
    let split_marker = sanitize("g\u{200b}hp_ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    assert_eq!(split_marker, "[redacted]");
    for line in ["password=abc\u{202e}def done", "token=abc\u{202e}def done"] {
        let out = sanitize(line);
        assert!(!out.contains("abc"), "{line} -> {out}");
        assert!(!out.contains("def"), "{line} -> {out}");
        assert!(out.contains("[redacted]"), "{line} -> {out}");
    }
}

/// Truncates an over-long line to the line cap plus the ellipsis.
///
/// # Panics
///
/// Panics when the output outgrows the cap or loses its ellipsis.
#[test]
fn long_lines_are_truncated_to_the_line_cap() {
    let out = sanitize(&"x".repeat(1000));
    assert_eq!(out.chars().count(), LINE_MAX_CHARS + 1);
    assert!(out.ends_with('…'), "{out}");
}

/// Long credentials and assignments never expose leading/trailing fragments.
///
/// # Panics
///
/// Panics when a secret fragment survives or the marker is missing.
#[test]
fn long_credentials_and_assignments_keep_whole_redaction() {
    assert_eq!(sanitize("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ"), "[redacted]");
    assert_eq!(sanitize("sk-live-1234567890abcdef body"), "[redacted] body");
    for (line, secret) in [
        ("password: superlongsecretvalue", "superlong"),
        ("password=superlongsecretvalue", "superlong"),
        ("token=abcdef1234567890 rest", "abcdef1234567890"),
        ("api_key=abcdef1234567890 rest", "abcdef1234567890"),
    ] {
        let out = sanitize(line);
        assert!(!out.contains(secret), "{line} -> {out}");
        assert!(out.contains("[redacted]"), "{line} -> {out}");
    }
}

/// Bounds the prefix before the credential matcher runs.
///
/// # Panics
///
/// Panics when the masked prefix still carries the token or outgrows the cap.
#[test]
fn the_sanitized_prefix_is_bounded_before_matching() {
    let line = format!("{} token=abc123", "x".repeat(5000));
    let out = sanitize(&line);
    assert!(!out.contains("token"), "{out}");
    assert!(out.chars().count() <= LINE_MAX_CHARS + 1);
}

/// Keeps a plain line while dropping its trailing newline.
///
/// # Panics
///
/// Panics when the line is altered beyond the newline.
#[test]
fn plain_lines_survive_unchanged_without_the_trailing_newline() {
    assert_eq!(sanitize("chat reply failed\n"), "chat reply failed");
}
