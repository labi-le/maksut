use crate::garage::GarageClient;
use crate::*;
use core::error::Error;
use core::fmt::{self, Display};
use std::sync::LazyLock;
use teloxide::types::PhotoSize;

/// One attachment chosen for storage. Only message metadata is read here, so the
/// dispatch path pays no network cost for the decision.
pub(crate) struct MediaCandidate {
    /// Chat the message belongs to.
    pub chat_id: i64,
    /// Source message id.
    pub message_id: i64,
    /// Media kind label.
    pub kind: &'static str,
    /// Telegram file to download.
    pub file_id: FileId,
    /// Stable file identity across bots.
    pub file_unique_id: String,
    /// MIME type stored with the blob.
    pub content_type: String,
    /// Optional thumbnail for descriptions.
    pub thumb_file_id: Option<FileId>,
    /// Whether the chat is a group.
    pub is_group: bool,
}

/// Returns a thumbnail id when the thumbnail fits the storage bounds.
fn thumb_id(thumb: Option<&PhotoSize>, settings: &GarageSettings) -> Option<FileId> {
    thumb
        .filter(|size| fits_size(size.file.size, settings))
        .map(|size| size.file.id.clone())
}

/// Bounds concurrent garage uploads.
static INGEST_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(config().garage.concurrency));

/// File fields of one candidate media item.
type CandidateParts = (FileId, String, &'static str, String, Option<FileId>);

/// Picks the attachment of a message that fits the storage bounds.
pub(crate) fn candidate(message: &Message, settings: &GarageSettings) -> Option<MediaCandidate> {
    let (file_id, file_unique_id, kind, content_type, thumb_file_id) = if message.photo().is_some()
    {
        photo_parts(message, settings)?
    } else if message.video().is_some() {
        video_parts(message, settings)?
    } else if message.animation().is_some() {
        animation_parts(message, settings)?
    } else if message.document().is_some() {
        document_parts(message, settings)?
    } else if message.audio().is_some() {
        audio_parts(message, settings)?
    } else if message.voice().is_some() {
        voice_parts(message, settings)?
    } else if message.sticker().is_some() {
        sticker_parts(message, settings)?
    } else {
        video_note_parts(message, settings)?
    };
    Some(MediaCandidate {
        chat_id: message.chat.id.0,
        message_id: i64::from(message.id.0),
        kind,
        file_id,
        file_unique_id,
        content_type,
        thumb_file_id,
        is_group: message.chat.is_group() || message.chat.is_supergroup(),
    })
}

/// Candidate parts for a photo message, using its largest size.
fn photo_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let photo = message.photo()?;
    let best = photo
        .iter()
        .max_by_key(|size| u64::from(size.width).saturating_mul(u64::from(size.height)))?;
    if !fits_size(best.file.size, settings) {
        return None;
    }
    Some((
        best.file.id.clone(),
        best.file.unique_id.0.clone(),
        "photo",
        "image/jpeg".to_owned(),
        None,
    ))
}

/// Candidate parts for a video message.
fn video_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let video = message.video()?;
    if !fits_size(video.file.size, settings) || !fits_duration(video.duration.seconds(), settings) {
        return None;
    }
    Some((
        video.file.id.clone(),
        video.file.unique_id.0.clone(),
        "video",
        mime_or(video.mime_type.as_ref(), "video/mp4"),
        thumb_id(video.thumbnail.as_ref(), settings),
    ))
}

/// Candidate parts for an animation message.
fn animation_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let animation = message.animation()?;
    if !fits_size(animation.file.size, settings)
        || !fits_duration(animation.duration.seconds(), settings)
    {
        return None;
    }
    Some((
        animation.file.id.clone(),
        animation.file.unique_id.0.clone(),
        "animation",
        mime_or(animation.mime_type.as_ref(), "video/mp4"),
        thumb_id(animation.thumbnail.as_ref(), settings),
    ))
}

/// Candidate parts for a document message.
fn document_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let document = message.document()?;
    if !fits_size(document.file.size, settings) {
        return None;
    }
    Some((
        document.file.id.clone(),
        document.file.unique_id.0.clone(),
        "document",
        mime_or(document.mime_type.as_ref(), "application/octet-stream"),
        None,
    ))
}

