use crate::log_sanitize::cap_chars;
use crate::log_sanitize::json::sanitize_json_redacted;
use crate::voice::{VOICE_CLIENT, VoiceError, read_bounded_body};
use crate::*;
use bytes::Bytes;
use reqwest::multipart::{Form, Part};
use std::io::Result as IoResult;
use std::process::Command as StdCommand;
use tokio::fs::{metadata, read, write};
use tokio::task::spawn_blocking;

/// Maximum rejected-response body bytes read for the diagnostic log field.
const ERROR_BODY_BYTES: u64 = 2048;
/// Character cap for the sanitized rejected-response preview.
const ERROR_PREVIEW_CHARS: usize = 500;
/// Sample rate and channel layout expected by the server `GigaAM` model.
const WAV_RATE_HZ: &str = "16000";
/// Bytes per second of 16 kHz mono signed 16-bit PCM WAV.
const WAV_PCM_BYTES_PER_SEC: u64 = 32_000;
/// Standard RIFF/WAVE header bytes in the converted file.
const WAV_HEADER_BYTES: u64 = 44;
/// Interval for checking a converting WAV against the upload byte cap.
const CONVERSION_SIZE_POLL: Duration = Duration::from_millis(300);

/// Sends `bytes` to the transcription endpoint and extracts text and usage.
///
/// An HTTP 400 on a non-WAV upload makes one WAV-conversion fallback repost
/// of 16 kHz mono PCM WAV when its estimated size fits `voice.max_bytes`;
/// longer audio skips the fallback and keeps the fallback marker, because the
/// `GigaAM` endpoint rejects Telegram's Ogg/Opus container and the error body
/// was otherwise discarded. This is the named `voice_stt.rs` exception to the
/// retry-driver rule: it changes the multipart payload after a specific 400
/// rather than replaying a transient failure.
///
/// # Errors
///
/// Returns `Transcription` for an invalid MIME type, transport or HTTP failure,
/// an unreadable body, or an empty transcript.
pub(crate) async fn transcribe_bytes(
    bytes: Vec<u8>,
    format: &str,
    duration_secs: u32,
    base_url: &Url,
    api_key: Option<&str>,
) -> Result<(String, Option<Usage>), VoiceError> {
    let endpoint = transcriptions_endpoint(base_url);
    let settings = &config().voice;
    // `Bytes` keeps the original upload without copying it for the 400 retry;
    // a WAV upload moves straight into its multipart body.
    let payload = Bytes::from(bytes);
    let retry_bytes = if format == "wav" {
        None
    } else {
        Some(payload.clone())
    };
    let first_response = send_transcription(payload, format, &endpoint, settings, api_key).await?;
    if first_response.status().is_success() {
        return parse_transcription(first_response).await;
    }
    let wav_bytes = u64::from(duration_secs)
        .saturating_mul(WAV_PCM_BYTES_PER_SEC)
        .saturating_add(WAV_HEADER_BYTES);
    let (code, body) = read_rejection(first_response).await;
    let retry_planned = code == 400 && retry_bytes.is_some() && wav_bytes <= settings.max_bytes;
    log_rejection(
        code,
        &body,
        format,
        if retry_planned {
            RejectionLevel::Debug
        } else {
            RejectionLevel::Warn
        },
    );
    if code != 400 {
        return Err(VoiceError::Transcription);
    }
    let Some(original) = retry_bytes else {
        return Err(VoiceError::Transcription);
    };
    if wav_bytes > settings.max_bytes {
        tracing::warn!(
            upload_format = format,
            duration_secs,
            wav_bytes,
            max_bytes = settings.max_bytes,
            "Voice transcription WAV retry skipped: converted WAV exceeds upload cap"
        );
        return Err(VoiceError::Transcription);
    }
    let Some(wav) = convert_to_wav(&original, format, settings.max_bytes).await else {
        log_rejection(code, &body, format, RejectionLevel::Warn);
        tracing::warn!(
            upload_format = format,
            "Voice transcription WAV conversion failed"
        );
        return Err(VoiceError::Transcription);
    };
    let retry_response =
        match send_transcription(Bytes::from(wav), "wav", &endpoint, settings, api_key).await {
            Ok(response) => response,
            Err(error) => {
                log_rejection(code, &body, format, RejectionLevel::Warn);
                return Err(error);
            }
        };
    if retry_response.status().is_success() {
        return parse_transcription(retry_response).await;
    }
    let (retry_code, retry_body) = read_rejection(retry_response).await;
    log_rejection(code, &body, format, RejectionLevel::Warn);
    log_rejection(retry_code, &retry_body, "wav", RejectionLevel::Warn);
    Err(VoiceError::Transcription)
}

