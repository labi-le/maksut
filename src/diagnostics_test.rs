use crate::feature_support::*;
use crate::test_support::*;
use crate::*;
use core::sync::atomic::Ordering;

/// # Panics
///
/// Panics when a stderr line maps to the wrong category or leaks a secret.
#[test]
fn stderr_categories_are_specific_and_never_copy_secrets() {
    for (line, expected) in [
        (
            "ERROR: [youtube] abc: Requested format is not available.",
            "Format unavailable",
        ),
        (
            "ERROR: [youtube] abc: This video is available to this channel's members.",
            "Members only",
        ),
        (
            "ERROR: [youtube] abc: The uploader has not made this video available in your country.",
            "Region blocked",
        ),
        (
            "ERROR: [youtube] abc: Unable to download video data: Connection reset by peer",
            "Network error",
        ),
        (
            "ERROR: [youtube] abc: Postprocessing: Conversion failed!",
            "Processing failed",
        ),
        (
            "ERROR: [youtube] abc: No space left on device",
            "Temporary storage limit",
        ),
        (
            "ERROR: [youtube] abc: does not pass filter (!is_live & duration <= 1020), skipping",
            "Video filtered",
        ),
        (
            "WARNING: [youtube] abc: Fresh cookies may be needed.\n[download] Got error: Read timed out. (read timeout=15.0)",
            "Timeout",
        ),
        (
            "WARNING: [youtube] abc: The provided YouTube account cookies are no longer valid.\n[download] Got error: Read timed out. (read timeout=15.0). Giving up after 2 retries",
            "Timeout",
        ),
        (
            "ERROR: [youtube] abc: The provided YouTube account cookies are no longer valid.",
            "Cookies expired",
        ),
    ] {
        assert_eq!(stderr_detail(line), expected, "{line}");
    }
    let secret = "ERROR: [youtube] Cookie: secret BOT_TOKEN=synthetic-secret token=secret";
    assert_eq!(stderr_detail(secret), "Download failed");
    assert!(!stderr_detail(secret).contains("secret"));
}

/// # Panics
///
/// Panics when a selection detail is reported for the wrong skip mix.
#[test]
fn selection_detail_stays_reportable_when_one_skip_is_not_a_limit() {
    let mut selection = Selection {
        files: Vec::new(),
        skipped: 2,
        size_skipped: 1,
        limit_skipped: 0,
    };
    // One unsupported or empty file keeps the cause reportable even next to a limit skip.
    assert_eq!(limit_selection_detail(&selection), None);
    selection.size_skipped = 2;
    assert_eq!(limit_selection_detail(&selection), Some("Size limit"));
    selection.size_skipped = 0;
    selection.limit_skipped = 2;
    assert_eq!(limit_selection_detail(&selection), Some("Media limit"));
    selection.skipped = 0;
    selection.limit_skipped = 0;
    assert_eq!(limit_selection_detail(&selection), None);
}

/// # Panics
///
/// Panics when the download does not record one sanitized diagnostic.
#[cfg(unix)]
#[tokio::test]
async fn failed_tiktok_download_persists_sanitized_http_diagnostic_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let settings = fake_settings(
        root.path(),
        "#!/bin/sh\nprintf '%s\\n' 'ERROR: [TikTok] HTTP Error 403' >&2\nexit 9\n",
    )
    .await;
    let database_url = format!("sqlite://{}", root.path().join("state.db").display());
    let (bot, calls, server) = recording_bot(true, true).await;
    let message = serde_json::from_value::<Message>(serde_json::json!({
        "message_id": 73_u32, "date": 1_700_000_000_u32,
        "chat": {"id": 1_i64, "type": "private"},
        "from": {"id": 1_u64, "is_bot": false, "first_name": "Owner"},
        "text": "https://www.tiktok.com/@name/video/111?token=do-not-store"
    }))
    .unwrap();
    Box::pin(time::timeout(
        Duration::from_secs(5),
        handle_message(bot, message, Arc::new(settings)),
    ))
    .await
    .expect("fake yt-dlp request stalled")
    .unwrap();
    assert!(
        calls
            .lock()
            .await
            .iter()
            .any(|(path, _)| api_method_is(path, "sendMessage"))
    );
    server.abort();

    // Read from a fresh pool, not the request's in-memory state.
    let database = open_database(&database_url).await.unwrap();
    let rows: Vec<(String, String, String, String, String, i64)> = sqlx::query_as(
            "SELECT CAST(created_at AS TEXT), url_host, url_path, stage, detail, exit_code FROM download_failures"
        ).fetch_all(&database).await.unwrap();
    assert_eq!(
        rows.len(),
        1,
        "one failure should have one persistent diagnostic"
    );
    let (created_at, host, path, stage, detail, exit_code) = &rows[0];
    assert!(!created_at.is_empty(), "created_at: {created_at:?}");
    assert_eq!(host, "www.tiktok.com");
    assert_eq!(path, "/@name/video/111");
    assert_eq!(stage, "yt-dlp");
    assert_eq!(detail, "HTTP 403");
    assert_eq!(*exit_code, 9);
    for field in [created_at, host, path, stage, detail] {
        assert!(
            !field.contains("do-not-store") && !field.contains("token="),
            "persisted diagnostics must not include request secrets"
        );
    }
}