/// Candidate parts for an audio message.
fn audio_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let audio = message.audio()?;
    if !fits_size(audio.file.size, settings) {
        return None;
    }
    Some((
        audio.file.id.clone(),
        audio.file.unique_id.0.clone(),
        "audio",
        mime_or(audio.mime_type.as_ref(), "audio/mpeg"),
        None,
    ))
}

/// Candidate parts for a voice message.
fn voice_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let voice = message.voice()?;
    if !fits_size(voice.file.size, settings) {
        return None;
    }
    Some((
        voice.file.id.clone(),
        voice.file.unique_id.0.clone(),
        "voice",
        mime_or(voice.mime_type.as_ref(), "audio/ogg"),
        None,
    ))
}

/// Candidate parts for a sticker.
fn sticker_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let sticker = message.sticker()?;
    if !sticker.is_animated() && !sticker.is_video() {
        if !fits_size(sticker.file.size, settings) {
            return None;
        }
        return Some((
            sticker.file.id.clone(),
            sticker.file.unique_id.0.clone(),
            "sticker",
            "image/webp".to_owned(),
            None,
        ));
    }
    if let Some(thumb) = sticker
        .thumbnail
        .as_ref()
        .filter(|thumb| fits_size(thumb.file.size, settings))
    {
        return Some((
            thumb.file.id.clone(),
            thumb.file.unique_id.0.clone(),
            "sticker",
            "image/jpeg".to_owned(),
            None,
        ));
    }
    if !fits_size(sticker.file.size, settings) {
        return None;
    }
    let content_type = if sticker.is_video() {
        "video/webm"
    } else {
        "application/x-tgsticker"
    };
    Some((
        sticker.file.id.clone(),
        sticker.file.unique_id.0.clone(),
        "sticker",
        content_type.to_owned(),
        None,
    ))
}

/// Candidate parts for a video note message.
fn video_note_parts(message: &Message, settings: &GarageSettings) -> Option<CandidateParts> {
    let note = message.video_note()?;
    if !fits_size(note.file.size, settings) {
        return None;
    }
    Some((
        note.file.id.clone(),
        note.file.unique_id.0.clone(),
        "video_note",
        "video/mp4".to_owned(),
        thumb_id(note.thumbnail.as_ref(), settings),
    ))
}

/// Whether a file size fits the storage cap.
fn fits_size(size: u32, settings: &GarageSettings) -> bool {
    size != 0 && u64::from(size) <= settings.max_bytes
}

/// Whether a video duration fits the storage cap.
fn fits_duration(seconds: u32, settings: &GarageSettings) -> bool {
    u64::from(seconds) <= settings.max_video_secs
}

/// Returns the declared MIME type or the fallback.
fn mime_or<M>(mime: Option<&M>, fallback: &str) -> String
where
    M: AsRef<str>,
{
    mime.map_or_else(|| fallback.to_owned(), |value| value.as_ref().to_owned())
}

/// Whether a message may be stored in the object store.
pub(crate) const fn ingest_allowed(garage_enabled: bool, flags: i64) -> bool {
    garage_enabled && flags & (FLAG_SECRET | FLAG_INJECTION) == 0
}

/// Starts storage for one message without delaying its reply.
pub(crate) fn spawn(bot: &Bot, cfg: &Arc<Settings>, message: &Message, flags: i64) {
    if !ingest_allowed(cfg.garage.is_some(), flags) {
        return;
    }
    let Some(chosen) = candidate(message, &config().garage) else {
        return;
    };
    let bot_clone = bot.clone();
    let cfg_clone = Arc::clone(cfg);
    let usage_site = message.from.as_ref().map(|sender| UsageSite {
        chat_id: message.chat.id,
        user_id: sender.id,
        author_name: display_author_name(sender),
    });
    drop(tokio::spawn(async move {
        ingest(bot_clone, cfg_clone, chosen, usage_site).await;
    }));
}