/// Builds the transcription endpoint under `base_url`.
fn transcriptions_endpoint(base_url: &Url) -> Url {
    let mut endpoint = base_url.clone();
    endpoint.set_path(&format!(
        "{}/audio/transcriptions",
        endpoint.path().trim_end_matches('/')
    ));
    endpoint
}

/// Sends one multipart transcription request.
///
/// # Errors
///
/// Returns `Transcription` when the multipart body cannot be built or the
/// request fails at the transport level.
async fn send_transcription(
    bytes: Bytes,
    format: &str,
    endpoint: &Url,
    settings: &VoiceSettings,
    api_key: Option<&str>,
) -> Result<reqwest::Response, VoiceError> {
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let file = Part::stream_with_length(bytes, length)
        .file_name(format!("voice.{format}"))
        .mime_str(audio_mime(format))
        .map_err(|error| {
            tracing::debug!(%error, "voice transcription mime type rejected");
            VoiceError::Transcription
        })?;
    let form = Form::new()
        .text("model", settings.model.clone())
        .part("file", file);
    let mut request = VOICE_CLIENT.post(endpoint.clone()).multipart(form);
    if let Some(gateway_key) = api_key {
        request = request.bearer_auth(gateway_key);
    }
    request.send().await.map_err(|error| {
        tracing::debug!(%error, "voice transcription request failed");
        VoiceError::Transcription
    })
}

/// Severity for logging a rejected transcription response.
#[derive(Clone, Copy)]
enum RejectionLevel {
    /// Planned retry: keep the first rejection out of durable WARN logs.
    Debug,
    /// Final rejection or failed fallback.
    Warn,
}

/// Reads a rejected response status and bounded, sanitized body preview.
async fn read_rejection(response: reqwest::Response) -> (u16, String) {
    let code = response.status().as_u16();
    let body = read_error_preview(response).await;
    (code, body)
}

/// Logs a rejected response at the selected level.
fn log_rejection(code: u16, body: &str, format: &str, level: RejectionLevel) {
    match level {
        RejectionLevel::Debug => tracing::debug!(
            upload_format = format,
            body = %body,
            "Voice transcription HTTP {code}"
        ),
        RejectionLevel::Warn => tracing::warn!(
            upload_format = format,
            body = %body,
            "Voice transcription HTTP {code}"
        ),
    }
}

/// Reads at most [`ERROR_BODY_BYTES`] of an error response and returns its
/// bounded, sanitized preview.
async fn read_error_preview(mut response: reqwest::Response) -> String {
    let limit = usize::try_from(ERROR_BODY_BYTES).unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = limit.saturating_sub(bytes.len());
                let part = chunk.get(..remaining).unwrap_or(&chunk);
                bytes.extend_from_slice(part);
                if part.len() < chunk.len() {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    sanitize_error_body(&bytes)
}

/// Sanitizes a rejected response body for the WARN preview.
///
/// Valid JSON goes through the JSON sanitizer with full `[redacted]` masking so
/// sensitive fields cannot retain secret fragments, while non-JSON and
/// truncated bodies are omitted because raw `key: value` credentials could
/// bypass the text mask. The JSON sanitizer strips bidi and control characters
/// from decoded keys and strings before matching, and the preview is capped.
pub(crate) fn sanitize_error_body(bytes: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return "[non-JSON response body omitted]".to_owned();
    };
    let cleaned = sanitize_json_redacted(&value).to_string();
    cap_chars(&cleaned, ERROR_PREVIEW_CHARS)
}

/// Parses a successful transcription response.
///
/// # Errors
///
/// Returns `Transcription` when the body cannot be read or decoded as JSON, or
/// carries no non-empty `text`.
async fn parse_transcription(
    response: reqwest::Response,
) -> Result<(String, Option<Usage>), VoiceError> {
    let max_resp = u64::try_from(config().llm.max_response_bytes).unwrap_or(u64::MAX);
    let body = read_bounded_body(response, max_resp)
        .await
        .map_err(|error| {
            tracing::debug!(?error, "voice transcription body read failed");
            VoiceError::Transcription
        })?;
    let value: Value = serde_json::from_slice(&body).map_err(|error| {
        tracing::debug!(%error, "voice transcription response is not JSON");
        VoiceError::Transcription
    })?;
    let usage = Usage::from_response(&value);
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    (!text.is_empty())
        .then(|| (text.to_owned(), usage))
        .ok_or(VoiceError::Transcription)
}

