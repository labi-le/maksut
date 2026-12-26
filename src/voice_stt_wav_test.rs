use crate::test_support::{ffmpeg_available, mock_server_with_statuses, write_ogg_opus_fixture};
use crate::voice::VoiceError;
use crate::voice_stt::transcribe_bytes;
use crate::voice_stt_wav::convert_to_wav_segments;
use crate::*;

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
    write_ogg_opus_fixture(&ogg, 1);
    let bytes = fs::read(&ogg).unwrap();
    let max_bytes = Config::default().voice.max_bytes;
    let segments = convert_to_wav_segments(&bytes, "ogg", max_bytes, max_bytes * 2)
        .await
        .expect("Ogg converted to WAV");
    let paths = segments.paths();
    assert_eq!(paths.len(), 1, "short clip fits one segment");
    let wav = fs::read(&paths[0]).unwrap();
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
}

/// Audio whose converted WAV exceeds `max_bytes` is split into bounded
/// segments that keep the 16 kHz mono signed 16-bit PCM format.
///
/// # Panics
///
/// Panics when ffmpeg or the segment assertions fail.
#[tokio::test]
async fn wav_over_max_bytes_is_split_into_bounded_segments() {
    if !ffmpeg_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ogg = dir.path().join("voice.ogg");
    write_ogg_opus_fixture(&ogg, 3);
    let bytes = fs::read(&ogg).unwrap();
    let max_bytes = 64 * 1024;
    let segments = convert_to_wav_segments(&bytes, "ogg", max_bytes, max_bytes * 3)
        .await
        .expect("3-second Ogg split into bounded WAV segments");
    let paths = segments.paths();
    assert!(
        paths.len() >= 2,
        "expected segmentation, got {} segment(s)",
        paths.len()
    );
    let mut total_pcm = 0_u64;
    for path in paths {
        let segment = fs::read(path).unwrap();
        assert!(
            u64::try_from(segment.len()).unwrap() <= max_bytes,
            "segment of {} bytes exceeds cap {max_bytes}",
            segment.len()
        );
        assert_eq!(&segment[..4], b"RIFF");
        assert_eq!(&segment[8..12], b"WAVE");
        let fmt = wav_chunk_body(&segment, *b"fmt ").expect("fmt chunk");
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
        let data = wav_chunk_body(&segment, *b"data").expect("data chunk");
        assert!(!data.is_empty(), "segment has no audio data");
        assert!(
            data.len().is_multiple_of(2),
            "PCM block alignment must be even"
        );
        total_pcm += u64::try_from(data.len()).unwrap();
    }
    assert!(
        (95_500..=97_000).contains(&total_pcm),
        "expected about 3 seconds of 16 kHz PCM, got {total_pcm} bytes"
    );
}

/// An audio file whose real duration exceeds a zero reported duration is
/// rejected when conversion reaches the duration cap instead of returning a
/// truncated transcript.
///
/// # Panics
///
/// Panics when the server, ffmpeg, or assertions fail.
#[tokio::test]
async fn underreported_duration_rejects_truncated_wav_conversion() {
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
        (200, r#"{"text":"частично"}"#.into()),
    ])
    .await;
    let result = transcribe_bytes(bytes, "ogg", 0, &server.url, Some("test-gateway-key")).await;
    assert!(
        matches!(result, Err(VoiceError::Transcription)),
        "truncated conversion must not return a partial transcript: {result:?}"
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "no WAV segment may be uploaded from a truncated conversion"
    );
    drop(requests);
    server.task.abort();
}
