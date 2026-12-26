use crate::test_support::{
    ffmpeg_available, mock_server, mock_server_with_statuses, timed_mock_server,
    write_ogg_opus_fixture,
};
use crate::voice::VoiceError;
use crate::voice_stt::{
    TranscriptionUpload, sanitize_error_body, transcribe_bytes, upload_transcription,
};
use crate::*;
use bytes::Bytes;

/// A 400 on the raw Ogg/Opus upload retries with a converted WAV file.
///
/// # Panics
///
/// Panics when the retry, conversion, or assertions fail.
#[tokio::test]
async fn transcription_retries_with_wav_after_http_400() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg, 1);
    let bytes = fs::read(&ogg).unwrap();
    let server = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, r#"{"text":"привет"}"#.into()),
    ])
    .await;
    let (text, usage) = transcribe_bytes(bytes, "ogg", 1, &server.url, Some("test-gateway-key"))
        .await
        .expect("HTTP 400 followed by WAV conversion retry");
    assert_eq!(text, "привет");
    assert_eq!(usage, None);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one rejected upload and one WAV retry");
    let first = &requests[0];
    assert!(first.contains("filename=\"voice.ogg\""), "{first}");
    assert!(
        first
            .to_ascii_lowercase()
            .contains("content-type: audio/ogg"),
        "{first}"
    );
    let second = &requests[1];
    assert!(second.contains("filename=\"voice.wav\""), "{second}");
    assert!(
        second
            .to_ascii_lowercase()
            .contains("content-type: audio/wav"),
        "{second}"
    );
    assert!(second.contains("RIFF"), "{second}");
    assert!(second.contains("WAVE"), "{second}");
    drop(requests);
    server.task.abort();
}

/// A 38-second Ogg/Opus voice note exceeds the single WAV upload cap and is
/// retried as bounded WAV segments instead of skipping the retry.
///
/// # Panics
///
/// Panics when the conversion, transcription, or assertions fail.
#[tokio::test]
async fn voice_note_38s_ogg_is_transcribed_with_segmented_wav_retry() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg, 38);
    let bytes = fs::read(&ogg).unwrap();
    let server = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (
            200,
            r#"{"text":"первая часть","usage":{"prompt_tokens":100,"completion_tokens":10}}"#
                .into(),
        ),
        (
            200,
            r#"{"text":"вторая часть","usage":{"prompt_tokens":150,"completion_tokens":20}}"#
                .into(),
        ),
    ])
    .await;
    let (text, usage) = transcribe_bytes(bytes, "ogg", 38, &server.url, Some("test-gateway-key"))
        .await
        .expect("38-second voice note transcribed after segmented WAV conversion");
    assert_eq!(text, "первая часть вторая часть");
    let summed_usage = usage.expect("summed segment usage");
    assert_eq!(summed_usage.input_tokens, 250);
    assert_eq!(summed_usage.output_tokens, 30);
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        3,
        "one rejected Ogg upload and two bounded WAV segments"
    );
    assert!(requests[0].contains("filename=\"voice.ogg\""));
    for request in &requests[1..] {
        assert!(
            request.contains("filename=\"voice.wav\""),
            "{}",
            &request[..request.len().min(240)]
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: audio/wav"),
            "{}",
            &request[..request.len().min(240)]
        );
        assert!(request.contains("RIFF") && request.contains("WAVE"));
        let head = request.split("\r\n\r\n").next().unwrap_or("");
        let content_length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .expect("segment request content-length");
        let max_bytes = usize::try_from(Config::default().voice.max_bytes).unwrap();
        assert!(
            content_length <= max_bytes + 4096,
            "segment upload is {content_length} bytes, over max_bytes {max_bytes} plus multipart framing"
        );
        assert!(
            content_length <= 1024 * 1024,
            "segment upload is {content_length} bytes, over the 1 MiB gateway cap"
        );
    }
    drop(requests);
    server.task.abort();
}

/// Segmented transcription caps the accumulated transcript at
/// `voice.max_transcript_chars` and stops uploading remaining segments.
///
/// # Panics
///
/// Panics when ffmpeg, the server, or the assertions fail.
#[tokio::test]
async fn segmented_transcription_stops_at_max_transcript_chars() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg, 38);
    let bytes = fs::read(&ogg).unwrap();
    let max_chars = config().voice.max_transcript_chars;
    let response = serde_json::json!({"text": "я".repeat(max_chars + 500)}).to_string();
    let server = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, response),
        (200, r#"{"text":"лишний сегмент"}"#.into()),
    ])
    .await;
    let (text, _usage) = transcribe_bytes(bytes, "ogg", 38, &server.url, Some("test-gateway-key"))
        .await
        .expect("first segment transcribed under the transcript cap");
    assert_eq!(text.chars().count(), max_chars);
    assert!(text.chars().all(|ch| ch == 'я'));
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "no segment upload after the transcript cap is reached"
    );
    drop(requests);
    server.task.abort();
}

