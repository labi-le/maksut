use crate::log_sanitize::cap_chars;
use crate::log_sanitize::json::sanitize_json_redacted;
use crate::retryable;
use crate::voice::{VOICE_CLIENT, VoiceError, read_bounded_body};
use crate::voice_stt_wav::{convert_to_wav_segments, estimated_wav_bytes, read_wav_segment};
use crate::*;
use bytes::Bytes;
use reqwest::multipart::{Form, Part};

/// Maximum rejected-response body bytes read for the diagnostic log field.
const ERROR_BODY_BYTES: u64 = 2048;
/// Character cap for the sanitized rejected-response preview.
const ERROR_PREVIEW_CHARS: usize = 500;

/// One transcription upload request handed to the single-shot retry plan.
#[derive(Clone, Copy)]
pub(crate) struct TranscriptionUpload<'upload> {
    /// Request payload; cloning refcounts the bytes.
    payload: &'upload Bytes,
    /// Upload container format.
    format: &'upload str,
    /// Transcription endpoint URL.
    endpoint: &'upload Url,
    /// Installed voice settings.
    settings: &'upload VoiceSettings,
    /// Gateway credential sent only on the matching HTTPS origin.
    api_key: Option<&'upload str>,
}

impl<'upload> TranscriptionUpload<'upload> {
    /// Builds one upload request description.
    pub(crate) const fn new(
        payload: &'upload Bytes,
        format: &'upload str,
        endpoint: &'upload Url,
        settings: &'upload VoiceSettings,
        api_key: Option<&'upload str>,
    ) -> Self {
        Self {
            payload,
            format,
            endpoint,
            settings,
            api_key,
        }
    }
}

/// Uploads one transcription request through the `retry.voice_stt` driver.
///
/// # Errors
///
/// Returns the stopped attempt failure when the deadline expires, the
/// multipart body is rejected, or the request fails at the transport level.
#[retryable(plan = VoiceStt, at_most_once)]
pub(crate) async fn upload_transcription(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    upload: TranscriptionUpload<'_>,
) -> Result<reqwest::Response, AttemptFailure<VoiceError>> {
    let _: time::Instant = deadline;
    let remaining = ctx.deadline.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop(
            VoiceError::Timeout,
            "voice transcription deadline",
        ));
    }
    match time::timeout(
        remaining,
        send_transcription(
            upload.payload.clone(),
            upload.format,
            upload.endpoint,
            upload.settings,
            upload.api_key,
        ),
    )
    .await
    {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(AttemptFailure::stop(error, "voice transcription upload")),
        Err(_) => Err(AttemptFailure::stop(
            VoiceError::Timeout,
            "voice transcription timeout",
        )),
    }
}