/// Converts audio bytes to 16 kHz mono signed 16-bit PCM WAV within `max_bytes`.
pub(crate) async fn convert_to_wav(bytes: &[u8], format: &str, max_bytes: u64) -> Option<Vec<u8>> {
    let (input_path, output_path) = wav_temp_paths(format!(".{format}")).await?;
    write(&input_path, bytes).await.ok()?;
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(config().voice.timeout_secs))
        .unwrap_or_else(time::Instant::now);
    let mut process = spawn_wav_ffmpeg(&input_path, &output_path)?;
    if !wait_for_conversion(&mut process, &output_path, max_bytes, deadline).await {
        process.stop();
        drop(process.wait().await);
        tracing::debug!(upload_format = format, "voice WAV conversion aborted");
        return None;
    }
    read_wav(&output_path, max_bytes).await
}

/// Creates the input and output temporary paths for one conversion.
async fn wav_temp_paths(suffix: String) -> Option<(tempfile::TempPath, tempfile::TempPath)> {
    spawn_blocking(
        move || -> IoResult<(tempfile::TempPath, tempfile::TempPath)> {
            let input = tempfile::Builder::new()
                .prefix("voice-in-")
                .suffix(&suffix)
                .tempfile()?
                .into_temp_path();
            let output = tempfile::Builder::new()
                .prefix("voice-out-")
                .suffix(".wav")
                .tempfile()?
                .into_temp_path();
            Ok((input, output))
        },
    )
    .await
    .ok()?
    .ok()
}

/// Starts ffmpeg extracting the first audio stream into 16 kHz mono PCM WAV.
fn spawn_wav_ffmpeg(input_path: &Path, output_path: &Path) -> Option<DownloadProcess> {
    let mut cmd = Command::new("ffmpeg");
    let _: &mut Command = cmd
        .arg("-nostdin")
        .arg("-v")
        .arg("error")
        .arg("-y")
        .arg("-threads")
        .arg("1")
        .arg("-i")
        .arg(input_path)
        .arg("-map")
        .arg("0:a:0")
        .arg("-vn")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg(WAV_RATE_HZ)
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg("-f")
        .arg("wav")
        .arg(output_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().ok()?;
    DownloadProcess::new(child).ok()
}

/// Reads the finished WAV after confirming it is non-empty and within the cap.
async fn read_wav(output_path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let meta = metadata(output_path).await.ok()?;
    if meta.len() == 0 || meta.len() > max_bytes {
        tracing::debug!(
            bytes = meta.len(),
            max_bytes,
            "voice WAV conversion size rejected"
        );
        return None;
    }
    let wav = read(output_path).await.ok()?;
    (!wav.is_empty()).then_some(wav)
}

/// Waits for ffmpeg while enforcing the deadline and output size cap.
#[expect(
    clippy::integer_division_remainder_used,
    reason = "tokio::select! expansion uses modulo on an internal counter"
)]
async fn wait_for_conversion(
    process: &mut DownloadProcess,
    output_path: &Path,
    max_bytes: u64,
    deadline: time::Instant,
) -> bool {
    let started = time::Instant::now();
    let first_tick = started.checked_add(CONVERSION_SIZE_POLL).unwrap_or(started);
    let mut interval = time::interval_at(first_tick, CONVERSION_SIZE_POLL);
    loop {
        tokio::select! {
            result = process.wait() => return result.is_ok_and(|status| status.success()),
            () = time::sleep_until(deadline) => {
                tracing::debug!("voice WAV conversion timed out");
                return false;
            }
            _ = interval.tick() => {
                if let Ok(meta) = metadata(output_path).await
                    && meta.len() > max_bytes
                {
                    tracing::debug!(
                        bytes = meta.len(),
                        max_bytes,
                        "voice WAV conversion exceeded limit"
                    );
                    return false;
                }
            }
        }
    }
}

/// MIME type for the upload container `format`.
fn audio_mime(format: &str) -> &'static str {
    match format {
        "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "webm" => "audio/webm",
        _ => "application/octet-stream",
    }
}