/// # Panics
///
/// Panics when an auth refresh, ACK or retry event is missing or out of order.
#[cfg(unix)]
#[tokio::test]
async fn failure_trace_persists_ordered_auth_refresh_ack_and_second_failure() {
    let root = tempfile::tempdir().unwrap();
    let (mut cfg, source) = cookie_refresh_fixture(root.path(), true).await;
    let database_url = format!("sqlite://{}", root.path().join("state.db").display());
    let (url, calls, _sources, server) = fake_cookie_service(source, 200).await;
    cfg.cookie_refresh_url = Some(url);
    let (bot, _, server_bot) = recording_bot(true, true).await;
    let message = serde_json::from_value::<Message>(serde_json::json!({
        "message_id": 74_u32, "date": 1_700_000_000_u32,
        "chat": {"id": 1_i64, "type": "private"},
        "from": {"id": 1_u64, "is_bot": false, "first_name": "Owner"},
        "text": "https://youtu.be/abc"
    }))
    .unwrap();
    Box::pin(time::timeout(
        Duration::from_secs(5),
        handle_message(bot, message, Arc::new(cfg)),
    ))
    .await
    .expect("authentication retry stalled")
    .unwrap();
    server.abort();
    server_bot.abort();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(cookie_refresh_attempts(root.path()), 2);

    let database = open_database(&database_url).await.unwrap();
    let parents: Vec<(i64, String, String, Option<i64>)> =
        sqlx::query_as("SELECT rowid, stage, detail, exit_code FROM download_failures")
            .fetch_all(&database)
            .await
            .unwrap();
    assert_eq!(
        parents.len(),
        1,
        "both attempts belong to one failure record"
    );
    let (failure_rowid, stage, detail, exit_code) = &parents[0];
    assert_eq!(
        (stage.as_str(), detail.as_str(), *exit_code),
        ("yt-dlp", "Authentication required", Some(1)),
        "the parent diagnostic must retain the first failure"
    );
    let table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'download_failure_events'"
        ).fetch_one(&database).await.unwrap();
    assert_eq!(table_count, 1, "failure events must be persisted in SQLite");
    let events: Vec<(i64, String, String, Option<i64>)> = sqlx::query_as(
            "SELECT event_index, stage, detail, exit_code FROM download_failure_events WHERE failure_rowid = ? ORDER BY event_index"
        ).bind(failure_rowid).fetch_all(&database).await.unwrap();
    assert!(
        (5..=12).contains(&events.len()),
        "missing lifecycle event or unbounded trace: {events:?}"
    );
    assert!(
        events
            .iter()
            .zip(events.iter().skip(1))
            .all(|(left, right)| left.0 < right.0),
        "event order must be stable"
    );
    assert_eq!(
        (&*events[0].1, &*events[0].2, events[0].3),
        ("yt-dlp", "Authentication required", Some(1))
    );
    assert_eq!(
        (
            &*events.last().unwrap().1,
            &*events.last().unwrap().2,
            events.last().unwrap().3
        ),
        ("yt-dlp", "Authentication required", Some(9)),
        "the retry's exit code must not be replaced by the first attempt's"
    );
    let labels: Vec<String> = events
        .iter()
        .map(|(_, event_stage, event_detail, _)| {
            format!("{event_stage} {event_detail}").to_ascii_lowercase()
        })
        .collect();
    let request = labels
        .iter()
        .position(|label| label.contains("refresh") && label.contains("request"))
        .expect("refresh request event is missing");
    let ack = labels
        .iter()
        .position(|label| label.contains("ack"))
        .expect("refresh ACK event is missing");
    let retry = labels
        .iter()
        .position(|label| label.contains("retry"))
        .expect("retry attempt event is missing");
    assert!(
        0 < request && request < ack && ack < retry && retry < events.len() - 1,
        "refresh request, ACK, retry and failures must occur in that order: {events:?}"
    );
}

