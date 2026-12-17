use crate::retryable;
use crate::telegram_file_retry::{
    TelegramFileFault, http_status, teloxide_fault, timeout, transport,
};
use crate::*;
use core::fmt;
use reqwest::multipart::{Form, Part};
use std::sync::LazyLock;
use teloxide::types::Audio;

/// Substituted when a voice or audio attachment cannot be downloaded or transcribed.
pub(crate) const UNRECOGNISED: &str = "[не удалось распознать голосовое]";

/// A voice note, audio file, or video attachment whose speech can be sent to
/// the transcription model.
#[derive(Clone, Debug)]
pub(crate) struct VoiceAttachment {
    /// Telegram file to download.
    pub file_id: FileId,
    /// Duration reported by Telegram, used for the prompt label and the limit.
    pub duration_secs: u32,
    /// Container name used for the uploaded filename and MIME type: ogg, mp3,
    /// wav, flac, m4a, webm.
    pub format: &'static str,
    /// Human label for the prompt block, such as `голосовое`.
    pub label: &'static str,
    /// Set only for a replied attachment, so the block never attributes the
    /// quoted speech to the person quoting it.
    pub author: Option<String>,
}
/// The attachment chosen for this message plus where it came from.
pub(crate) struct VoiceCandidate {
    /// Attachment that will be downloaded.
    pub attachment: VoiceAttachment,
    /// Whether the attachment belongs to a replied message.
    pub from_reply: bool,
}

/// Why a voice attachment could not be transcribed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum VoiceError {
    /// Voice transcription is disabled or unconfigured.
    Disabled,
    /// The attachment exceeds the configured duration.
    TooLong,
    /// Download or transcription exceeded the voice timeout.
    Timeout,
    /// The attachment could not be downloaded.
    Download,
    /// The provider rejected the request or returned no transcript.
    Transcription,
}

impl fmt::Display for VoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Disabled => "disabled",
            Self::TooLong => "too_long",
            Self::Timeout => "timeout",
            Self::Download => "download",
            Self::Transcription => "transcription",
        })
    }
}

/// Bounds concurrent voice downloads and transcriptions; both share one permit.
static VOICE_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(config().voice.concurrency));

/// One client for attachment download and transcription; both are bounded by
/// `voice.timeout_secs` instead of the longer model timeout.
static VOICE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let cfg = config();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(cfg.telegram.connect_timeout_secs))
        .timeout(Duration::from_secs(cfg.voice.timeout_secs))
        .redirect(Policy::none())
        .pool_idle_timeout(Duration::from_secs(cfg.telegram.pool_idle_timeout_secs))
        .tcp_keepalive(Duration::from_secs(cfg.telegram.tcp_keepalive_secs))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

/// Whether a voice endpoint can receive the chat gateway credential.
pub(crate) fn voice_uses_chat_origin(chat_base_url: &Url, voice_base_url: &Url) -> bool {
    chat_base_url.scheme() == "https"
        && voice_base_url.scheme() == "https"
        && chat_base_url.origin() == voice_base_url.origin()
}

/// Whether voice transcription is enabled and has a model.
pub(crate) fn enabled() -> bool {
    let voice = &config().voice;
    voice.enabled && !voice.model.trim().is_empty()
}
/// The current message's voice note, audio, or addressed video, else the
/// attachment it replies to. Audio with an unknown container is skipped.
pub(crate) fn candidate(message: &Message) -> Option<VoiceCandidate> {
    if let Some(attachment) = attachment(message) {
        return Some(VoiceCandidate {
            attachment,
            from_reply: false,
        });
    }
    let reply = message.reply_to_message()?;
    let mut attachment = reply_attachment(reply, message)?;
    attachment.author = reply.from.as_ref().map(display_author_name);
    Some(VoiceCandidate {
        attachment,
        from_reply: true,
    })
}

/// Whether `size` fits under `voice.max_bytes`.
fn fits_voice_limit(size: u32) -> bool {
    u64::from(size) <= config().voice.max_bytes
}

/// Builds an attachment from a Telegram file descriptor.
fn new_att(id: &FileId, secs: u32, format: &'static str, label: &'static str) -> VoiceAttachment {
    VoiceAttachment {
        file_id: id.clone(),
        duration_secs: secs,
        format,
        label,
        author: None,
    }
}

/// Text or caption of `message`, trimmed.
fn msg_text(message: &Message) -> &str {
    message
        .text()
        .or_else(|| message.caption())
        .unwrap_or("")
        .trim()
}