/// Sends `bytes` to the transcription endpoint and extracts text and usage.
///
/// Every upload request runs through the shared retry driver's strictly
/// single-shot `retry.voice_stt` plan. An HTTP 400 on a non-WAV upload makes
/// one WAV-conversion fallback: ffmpeg writes 16 kHz mono PCM WAV segments
/// sized to `voice.max_bytes`; each is posted once, empty segment transcripts
/// are skipped, and non-empty transcripts are joined up to
/// `voice.max_transcript_chars`, after which remaining segments are not
/// uploaded. An all-empty segment sequence fails as an empty transcript. The
/// `GigaAM` endpoint rejects Telegram's Ogg/Opus container and the gateway
/// caps request bodies, so converting once and splitting keeps ordinary
/// multi-minute voice notes under the upload limit without changing the
/// accepted format. The fallback changes the multipart payload after a
/// specific 400 rather than replaying a transient failure.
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
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(settings.timeout_secs))
        .unwrap_or_else(time::Instant::now);
    // `Bytes` keeps the original upload without copying it for the 400 retry;
    // a WAV upload moves straight into its multipart body.
    let payload = Bytes::from(bytes);
    let retry_bytes = if format == "wav" {
        None
    } else {
        Some(payload.clone())
    };
    let upload = TranscriptionUpload::new(&payload, format, &endpoint, settings, api_key);
    let first_response = upload_transcription(deadline, upload)
        .await
        .map_err(|failure| failure.error)?;
    if first_response.status().is_success() {
        return parse_transcription(first_response).await;
    }
    let (code, body) = read_rejection(first_response).await;
    let retry_planned = code == 400 && retry_bytes.is_some();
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
    // One estimated segment of headroom tolerates Telegram's rounded duration
    // while still bounding the converted output for a lying duration value.
    let conversion_cap = estimated_wav_bytes(duration_secs).saturating_add(settings.max_bytes);
    let Some(segments) =
        convert_to_wav_segments(&original, format, settings.max_bytes, conversion_cap).await
    else {
        log_rejection(code, &body, format, RejectionLevel::Warn);
        tracing::warn!(
            upload_format = format,
            "Voice transcription WAV conversion failed"
        );
        return Err(VoiceError::Transcription);
    };
    let max_chars = settings.max_transcript_chars;
    let mut transcript = String::with_capacity(max_chars);
    let mut transcript_chars = 0_usize;
    let mut usage = None;
    for path in segments.paths() {
        let Some(segment) = read_wav_segment(path, settings.max_bytes).await else {
            log_rejection(code, &body, format, RejectionLevel::Warn);
            tracing::warn!(
                upload_format = format,
                "Voice transcription WAV segment unreadable"
            );
            return Err(VoiceError::Transcription);
        };
        let segment_payload = Bytes::from(segment);
        let segment_upload =
            TranscriptionUpload::new(&segment_payload, "wav", &endpoint, settings, api_key);
        let retry_response = match upload_transcription(deadline, segment_upload).await {
            Ok(response) => response,
            Err(failure) => {
                log_rejection(code, &body, format, RejectionLevel::Warn);
                return Err(failure.error);
            }
        };
        if retry_response.status().is_success() {
            let (text, segment_usage) = read_transcription(retry_response).await?;
            append_transcript(&mut transcript, &mut transcript_chars, &text, max_chars);
            usage = merge_usage(usage, segment_usage);
            if transcript_chars >= max_chars {
                break;
            }
            continue;
        }
        let (retry_code, retry_body) = read_rejection(retry_response).await;
        log_rejection(code, &body, format, RejectionLevel::Warn);
        log_rejection(retry_code, &retry_body, "wav", RejectionLevel::Warn);
        return Err(VoiceError::Transcription);
    }
    if transcript.is_empty() {
        return Err(VoiceError::Transcription);
    }
    Ok((transcript, usage))
}

/// Appends one segment transcript with a separating space, capped at `max_chars`.
fn append_transcript(
    transcript: &mut String,
    used_chars: &mut usize,
    text: &str,
    max_chars: usize,
) {
    if text.is_empty() {
        return;
    }
    if !transcript.is_empty() && *used_chars < max_chars {
        transcript.push(' ');
        *used_chars = (*used_chars).saturating_add(1);
    }
    let remaining = max_chars.saturating_sub(*used_chars);
    for ch in text.chars().take(remaining) {
        transcript.push(ch);
        *used_chars = (*used_chars).saturating_add(1);
    }
}

/// Adds one segment's reported usage into the running total.
const fn merge_usage(total: Option<Usage>, next: Option<Usage>) -> Option<Usage> {
    match (total, next) {
        (Some(left), Some(right)) => Some(Usage {
            input_tokens: left.input_tokens.saturating_add(right.input_tokens),
            output_tokens: left.output_tokens.saturating_add(right.output_tokens),
            cached_tokens: left.cached_tokens.saturating_add(right.cached_tokens),
            reasoning_tokens: left.reasoning_tokens.saturating_add(right.reasoning_tokens),
        }),
        (Some(usage), None) | (None, Some(usage)) => Some(usage),
        (None, None) => None,
    }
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

/// Reads a successful transcription response, allowing an empty `text`.
///
/// # Errors
///
/// Returns `Transcription` when the body cannot be read or decoded as JSON.
async fn read_transcription(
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
    Ok((text.to_owned(), usage))
}

/// Reads a successful transcription response and requires non-empty `text`.
///
/// # Errors
///
/// Returns `Transcription` when the body cannot be read or decoded as JSON, or
/// carries no non-empty `text`.
async fn parse_transcription(
    response: reqwest::Response,
) -> Result<(String, Option<Usage>), VoiceError> {
    let (text, usage) = read_transcription(response).await?;
    if text.is_empty() {
        return Err(VoiceError::Transcription);
    }
    Ok((text, usage))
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