/// # Panics
///
/// Panics when the failure journal keeps evicted children or raw secrets.
#[cfg(unix)]
#[tokio::test]
async fn failure_trace_retention_evicts_old_children_and_never_persists_stderr_secrets() {
    let root = tempfile::tempdir().unwrap();
    let settings = fake_settings(
        root.path(),
        r"#!/bin/sh
printf '%s\n' 'ERROR: [youtube] HTTP Error 403' 'Cookie: secret' \
  'https://youtube.com/watch?v=x&token=secret' 'BOT_TOKEN=synthetic-secret' >&2
exit 9
",
    )
    .await;
    let database_url = format!("sqlite://{}", root.path().join("state.db").display());
    let (bot, _, server) = recording_bot(true, true).await;
    let message = serde_json::from_value::<Message>(serde_json::json!({
        "message_id": 75_u32, "date": 1_700_000_000_u32,
        "chat": {"id": 1_i64, "type": "private"},
        "from": {"id": 1_u64, "is_bot": false, "first_name": "Owner"},
        "text": "https://youtu.be/abc"
    }))
    .unwrap();
    Box::pin(time::timeout(
        Duration::from_secs(5),
        handle_message(bot, message, Arc::new(settings)),
    ))
    .await
    .expect("synthetic stderr download stalled")
    .unwrap();
    server.abort();
    let database = open_database(&database_url).await.unwrap();
    let table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'download_failure_events'"
        ).fetch_one(&database).await.unwrap();
    assert_eq!(table_count, 1, "failure trace table must be initialized");
    let oldest: i64 = sqlx::query_scalar("SELECT rowid FROM download_failures")
        .fetch_one(&database)
        .await
        .unwrap();
    let first_events: Vec<(String, String, Option<i64>)> = sqlx::query_as(
            "SELECT stage, detail, exit_code FROM download_failure_events WHERE failure_rowid = ? ORDER BY event_index"
        ).bind(oldest).fetch_all(&database).await.unwrap();
    assert!(
        !first_events.is_empty(),
        "generic downloader failures need a final trace event"
    );
    assert_eq!(
        first_events.last().unwrap(),
        &("yt-dlp".to_owned(), "HTTP 403".to_owned(), Some(9))
    );
    assert_events_free_of_stderr_secrets(&first_events);

    let url = allowed_url("https://youtu.be/abc").unwrap();
    for _ in 0_u32..201_u32 {
        record_failure(
            &database,
            &url,
            FailureDiagnostic {
                stage: "yt-dlp",
                detail: "HTTP 403",
                exit_code: Some(9_i32),
            },
        )
        .await;
    }
    let parents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM download_failures")
        .fetch_one(&database)
        .await
        .unwrap();
    assert_eq!(
        parents, 200,
        "only the 200 most recent parent failures may remain"
    );
    let old_children: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM download_failure_events WHERE failure_rowid = ?")
            .bind(oldest)
            .fetch_one(&database)
            .await
            .unwrap();
    assert_eq!(
        old_children, 0,
        "evicted failures must not retain child events"
    );
    let orphaned: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM download_failure_events AS e LEFT JOIN download_failures AS f ON f.rowid = e.failure_rowid WHERE f.rowid IS NULL"
        ).fetch_one(&database).await.unwrap();
    assert_eq!(orphaned, 0, "event retention must track parent retention");
    let missing_or_unbounded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM download_failures AS f WHERE (SELECT COUNT(*) FROM download_failure_events AS e WHERE e.failure_rowid = f.rowid) NOT BETWEEN 1 AND 12"
        ).fetch_one(&database).await.unwrap();
    assert_eq!(
        missing_or_unbounded, 0,
        "each retained generic failure needs a bounded final event"
    );
}