/// The attachment a replied message carries, when it is usable in this context.
fn reply_attachment(reply: &Message, parent: &Message) -> Option<VoiceAttachment> {
    if let Some(att) = attachment(reply) {
        return Some(att);
    }
    let video = reply
        .video()
        .filter(|video| !msg_text(parent).is_empty() && fits_voice_limit(video.file.size))?;
    Some(new_att(
        &video.file.id,
        video.duration.seconds(),
        "m4a",
        "видео",
    ))
}

/// The message's own voice note, audio, video note, or addressed video.
fn attachment(message: &Message) -> Option<VoiceAttachment> {
    if let Some(voice) = message.voice() {
        let secs = voice.duration.seconds();
        return Some(new_att(&voice.file.id, secs, "ogg", "голосовое"));
    }
    if let Some(audio) = message.audio() {
        let (secs, fmt) = (audio.duration.seconds(), audio_format(audio)?);
        return Some(new_att(&audio.file.id, secs, fmt, "аудио"));
    }
    if let Some(note) = message
        .video_note()
        .filter(|note| fits_voice_limit(note.file.size))
    {
        let secs = note.duration.seconds();
        return Some(new_att(&note.file.id, secs, "m4a", "видеокружок"));
    }
    let video = message
        .video()
        .filter(|video| fits_voice_limit(video.file.size))?;
    let text = msg_text(message);
    (!text.is_empty() && first_link(text).is_none())
        .then(|| new_att(&video.file.id, video.duration.seconds(), "m4a", "видео"))
}
/// Container format implied by `audio`'s filename or MIME type.
fn audio_format(audio: &Audio) -> Option<&'static str> {
    if let Some(name) = audio.file_name.as_deref() {
        let extension = name.rsplit('.').next().unwrap_or_default();
        if let Some(format) = known_format(extension) {
            return Some(format);
        }
    }
    let mime = audio.mime_type.as_ref()?.to_string();
    let essence = mime.split(';').next().unwrap_or_default().trim();
    match essence {
        "audio/ogg" | "audio/opus" | "audio/x-ogg" => Some("ogg"),
        "audio/mpeg" | "audio/mp3" | "audio/mpeg3" => Some("mp3"),
        "audio/wav" | "audio/wave" | "audio/x-wav" => Some("wav"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac" => Some("m4a"),
        "audio/webm" => Some("webm"),
        _ => None,
    }
}

/// Normalizes a known file extension to its container name.
fn known_format(ext: &str) -> Option<&'static str> {
    match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "ogg" | "oga" | "opus" => Some("ogg"),
        "mp3" | "mpga" | "mpeg" => Some("mp3"),
        "wav" | "wave" => Some("wav"),
        "flac" => Some("flac"),
        "m4a" | "mp4" | "aac" => Some("m4a"),
        "webm" => Some("webm"),
        _ => None,
    }
}

/// Downloads the attachment, transcribes it, and returns the prompt block with
/// its duration, the untrusted-input label, and the provider-reported usage.
///
/// # Errors
///
/// Returns [`VoiceError::Disabled`] when transcription is off, `TooLong` above
/// the duration limit, `Timeout` when the shared deadline expires, `Download`
/// when the file cannot be fetched, and `Transcription` when the provider fails.
pub(crate) async fn transcribe(
    bot: &Bot,
    attachment: &VoiceAttachment,
    base_url: &Url,
    api_key: Option<&str>,
) -> Result<(String, Option<Usage>), VoiceError> {
    let settings = &config().voice;
    if !enabled() {
        return Err(VoiceError::Disabled);
    }
    if u64::from(attachment.duration_secs) > settings.max_duration_secs {
        return Err(VoiceError::TooLong);
    }
    // `bot.get_file` uses the Telegram client's much longer timeout, so only
    // this outer deadline bounds the whole acquire + download + STT chain.
    let bounded = async {
        let _permit = VOICE_SEMAPHORE.acquire().await.map_err(|error| {
            tracing::debug!(%error, "voice semaphore closed");
            VoiceError::Download
        })?;
        let bytes = download(bot, attachment).await?;
        transcribe_bytes(bytes, attachment.format, base_url, api_key).await
    };
    let (transcript, usage) = time::timeout(Duration::from_secs(settings.timeout_secs), bounded)
        .await
        .map_err(|error| {
            tracing::warn!(
                "Voice transcription exceeded {}s: {error}",
                settings.timeout_secs
            );
            VoiceError::Timeout
        })??;
    Ok((format_block(attachment, &transcript), usage))
}

/// Formats the prompt block that carries the transcript and its label.
pub(crate) fn format_block(att: &VoiceAttachment, transcript: &str) -> String {
    let max = config().voice.max_transcript_chars;
    let (label, secs) = (att.label, att.duration_secs);
    let head = att.author.as_deref().map_or_else(
        || format!("[{label} {secs}с]: "),
        |author| format!("[{label} {secs}с, {author}]: "),
    );
    format!("{head}{}", truncate_chars(transcript, max))
}

