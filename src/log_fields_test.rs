use crate::chat_text::is_bidi_or_control;
use crate::log_sanitize::json::sanitize_json;
use crate::log_sanitize::text::sanitize_text_with_limit;
use crate::log_sanitize::{MAX_JSON_CHARS, MAX_TEXT_CHARS, mask_secret};
use crate::*;
use serde_json::json;
use std::io::{Error as IoError, Result as IoResult};
use std::sync::Mutex;
use tracing::subscriber;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl<'writer> MakeWriter<'writer> for LogSink {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer {
        self.clone()
    }
}

impl Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        let Ok(mut bytes) = self.0.lock() else {
            return Err(IoError::other("log sink poisoned"));
        };
        bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}

/// # Panics
///
/// Panics when a failure log omits the URL path or reason, or leaks the query.
#[test]
fn download_failure_logs_host_path_and_reason_without_query() {
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::INFO)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _guard = subscriber::set_default(subscriber);
    let url = Url::parse(
        "https://www.tiktok.com/@user/photo/123456?is_from_webapp=1&sender_device=pc#top",
    )
    .unwrap();
    download_failed(
        "photo-page",
        "Photo metadata failed",
        &url,
        "Некорректные метаданные фото TikTok",
        time::Instant::now(),
    );
    media_not_selected("selection", "No sendable media", &url);
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    let failed = logs
        .lines()
        .find(|line| line.contains("download failed"))
        .unwrap();
    let skipped = logs
        .lines()
        .find(|line| line.contains("media not selected"))
        .unwrap();
    for line in [failed, skipped] {
        assert!(line.contains("host=\"www.tiktok.com\""), "{line}");
        assert!(line.contains("path=\"/@user/photo/123456\""), "{line}");
        assert!(
            !line.contains("is_from_webapp")
                && !line.contains("sender_device")
                && !line.contains("#top"),
            "{line}"
        );
    }
    assert!(
        failed.contains("reason=\"Некорректные метаданные фото TikTok\""),
        "{failed}"
    );
}

/// Masks every secret regardless of its length.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn mask_secret_hides_value_and_length() {
    assert_eq!(mask_secret(""), "***");
    assert_eq!(mask_secret("abc"), "***");
    assert_eq!(mask_secret("abcdefghijk"), "***");
    assert_eq!(mask_secret("abcdefghijkl"), "abc***kl");
    assert_eq!(mask_secret("abcdefghijklmnop"), "abc***op");
    assert_eq!(mask_secret("\u{202e}abcdefghijkl"), "***");
    assert_eq!(mask_secret("abcdefghijk\u{202e}"), "***");
    assert_eq!(mask_secret("abc\u{202e}defghijkl"), "***");
    assert_eq!(mask_secret("abc\ndefghijkl"), "***");
}

/// Masks tokens while leaving ordinary prose intact.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_text_masks_tokens_but_keeps_prose() {
    let secret = format!("sk-proj-{}", "1".repeat(16));
    let key = format!("ghp_{}", "a".repeat(16));
    let text = format!("ищу {secret} и {key}");
    let out = sanitize_text(&text);
    assert!(out.contains("***"), "{out}");
    assert!(out.contains("ищу"), "{out}");
    assert!(!out.contains("sk-proj"), "{out}");
    assert!(!out.contains("ghp_"), "{out}");
}