/// Stores one selected attachment and describes it when possible.
async fn ingest(
    bot: Bot,
    cfg: Arc<Settings>,
    candidate: MediaCandidate,
    usage_site: Option<UsageSite>,
) {
    let Some(client) = cfg.garage.as_deref() else {
        return;
    };
    let Ok(_permit) = INGEST_SEMAPHORE.acquire().await else {
        return;
    };
    if candidate.is_group
        && !group_enabled(&cfg.database, ChatId(candidate.chat_id))
            .await
            .is_ok_and(|enabled| enabled)
    {
        return;
    }
    let max_bytes = config().garage.max_bytes;
    let Some(bytes) = download_raw_file(&bot, &candidate.file_id, max_bytes).await else {
        tracing::warn!(
            stage = "download",
            kind = candidate.kind,
            "chat media ingest skipped"
        );
        return;
    };
    let (storage_key, remaining_bytes) =
        match persist(&cfg.database, client, &candidate, bytes).await {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!(
                    stage = error.stage(),
                    kind = candidate.kind,
                    "chat media ingest failed"
                );
                return;
            }
        };
    if let Some(chat) = cfg.chat.as_ref() {
        let vlm_pair = match remaining_bytes {
            Some(image_bytes) => Some((image_bytes, candidate.content_type.as_str())),
            None => match candidate.thumb_file_id.as_ref() {
                Some(thumb_id) => download_raw_file(&bot, thumb_id, config().chat.image_max_bytes)
                    .await
                    .map(|thumb_bytes| (thumb_bytes, "image/jpeg")),
                None => None,
            },
        };
        if let Some((image_bytes, mime)) = vlm_pair {
            let _: bool = media_describe::ensure_described(
                chat,
                &cfg.database,
                &storage_key,
                mime,
                &image_bytes,
                usage_site.as_ref(),
            )
            .await;
        }
    }
}

/// Stores one downloaded blob and its message binding.
///
/// # Errors
///
/// Fails when the blob upload or a database write fails.
pub(crate) async fn persist(
    pool: &SqlitePool,
    client: &GarageClient,
    candidate: &MediaCandidate,
    bytes: Vec<u8>,
) -> Result<(String, Option<Vec<u8>>), IngestError> {
    let now = unix_now();
    let storage_key = sha256_hex(&bytes);
    let stored_bytes = i64::try_from(bytes.len())
        .map_err(|error| IngestError::Store(format!("размер блоба не влезает в i64: {error}")))?;
    let describable =
        media_describe::is_describable_image(candidate.kind, &candidate.content_type, bytes.len());
    let known = media_store::blob_known(pool, &storage_key)
        .await
        .map_err(|error| IngestError::Store(format!("проверка блоба: {error}")))?;
    let remaining = if known {
        describable.then_some(bytes)
    } else {
        let vlm_copy = describable.then(|| bytes.clone());
        client
            .put(&storage_key, bytes, &candidate.content_type)
            .await
            .map_err(|error| IngestError::Upload(format!("загрузка блоба: {error:?}")))?;
        media_store::insert_blob(
            pool,
            &media_store::BlobRecord {
                sha256: &storage_key,
                kind: candidate.kind,
                bytes: stored_bytes,
                created_at: now,
                mime: candidate.content_type.as_str(),
            },
        )
        .await
        .map_err(|error| IngestError::Store(format!("запись блоба: {error}")))?;
        vlm_copy
    };
    media_store::insert_binding(
        pool,
        &media_store::MediaBinding {
            chat_id: candidate.chat_id,
            message_id: candidate.message_id,
            kind: candidate.kind,
            file_unique_id: &candidate.file_unique_id,
            file_id: candidate.file_id.0.as_str(),
            storage_key: &storage_key,
        },
        now,
    )
    .await
    .map_err(|error| IngestError::Store(format!("запись привязки: {error}")))?;
    Ok((storage_key, remaining))
}

/// Failure categories only: raw storage errors stay out of logs and chat, the
/// same way download stderr does.
#[derive(Debug)]
pub(crate) enum IngestError {
    /// A database read or write failed.
    Store(String),
    /// The blob upload failed.
    Upload(String),
}

impl Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(detail) => write!(f, "store: {detail}"),
            Self::Upload(detail) => write!(f, "upload: {detail}"),
        }
    }
}

impl Error for IngestError {}

impl IngestError {
    /// Short stage label for logs.
    const fn stage(&self) -> &'static str {
        match self {
            Self::Store(_) => "store",
            Self::Upload(_) => "upload",
        }
    }
}

/// Returns the lowercase hex SHA-256 of the bytes.
fn sha256_hex(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(bytes);
    let mut key = String::with_capacity(64);
    for byte in digest {
        let _written: fmt::Result = write!(key, "{byte:02x}");
    }
    key
}