/// The transcript block plus whether it quotes a replied message rather than
/// the sender's own attachment.
pub(crate) struct VoiceBlock {
    /// Transcript text to append to the turn.
    pub text: String,
    /// Whether the transcript belongs to a replied message.
    pub from_reply: bool,
}

/// Cheap predicate for `handle_message`'s early return.
pub(crate) fn pending(message: &Message) -> bool {
    enabled() && candidate(message).is_some()
}

/// Transcribes the message's own attachment, or the one it replies to, when
/// the turn may reach the model.
///
/// Ignored senders, non-owner private chats and disabled groups never pay for
/// a download or an STT call.
pub(crate) async fn transcription(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    owner: bool,
    sender_ignored: bool,
    reply_ignored: bool,
) -> Option<VoiceBlock> {
    let candidate = candidate(message)?;
    if !enabled()
        || sender_ignored
        || (!owner && message.chat.is_private())
        || (candidate.from_reply && reply_ignored)
    {
        return None;
    }
    let typed = msg_text(message);
    if matches!(candidate.attachment.label, "видео" | "видеокружок")
        && !message.chat.is_private()
        && addressing::address_kind(message, typed, &cfg.bot_username)
            == addressing::AddressKind::None
        && (!candidate.from_reply || !cfg.chat.as_ref()?.followup_active(message.chat.id).await)
    {
        return None;
    }
    if !message.chat.is_private()
        && !group_enabled(&cfg.database, message.chat.id)
            .await
            .is_ok_and(|enabled| enabled)
    {
        return None;
    }
    let api_key = cfg
        .chat
        .as_ref()
        .filter(|chat| voice_uses_chat_origin(&chat.base_url, &cfg.voice_base_url))
        .map(|chat| chat.api_key.as_str());
    let (text, usage) =
        match transcribe(bot, &candidate.attachment, &cfg.voice_base_url, api_key).await {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!("Voice transcription failed: {error}");
                if matches!(candidate.attachment.label, "видео" | "видеокружок") {
                    return None;
                }
                (UNRECOGNISED.to_owned(), None)
            }
        };
    if let Some(sender) = message.from.as_ref() {
        let site = UsageSite {
            chat_id: message.chat.id,
            user_id: sender.id,
            author_name: display_author_name(sender),
        };
        site.record(&cfg.database, &config().voice.model, KIND_VOICE_STT, usage)
            .await;
    }
    Some(VoiceBlock {
        text,
        from_reply: candidate.from_reply,
    })
}

/// A transcribed turn: the text to append plus whether it quotes someone
/// else, which decides if injection markers may be blamed on this sender.
pub(crate) struct VoiceTurn {
    /// Text to send, or `None` when nothing was transcribed.
    pub text: Option<String>,
    /// Whether the transcript quotes a replied message.
    pub quoted: bool,
}

/// Prepares the turn text: the sender's own transcript, or the quoted one,
/// appended to whatever they typed.
pub(crate) async fn turn(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    typed: &str,
    owner: bool,
    sender_ignored: bool,
    reply_ignored: bool,
) -> VoiceTurn {
    let block = transcription(bot, message, cfg, owner, sender_ignored, reply_ignored).await;
    let quoted = block
        .as_ref()
        .is_some_and(|voice_block| voice_block.from_reply);
    VoiceTurn {
        text: append_transcript(typed, block),
        quoted,
    }
}

/// Original typed text plus the transcript, typed text first.
pub(crate) fn append_transcript(text: &str, block: Option<VoiceBlock>) -> Option<String> {
    let voice_block = block?;
    Some(if text.trim().is_empty() {
        voice_block.text
    } else {
        format!("{text}\n{}", voice_block.text)
    })
}

/// First `max` characters of `text`.
fn truncate_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((index, _)) => text.get(..index).unwrap_or(text),
        None => text,
    }
}

/// Why a bounded body read failed.
#[derive(Debug)]
enum BodyReadError {
    /// The body exceeded the configured maximum.
    TooLarge,
    /// Reading the body failed at the transport level.
    Transport,
}

/// Downloads the attachment under the Telegram-file retry plan.
///
/// # Errors
///
/// Returns `Download` when every retry fails.
async fn download(bot: &Bot, attachment: &VoiceAttachment) -> Result<Vec<u8>, VoiceError> {
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(60))
        .unwrap_or_else(time::Instant::now);
    voice_once(deadline, bot, attachment)
        .await
        .map_err(|error| {
            tracing::warn!(error = ?error, "Voice download failed");
            VoiceError::Download
        })
}