/// Masks credentials written as assignments inside free text.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_text_masks_assignment_credentials() {
    for (text, secret) in [
        ("password: hunter2", "hunter2"),
        ("db_password: hunter2", "hunter2"),
        ("old_passwd = hunter2", "hunter2"),
        ("password= hunter2", "hunter2"),
        ("password = hunter2", "hunter2"),
        ("api_key = shortsecret", "shortsecret"),
        ("password : hunter2", "hunter2"),
        ("api_key: shortsecret", "shortsecret"),
        ("API key: shortsecret", "shortsecret"),
        ("API key = shortsecret", "shortsecret"),
        ("password: \"two words\"", "two words"),
        ("password:\"two words\"", "two words"),
        ("password = \"two words\"", "two words"),
        ("API key:\"two words\"", "two words"),
        ("x-api-key = shortsecret", "shortsecret"),
        ("access_token: shortsecret", "shortsecret"),
        ("accessToken: shortsecret", "shortsecret"),
        ("clientSecret: shortsecret", "shortsecret"),
        ("xApiKey: shortsecret", "shortsecret"),
        ("APIToken: shortsecret", "shortsecret"),
        ("tokens: shortsecret", "shortsecret"),
        ("refreshTokens: shortsecret", "shortsecret"),
        ("proxy-authorization: shortsecret", "shortsecret"),
        ("set-cookie: shortsecret", "shortsecret"),
        ("dbpassword: hunter2", "hunter2"),
        ("sessiontoken: abc", "abc"),
        ("password=abc,def", "abc"),
        ("password=abc,def", "def"),
        ("token=abc;def", "abc"),
        ("token=abc;def", "def"),
        ("api.key: shortsecret", "shortsecret"),
        ("api.key = shortsecret", "shortsecret"),
        ("pass word: hunter2", "hunter2"),
        ("pass\u{200b}word: hunter2", "hunter2"),
        ("pass\u{202e}word: hunter2", "hunter2"),
        ("secret key = hunter2", "hunter2"),
    ] {
        let out = sanitize_text(text);
        assert!(!out.contains(secret), "{text} -> {out}");
        assert!(out.contains("***"), "{text} -> {out}");
    }
    for text in [
        r#"password:"two words""#,
        r#"password: "two words""#,
        r#"API key:"two words""#,
        r#"api_key = "two words""#,
    ] {
        let out = sanitize_text(text);
        assert!(!out.contains("two"), "{text} -> {out}");
        assert!(!out.contains("words"), "{text} -> {out}");
    }
    for text in [
        format!("password:\"a\u{202e}{}\"", "x".repeat(12)),
        format!("password:\"{}a\u{202e}\"", "x".repeat(12)),
        format!("password=a\u{202e}{}", "x".repeat(12)),
    ] {
        let out = sanitize_text(&text);
        assert!(!out.contains('\u{202e}'), "{text} -> {out}");
        assert!(out.contains("***"), "{text} -> {out}");
    }
}

/// Masks credential-like tokens before an assignment and credential-like key
/// names in its prefix.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_text_masks_credentials_around_assignments() {
    for (text, secret) in [
        ("ghp_AAAA,password:x", "ghp_AAAA"),
        ("sk-proj-AAAA,password:x", "sk-proj-AAAA"),
        ("ghp_AAAA_token: x", "ghp_AAAA"),
        ("sk-proj-AAAA_api_key: x", "sk-proj-AAAA"),
        (
            "g\u{200b}hp_ABCDEFGHIJKLMNOPQRSTUVWXYZ_token: x",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        ),
        (
            "sk\u{202e}-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ_api_key: x",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        ),
    ] {
        let out = sanitize_text(text);
        assert!(!out.contains(secret), "{text} -> {out}");
        assert!(out.contains("***"), "{text} -> {out}");
        assert!(out.contains(':'), "{text} -> {out}");
        assert!(!out.chars().any(is_bidi_or_control), "{text} -> {out}");
    }
}