/// # Panics
///
/// Panics when any persisted event contains a raw stderr secret.
fn assert_events_free_of_stderr_secrets(events: &[(String, String, Option<i64>)]) {
    for (stage, detail, _) in events {
        for secret in [
            "Cookie: secret",
            "token=secret",
            "BOT_TOKEN=synthetic-secret",
        ] {
            assert!(
                !stage.contains(secret) && !detail.contains(secret),
                "persisted failure events must never contain raw stderr secrets"
            );
        }
    }
}

/// # Panics
///
/// Panics when distinct source failures collapse or leak diagnostics.
#[tokio::test]
async fn features_actual_source_failures_explain_distinct_causes_without_leaking_diagnostics() {
    let mut reasons = Vec::new();
    for (stderr, keywords) in [
        ("HTTP Error 403", &["403", "отказ", "запрет"][..]),
        ("HTTP Error 404", &["404", "не найден", "удал"][..]),
        (
            "This video is private",
            &["закрыт", "приват", "private"][..],
        ),
        (
            "cookies have expired",
            &["cookies", "cookie", "авторизац", "вход"][..],
        ),
        ("HTTP Error 429", &["429", "част", "лимит", "подожд"][..]),
        (
            "HTTP Error 503",
            &["503", "временн", "недоступ", "серв"][..],
        ),
        (
            "Unsupported URL",
            &["не поддерж", "неподдерж", "unsupported"][..],
        ),
        (
            "unrecognised synthetic downloader error",
            &["неизвест", "unknown", "причин"][..],
        ),
    ] {
        let tail = format!(
            "printf '%s\\n' 'ERROR: {stderr} https://evil.invalid/?token={SECRET} Cookie: {SECRET} BOT_TOKEN={SECRET}' >&2\nexit 9"
        );
        let fixture = FeatureFixture::new(&[], &tail).await;
        Box::pin(fixture.send(1, 1, "Owner", &format!("{LINK}&token={SECRET}"))).await;
        let requests = fixture.api.snapshot().await;
        feature_retained(&requests);
        assert!(!requests.iter().any(FeatureRequest::is_media));
        let reason = feature_reason(&requests, keywords);
        assert!(
            !reasons.contains(&reason),
            "distinct public failure causes must not collapse into check-link"
        );
        reasons.push(reason);
        feature_journal_is_safe(&fixture.cfg.database).await;
    }
}

/// # Panics
///
/// Panics when a size-limit skip posts a chat message.
#[tokio::test]
async fn features_size_limit_skip_is_silent_and_journaled() {
    let mut fixture = FeatureFixture::new(&["mp4"], "exit 0").await;
    let mut cfg = (*fixture.cfg).clone();
    cfg.max_media_bytes = 5; // The completed supported file is eight bytes.
    fixture.cfg = Arc::new(cfg);
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "sendmessage"),
        "a size-limit skip must not post a chat message"
    );
    feature_retained(&requests);
    feature_journal_cause(&fixture.cfg.database, &["size limit"]).await;
}