/// An upload attempt is cut off at its attempt deadline instead of waiting for
/// the longer response timeout in `VOICE_CLIENT`.
///
/// # Panics
///
/// Panics when the upload fails with a different error.
#[tokio::test(start_paused = true)]
async fn upload_attempt_is_bounded_by_attempt_deadline() {
    let server = timed_mock_server(vec![(
        Duration::from_secs(3600),
        r#"{"text":"поздно"}"#.into(),
    )])
    .await;
    let payload = Bytes::from_static(b"OGG");
    let upload = TranscriptionUpload::new(&payload, "ogg", &server.url, &config().voice, None);
    let deadline = time::Instant::now() + Duration::from_secs(1);
    let failure = upload_transcription(deadline, upload)
        .await
        .expect_err("upload must stop at the attempt deadline");
    assert!(
        matches!(failure.error, VoiceError::Timeout),
        "expected timeout, got {:?}",
        failure.error
    );
    server.task.abort();
}

/// An empty segment transcript is skipped while an all-empty segmented
/// transcription still fails.
///
/// # Panics
///
/// Panics when ffmpeg, the server, or the assertions fail.
#[tokio::test]
async fn empty_segments_are_skipped_and_all_empty_segments_fail() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg, 38);
    let bytes = fs::read(&ogg).unwrap();
    let mixed = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, r#"{"text":""}"#.into()),
        (
            200,
            r#"{"text":"вторая часть","usage":{"prompt_tokens":10,"completion_tokens":2}}"#.into(),
        ),
    ])
    .await;
    let (text, usage) = transcribe_bytes(
        bytes.clone(),
        "ogg",
        38,
        &mixed.url,
        Some("test-gateway-key"),
    )
    .await
    .expect("empty first segment must not abort the second");
    assert_eq!(text, "вторая часть");
    assert_eq!(usage.expect("second segment usage").input_tokens, 10);
    assert_eq!(mixed.requests.lock().unwrap().len(), 3);
    mixed.task.abort();

    let silent = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, r#"{"text":""}"#.into()),
        (200, r#"{"text":"  "}"#.into()),
    ])
    .await;
    let result = transcribe_bytes(bytes, "ogg", 38, &silent.url, Some("test-gateway-key")).await;
    assert!(
        matches!(result, Err(VoiceError::Transcription)),
        "all-empty segments must fail: {result:?}"
    );
    assert_eq!(silent.requests.lock().unwrap().len(), 3);
    silent.task.abort();
}

/// Rejected JSON error fields are masked and bidi characters cannot reorder
/// the WARN preview; unparseable bodies are omitted rather than logged raw.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn error_preview_masks_json_secrets_and_omits_non_json() {
    let body = r#"{"error":{"message":"bad","api_key":"short-key","api-key":"shortsecret","x-api-key":"shortsecret","API Key":"shortsecret","token":"tok123","password":"pw"},"note":"left\u202eright"}"#;
    let preview = sanitize_error_body(body.as_bytes());
    assert!(!preview.contains("short-key"), "{preview}");
    assert!(!preview.contains("shortsecret"), "{preview}");
    assert!(!preview.contains("tok123"), "{preview}");
    assert!(!preview.contains("pw"), "{preview}");
    assert!(!preview.contains('\u{202e}'), "{preview}");
    assert!(preview.contains("\"api_key\":\"[redacted]\""), "{preview}");
    assert!(preview.contains("\"api-key\":\"[redacted]\""), "{preview}");
    assert!(
        preview.contains("\"x-api-key\":\"[redacted]\""),
        "{preview}"
    );
    assert!(preview.contains("\"API Key\":\"[redacted]\""), "{preview}");
    assert!(preview.contains("\"token\":\"[redacted]\""), "{preview}");
    assert!(preview.contains("\"password\":\"[redacted]\""), "{preview}");

    let long_body = r#"{"error":{"message":"ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ","api_key":"ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ"}}"#;
    let long_preview = sanitize_error_body(long_body.as_bytes());
    assert!(!long_preview.contains("ghp"), "{long_preview}");
    assert!(!long_preview.contains("XYZ"), "{long_preview}");
    assert_eq!(
        long_preview,
        "{\"error\":{\"api_key\":\"[redacted]\",\"message\":\"[redacted]\"}}"
    );

    let truncated = r#"{"error":{"api_key":"short-key"}"#;
    let omitted = sanitize_error_body(truncated.as_bytes());
    assert_eq!(omitted, "[non-JSON response body omitted]");
}