#[retryable(plan = TelegramFile, at_least_once)]
async fn voice_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    bot: &Bot,
    attachment: &VoiceAttachment,
) -> Result<Vec<u8>, AttemptFailure<TelegramFileFault>> {
    let _: time::Instant = deadline;
    let policy = &config().retry.telegram_file;
    let remaining = ctx.deadline.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop(
            TelegramFileFault::Permanent,
            "deadline",
        ));
    }
    match time::timeout(remaining, download_once(bot, attachment, policy)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(TelegramFileFault::Transient)) => Err(AttemptFailure::retry(
            TelegramFileFault::Transient,
            "transient",
        )),
        Ok(Err(TelegramFileFault::Permanent)) => Err(AttemptFailure::stop(
            TelegramFileFault::Permanent,
            "permanent",
        )),
        Err(_) => Err(timeout(policy)),
    }
}

/// One download attempt classified for the retry driver.
///
/// # Errors
///
/// Returns a permanent fault for an unusable file or URL and an empty or
/// oversized body, and a policy-classified fault for HTTP or transport failures.
async fn download_once(
    bot: &Bot,
    attachment: &VoiceAttachment,
    policy: &RetryPolicy,
) -> Result<Vec<u8>, TelegramFileFault> {
    let file = bot
        .get_file(attachment.file_id.clone())
        .await
        .map_err(|err| teloxide_fault(policy, &err))?;
    let url = bot
        .api_url()
        .join(&format!("file/bot{}/{}", bot.token(), file.path))
        .map_err(|error| {
            tracing::debug!(%error, "voice file url is unusable");
            TelegramFileFault::Permanent
        })?;
    let response = VOICE_CLIENT.get(url).send().await.map_err(|error| {
        tracing::debug!(%error, "voice download request failed");
        transport(policy)
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(http_status(policy, status.as_u16()));
    }
    let bytes = read_bounded_body(response, config().voice.max_bytes)
        .await
        .map_err(|error| match error {
            BodyReadError::TooLarge => TelegramFileFault::Permanent,
            BodyReadError::Transport => transport(policy),
        })?;
    (!bytes.is_empty())
        .then_some(bytes)
        .ok_or(TelegramFileFault::Permanent)
}

/// Reads `response` up to `max_bytes`.
///
/// # Errors
///
/// Returns `TooLarge` when the declared or streamed length exceeds the limit,
/// and `Transport` when a chunk read fails.
async fn read_bounded_body(
    mut response: reqwest::Response,
    max_bytes: u64,
) -> Result<Vec<u8>, BodyReadError> {
    if response.content_length().is_some_and(|len| len > max_bytes) {
        return Err(BodyReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        tracing::debug!(%error, "voice body chunk read failed");
        BodyReadError::Transport
    })? {
        let next_len = u64::try_from(bytes.len().saturating_add(chunk.len())).unwrap_or(u64::MAX);
        if next_len > max_bytes {
            return Err(BodyReadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Sends `bytes` to the transcription endpoint and extracts text and usage.
///
/// # Errors
///
/// Returns `Transcription` for an invalid MIME type, transport or HTTP failure,
/// an unreadable body, or an empty transcript.
pub(crate) async fn transcribe_bytes(
    bytes: Vec<u8>,
    format: &str,
    base_url: &Url,
    api_key: Option<&str>,
) -> Result<(String, Option<Usage>), VoiceError> {
    let mut endpoint = base_url.clone();
    endpoint.set_path(&format!(
        "{}/audio/transcriptions",
        endpoint.path().trim_end_matches('/')
    ));
    let settings = &config().voice;
    let file = Part::bytes(bytes)
        .file_name(format!("voice.{format}"))
        .mime_str(audio_mime(format))
        .map_err(|error| {
            tracing::debug!(%error, "voice transcription mime type rejected");
            VoiceError::Transcription
        })?;
    let form = Form::new()
        .text("model", settings.model.clone())
        .part("file", file);
    let mut request = VOICE_CLIENT.post(endpoint).multipart(form);
    if let Some(gateway_key) = api_key {
        request = request.bearer_auth(gateway_key);
    }
    let response = request.send().await.map_err(|error| {
        tracing::debug!(%error, "voice transcription request failed");
        VoiceError::Transcription
    })?;
    let code = response.status().as_u16();
    if !response.status().is_success() {
        tracing::warn!("Voice transcription HTTP {code}");
        return Err(VoiceError::Transcription);
    }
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

/// Accepts a plain string or the content-part array multimodal gateways return.
pub(crate) fn transcript_from_response(value: &Value) -> Option<String> {
    let content = value.pointer("/choices/0/message/content")?;
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let text: String = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ");
            (!text.trim().is_empty()).then_some(text)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => None,
    }
}