/// # Panics
///
/// Panics when an unsupported file next to a size skip is not reported.
#[tokio::test]
async fn features_mixed_unsupported_and_size_skips_keep_their_chat_message() {
    let mut fixture = FeatureFixture::new(&[], "exit 0").await;
    let mut cfg = (*fixture.cfg).clone();
    cfg.max_media_bytes = 100;
    fixture.cfg = Arc::new(cfg);
    fs::write(
        &fixture.cfg.ytdlp_bin,
        format!(
            "#!/bin/sh\n# CUSTOM_METADATA\ndir=; manifest=\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --output) shift; dir=\"${{1%/*}}\" ;;\n    --print-to-file) shift; shift; manifest=$1 ;;\n  esac\n  shift\ndone\ncp '{}' \"$dir/big.mp4\"\nprintf unsupported > \"$dir/small.flv\"\nprintf '%s\\n' \"$dir/big.mp4\" \"$dir/small.flv\" > \"$manifest\"\nexit 0\n",
            av_fixture().display()
        ),
    )
    .unwrap();
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    assert!(
        requests
            .iter()
            .any(|request| request.method == "sendmessage"),
        "an unsupported file next to a size skip must stay reportable"
    );
    feature_journal_cause(&fixture.cfg.database, &["size limit"]).await;
}

/// # Panics
///
/// Panics when a duration or live-stream skip posts a chat message.
#[tokio::test]
async fn features_long_or_live_video_skip_is_silent_and_journaled() {
    let fixture = FeatureFixture::new(&[], "exit 0").await;
    fs::write(
        &fixture.cfg.ytdlp_bin,
        "#!/bin/sh\n# CUSTOM_METADATA\nprintf '%s\\n' 'ERROR: [youtube] abc: does not pass filter (!is_live & duration <= 1020), skipping' >&2\nexit 9\n",
    )
    .unwrap();
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "sendmessage"),
        "a duration or live-stream skip must not post a chat message"
    );
    feature_retained(&requests);
    feature_journal_cause(&fixture.cfg.database, &["video filtered"]).await;
}

/// # Panics
///
/// Panics when an empty source is reported as an access failure.
#[tokio::test]
async fn features_empty_successful_source_reports_missing_media_not_an_invented_access_failure() {
    let fixture = FeatureFixture::new(&[], "exit 0").await;
    Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
    let requests = fixture.api.snapshot().await;
    feature_retained(&requests);
    assert!(!requests.iter().any(FeatureRequest::is_media));
    let reason = feature_reason(
        &requests,
        &["не найден", "нет медиа", "медиа не", "no media"],
    );
    assert!(!reason.contains("403") && !reason.contains("cookies") && !reason.contains("приват"));
}

/// # Panics
///
/// Panics when a source restriction is unexplained or leaks its detail.
#[tokio::test]
async fn features_source_access_restrictions_are_explained_without_leaking_details() {
    for (url, error) in [
        (
            "https://www.tiktok.com/@name/video/111",
            "Your IP address is blocked from accessing this post",
        ),
        (
            "https://www.instagram.com/reel/restricted/",
            "This content isn't available to everyone: It can't be seen by certain audiences.",
        ),
    ] {
        let fixture = FeatureFixture::new(&[], "exit 0").await;
        fs::write(
            &fixture.cfg.ytdlp_bin,
            format!("#!/bin/sh\nprintf '%s\\n' \"ERROR: {error} Cookie: {SECRET}\" >&2\nexit 1\n"),
        )
        .unwrap();
        Box::pin(fixture.send(1, 1, "Owner", url)).await;
        let requests = fixture.api.snapshot().await;
        assert!(!requests.iter().any(FeatureRequest::is_media));
        feature_retained(&requests);
        let _reason: String = feature_reason(&requests, &["ограничил"]);
        feature_journal_cause(&fixture.cfg.database, &["restricted"]).await;
    }
}

/// # Panics
///
/// Panics when the newest actionable cause is not the one reported.
#[tokio::test]
async fn features_latest_actionable_source_error_after_format_fallback_reaches_the_user() {
    let fixture = FeatureFixture::new(&[], "exit 0").await;
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf '%s\n' '{{"live_status":"not_live","duration":1,"formats":[{{"format_id":"18","ext":"mp4","vcodec":"avc1.42001e","acodec":"mp4a.40.2","width":32,"height":32,"filesize":100000}}]}}'
    exit 0
  fi
done
selected=no
while [ "$#" -gt 0 ]; do
  case "$1" in -f) shift; if [ "$1" = 18 ]; then selected=yes; fi ;; esac
  shift
done
printf 'attempt\n' >> '{}/attempts'
if [ "$selected" = yes ]; then
  printf '%s\n' 'ERROR: HTTP Error 403' >&2