/// Bidi and control characters are stripped before JSON sanitization.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn error_preview_strips_controls_before_sensitive_key_matching() {
    let key_body = r#"{"pass\u200bword":"hunter2"}"#;
    let key_preview = sanitize_error_body(key_body.as_bytes());
    assert!(!key_preview.contains("hunter2"), "{key_preview}");
    assert!(!key_preview.contains('\u{200b}'), "{key_preview}");
    assert!(
        key_preview.contains("\"password\":\"[redacted]\""),
        "{key_preview}"
    );

    let value_body = r#"{"error":{"message":"pass\u200bword: hunter3"}}"#;
    let value_preview = sanitize_error_body(value_body.as_bytes());
    assert!(!value_preview.contains("hunter3"), "{value_preview}");
    assert!(!value_preview.contains('\u{200b}'), "{value_preview}");
    assert!(value_preview.contains("[redacted]"), "{value_preview}");
}

/// Bidi and control characters written literally are stripped before JSON
/// sanitization.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn error_preview_literal_format_chars() {
    let key_body = "{\"pass\u{200b}word\":\"hunter2\"}";
    let key_preview = sanitize_error_body(key_body.as_bytes());
    assert!(!key_preview.contains("hunter2"), "{key_preview}");
    assert!(!key_preview.contains('\u{200b}'), "{key_preview}");
    assert!(
        key_preview.contains("\"password\":\"[redacted]\""),
        "{key_preview}"
    );

    let value_body = "{\"error\":{\"message\":\"pass\u{200b}word: hunter3\"}}";
    let value_preview = sanitize_error_body(value_body.as_bytes());
    assert!(!value_preview.contains("hunter3"), "{value_preview}");
    assert!(!value_preview.contains('\u{200b}'), "{value_preview}");
    assert!(value_preview.contains("[redacted]"), "{value_preview}");
}

/// Credentials written as free text inside valid JSON values are masked.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn error_preview_masks_free_text_credentials() {
    for (body, secret) in [
        (r#"{"error":{"message":"password: hunter2"}}"#, "hunter2"),
        (
            r#"{"error":{"message":"API key: shortsecret"}}"#,
            "shortsecret",
        ),
        (
            r#"{"error":{"message":"api_key: shortsecret"}}"#,
            "shortsecret",
        ),
        (r#"{"error":{"message":"password= hunter2"}}"#, "hunter2"),
        (r#"{"error":{"message":"password = hunter2"}}"#, "hunter2"),
        (
            r#"{"error":{"message":"api_key = shortsecret"}}"#,
            "shortsecret",
        ),
        (r#"{"error":{"message":"password:\"two words\""}}"#, "words"),
        (r#"{"error":{"message":"API key:\"two words\""}}"#, "words"),
        (
            r#"{"error":{"message":"api_key = \"two words\""}}"#,
            "words",
        ),
    ] {
        let preview = sanitize_error_body(body.as_bytes());
        assert!(!preview.contains(secret), "{body} -> {preview}");
    }
}

/// Sanitized JSON keeps its structure after a free-text masked assignment.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn error_preview_preserves_json_after_free_text_mask() {
    let body = r#"{"error":{"message":"password: hunter2","type":"invalid_request_error"}}"#;
    let preview = sanitize_error_body(body.as_bytes());
    assert!(!preview.contains("hunter2"), "{preview}");
    assert!(
        preview.contains("\"message\":\"password: [redacted]\""),
        "{preview}"
    );
    assert!(
        preview.contains("\"type\":\"invalid_request_error\"}"),
        "{preview}"
    );
}

/// Every known container maps to its matching filename and MIME type.
///
/// # Panics
///
/// Panics when a request differs from the expected container metadata.
#[tokio::test]
async fn transcription_request_uses_container_mime_for_every_format() {
    for (format, mime) in [
        ("ogg", "audio/ogg"),
        ("mp3", "audio/mpeg"),
        ("wav", "audio/wav"),
        ("flac", "audio/flac"),
        ("m4a", "audio/mp4"),
        ("webm", "audio/webm"),
    ] {
        let server = mock_server(vec![r#"{"text":"ок"}"#.into()]).await;
        let (text, _) = transcribe_bytes(b"audio".to_vec(), format, 1, &server.url, None)
            .await
            .unwrap();
        assert_eq!(text, "ок");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "{format}");
        let request = &requests[0];
        assert!(
            request.contains(&format!("filename=\"voice.{format}\"")),
            "{format}: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains(&format!("content-type: {mime}")),
            "{format}: {request}"
        );
        drop(requests);
        server.task.abort();
    }
}
