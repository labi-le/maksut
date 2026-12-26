use crate::test_support::{mock_server, mock_server_with_statuses};
use crate::voice::VoiceError;
use crate::voice_stt::{convert_to_wav, sanitize_error_body, transcribe_bytes};
use crate::*;
use std::process::Command as StdCommand;

/// Whether `ffmpeg` is on `PATH`.
fn ffmpeg_available() -> bool {
    StdCommand::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Writes a short Ogg/Opus file like a Telegram voice note.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
fn write_ogg_opus_fixture(path: &Path) {
    assert!(
        StdCommand::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.2",
                "-c:a",
                "libopus",
                "-f",
                "ogg",
                "-y",
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Returns the body of the first WAV chunk with `id`.
fn wav_chunk_body(wav: &[u8], id: [u8; 4]) -> Option<&[u8]> {
    let mut offset = 12_usize;
    while let Some(header) = wav.get(offset..offset.checked_add(8)?) {
        let size = usize::try_from(u32::from_le_bytes(header.get(4..8)?.try_into().ok()?)).ok()?;
        let body_start = offset.checked_add(8)?;
        let body_end = body_start.checked_add(size)?;
        let body = wav.get(body_start..body_end)?;
        if header.get(..4)? == id.as_slice() {
            return Some(body);
        }
        offset = body_end.checked_add(size & 1)?;
    }
    None
}

/// The retry conversion produces the 16 kHz mono signed 16-bit PCM WAV the
/// `GigaAM` endpoint requires, not merely a WAV container.
///
/// # Panics
///
/// Panics when ffmpeg or the WAV header assertions fail.
#[tokio::test]
async fn wav_conversion_outputs_16khz_mono_s16le_pcm() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg);
    let bytes = fs::read(&ogg).unwrap();
    let wav = convert_to_wav(&bytes, "ogg", Config::default().voice.max_bytes)
        .await
        .expect("Ogg converted to WAV");
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    let fmt = wav_chunk_body(&wav, *b"fmt ").expect("fmt chunk");
    assert!(fmt.len() >= 16, "short fmt chunk: {}", fmt.len());
    assert_eq!(
        u16::from_le_bytes(fmt[..2].try_into().unwrap()),
        1,
        "audio format must be PCM"
    );
    assert_eq!(
        u16::from_le_bytes(fmt[2..4].try_into().unwrap()),
        1,
        "channel count must be mono"
    );
    assert_eq!(
        u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
        16_000,
        "sample rate must be 16 kHz"
    );
    assert_eq!(
        u32::from_le_bytes(fmt[8..12].try_into().unwrap()),
        32_000,
        "byte rate must be 32 kB/s"
    );
    assert_eq!(
        u16::from_le_bytes(fmt[12..14].try_into().unwrap()),
        2,
        "block align must be 2 bytes"
    );
    assert_eq!(
        u16::from_le_bytes(fmt[14..16].try_into().unwrap()),
        16,
        "sample width must be 16 bits"
    );
    assert!(
        wav_chunk_body(&wav, *b"data").is_some_and(|data| !data.is_empty()),
        "WAV has no audio data"
    );
    let cap = u64::try_from(wav.len()).unwrap();
    assert!(convert_to_wav(&bytes, "ogg", cap).await.is_some());
    assert!(convert_to_wav(&bytes, "ogg", cap - 1).await.is_none());
}

/// A 38 s rejected Ogg/Opus upload retries with a converted WAV file.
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
    write_ogg_opus_fixture(&ogg);
    let bytes = fs::read(&ogg).unwrap();
    let server = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, r#"{"text":"привет"}"#.into()),
    ])
    .await;
    let (text, usage) = transcribe_bytes(bytes, "ogg", 38, &server.url, Some("test-gateway-key"))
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

/// Audio longer than the converted WAV upload cap skips the retry.
///
/// # Panics
///
/// Panics when the server or assertions fail.
#[tokio::test]
async fn long_audio_skips_wav_retry_when_converted_bytes_exceed_upload_cap() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg);
    let bytes = fs::read(&ogg).unwrap();
    let server = mock_server_with_statuses(vec![
        (
            400,
            r#"{"error":{"message":"unsupported audio format"}}"#.into(),
        ),
        (200, r#"{"text":"привет"}"#.into()),
    ])
    .await;
    let result = transcribe_bytes(bytes, "ogg", 656, &server.url, Some("test-gateway-key")).await;
    assert!(matches!(result, Err(VoiceError::Transcription)));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "no WAV retry for audio over the cap");
    drop(requests);
    server.task.abort();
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