else
  printf '%s\n' 'ERROR: HTTP Error 404' >&2
fi
exit 9
"#,
        fixture.root.path().display()
    );
    fs::write(&fixture.cfg.ytdlp_bin, script).unwrap();
    Box::pin(fixture.send(1, 1, "Owner", "https://youtu.be/abc")).await;
    let requests = fixture.api.snapshot().await;
    feature_retained(&requests);
    assert!(!requests.iter().any(FeatureRequest::is_media));
    let _reason: String = feature_reason(&requests, &["404", "не найден", "удал"]);
    feature_journal_cause(&fixture.cfg.database, &["404"]).await;
    assert_eq!(
        cookie_refresh_attempts(fixture.root.path()),
        2,
        "the source format fallback should happen once and preserve its newer failure cause"
    );
}

/// # Panics
///
/// Panics when a source metadata error is misclassified or leaks its detail.
#[tokio::test]
async fn features_metadata_source_errors_explain_safe_http_causes_for_pinterest_and_instagram() {
    for (url, code, keywords) in [
        (
            "https://www.pinterest.com/pin/123456789/",
            "403",
            &["403", "отказ", "запрет"][..],
        ),
        (
            "https://www.instagram.com/p/feature-post/",
            "404",
            &["404", "не найден", "удал"][..],
        ),
    ] {
        let fixture = FeatureFixture::new(&[], "exit 0").await;
        let script = format!(
            r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf '%s\n' 'ERROR: HTTP Error {code} https://evil.invalid/?token={SECRET} Cookie: {SECRET} BOT_TOKEN={SECRET}' >&2
    exit 9
  fi
done
exit 19
"#
        );
        fs::write(&fixture.cfg.ytdlp_bin, script).unwrap();
        Box::pin(fixture.send(1, 1, "Owner", &format!("{url}?token={SECRET}"))).await;
        let requests = fixture.api.snapshot().await;
        assert!(
            !requests.iter().any(FeatureRequest::is_media),
            "failed source metadata must not invent deliverable media"
        );
        feature_retained(&requests);
        let _reason: String = feature_reason(&requests, keywords);
        feature_journal_is_safe(&fixture.cfg.database).await;
        feature_journal_cause(&fixture.cfg.database, &[code]).await;
    }
}

/// # Panics
///
/// Panics when an ambiguous delivery is resent or cached.
#[tokio::test]
async fn features_fresh_single_ambiguous_errors_never_document_fallback_or_cache() {
    for (extension, method) in [("jpg", "sendphoto"), ("mp3", "sendaudio")] {
        for (reply, keywords) in [
            (
                FeatureReply::Disconnect,
                &["сет", "соедин", "связ", "network", "тайм", "врем"][..],
            ),
            (
                FeatureReply::InvalidResponse,
                &["некоррект", "неверн", "ответ", "invalid response"][..],
            ),
            (
                FeatureReply::rate_limit(),
                &["17", "429", "част", "лимит", "подожд"][..],
            ),
        ] {
            let fixture = FeatureFixture::new(&[extension], "exit 0").await;
            fixture.api.reject_next(reply).await;
            Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
            let requests = fixture.api.snapshot().await;
            let media: Vec<_> = requests
                .iter()
                .filter(|request| request.is_media())
                .collect();
            assert_eq!(
                media.len(),
                1,
                "fresh single media cannot be resent after ambiguous delivery or rate limiting"
            );
            assert_eq!(media[0].method, method);
            assert!(
                !requests
                    .iter()
                    .any(|request| request.method == "senddocument"),
                "document fallback is unsafe without a definitive media rejection"
            );
            feature_retained(&requests);
            let _reason: String = feature_reason(&requests, keywords);
            feature_journal_is_safe(&fixture.cfg.database).await;
            let calls = fixture.calls();
            fixture.api.clear().await;
            Box::pin(fixture.send(1, 1, "Next request", LINK)).await;
            assert_eq!(
                fixture.calls(),
                calls + 1,
                "unsuccessful or ambiguous fresh delivery must not create a reusable cache entry"
            );
        }
    }
}