/// Credentials split by bidi/control characters still mask the whole token.
///
/// # Panics
///
/// Panics when a secret survives, a bidi/control character remains, or the
/// mask is missing.
#[test]
fn sanitize_text_masks_credentials_split_by_bidi_controls() {
    for (text, secret) in [
        (
            "g\u{200b}hp_ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        ),
        ("sk\u{202e}-live-1234567890abcdef", "1234567890abcdef"),
        ("xoxb\u{200b}-1234567890", "1234567890"),
    ] {
        let out = sanitize_text(text);
        assert!(!out.contains(secret), "{text} -> {out}");
        assert!(!out.chars().any(is_bidi_or_control), "{text} -> {out}");
        assert!(out.contains("***"), "{text} -> {out}");
    }
}

/// Bidi and control characters do not escape from ordinary prose or prefixes.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_text_with_limit_strips_bidi_and_controls_from_prose_and_prefixes() {
    for text in [
        "hello\u{202e}world",
        "user\u{200b}name: visible",
        "json\u{202e}\"k\":\"v\"",
        "bell\u{0007}tail",
    ] {
        let out = sanitize_text_with_limit(text, 500);
        assert!(
            !out.chars().any(|ch| ch.is_control()
                || matches!(ch, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')),
            "{text} -> {out}"
        );
    }
    let out = sanitize_text_with_limit("pass\u{202e}word: hunter2", 500);
    assert!(!out.contains("hunter2"), "{out}");
    assert!(!out.contains('\u{202e}'), "{out}");
    assert!(out.contains("***"), "{out}");
}

/// Caps the length of sanitized text.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_text_caps_long_values() {
    let text = "слово ".repeat(MAX_TEXT_CHARS);
    let out = sanitize_text(&text);
    assert!(out.chars().count() <= MAX_TEXT_CHARS + 1, "{}", out.len());
}

/// Masks sensitive JSON fields and nested string values.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_json_masks_sensitive_fields_and_nested_strings() {
    let args = json!({
        "query": "обычный запрос",
        "api_key": format!("sk-proj-{}", "1".repeat(16)),
        "api-key": "shortsecret",
        "x-api-key": "shortsecret",
        "API Key": "shortsecret",
        "pass\u{200b}word": "hunter2",
        "access_token": "abcdefghijklmnopqrstuvwxyz",
        "client_secret": "shhhh",
        "accessToken": "shortsecret",
        "clientSecret": "shortsecret",
        "xApiKey": "shortsecret",
        "APIToken": "shortsecret",
        "refreshTokens": "shortsecret",
        "apiKeys": "shortsecret",
        "tokens": "shortsecret",
        "proxy-authorization": "shortsecret",
        "set-cookie": "shortsecret",
        "dbpassword": "hunter2",
        "sessiontoken": "shortsecret",
        "db_password": "hunter2",
        "old_passwd": "hunter3",
        "options": {"Authorization": format!("Bearer {}", "a".repeat(16)), "limit": 5_u32}
    });
    let out = sanitize_json(&args);
    assert_eq!(out["api_key"], "sk-***11", "{out}");
    assert_eq!(out["api-key"], "***", "{out}");
    assert_eq!(out["x-api-key"], "***", "{out}");
    assert_eq!(out["API Key"], "***", "{out}");
    assert_eq!(out["password"], "***", "{out}");
    assert_eq!(out["access_token"], "abc***yz", "{out}");
    assert_eq!(out["client_secret"], "***", "{out}");
    for key in [
        "accessToken",
        "clientSecret",
        "xApiKey",
        "APIToken",
        "refreshTokens",
        "apiKeys",
        "tokens",
        "proxy-authorization",
        "set-cookie",
        "dbpassword",
        "sessiontoken",
    ] {
        assert_eq!(out[key], "***", "{key}: {out}");
    }
    assert_eq!(out["db_password"], "***", "{out}");
    assert_eq!(out["old_passwd"], "***", "{out}");
    assert_eq!(out["options"]["Authorization"], "Bea***aa", "{out}");
    assert_eq!(out["query"], "обычный запрос", "{out}");
    assert_eq!(out["options"]["limit"], 5_u32, "{out}");
}

/// Keeps serialized JSON text within the cap and ends it with an ellipsis.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn sanitize_json_text_stays_bounded() {
    let args = json!({
        "a": "x".repeat(500),
        "b": "y".repeat(500),
        "c": "z".repeat(500)
    });
    let out = sanitize_json_text(&args);
    assert_eq!(out.chars().count(), MAX_JSON_CHARS + 1, "{out}");
    assert!(out.ends_with('…'), "{out}");
}
