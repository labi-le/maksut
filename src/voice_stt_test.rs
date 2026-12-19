use crate::test_support::{mock_server, mock_server_with_statuses};
use crate::voice_stt::transcribe_bytes;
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

/// A 400 on the raw Ogg/Opus upload retries with a 16 kHz mono PCM WAV file.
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
    let (text, usage) = transcribe_bytes(bytes, "ogg", &server.url, Some("test-gateway-key"))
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
        let (text, _) = transcribe_bytes(b"audio".to_vec(), format, &server.url, None)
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
