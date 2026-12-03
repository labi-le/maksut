use crate::garage::GarageClient;
use crate::*;
use core::error::Error;
use core::fmt::{self, Display};
use std::sync::LazyLock;
use teloxide::types::PhotoSize;

/// One attachment chosen for storage. Only message metadata is read here, so the
/// dispatch path pays no network cost for the decision.
pub(crate) struct MediaCandidate {
    pub(crate) chat_id: i64,
    pub(crate) message_id: i64,
    pub(crate) kind: &'static str,
    pub(crate) file_id: FileId,
    pub(crate) file_unique_id: String,
    pub(crate) content_type: String,
    pub(crate) thumb_file_id: Option<FileId>,
    pub(crate) is_group: bool,
}

fn thumb_id(thumb: Option<&PhotoSize>, settings: &GarageSettings) -> Option<FileId> {
    thumb
        .filter(|t| fits_size(t.file.size, settings))
        .map(|t| t.file.id.clone())
}

static INGEST_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(config().garage.concurrency));

/// Picks the attachment of a message that fits the storage bounds. Messages with
/// several photo sizes store the largest one; animations and videos are gated by
/// duration before any download happens.
pub(crate) fn candidate(message: &Message, settings: &GarageSettings) -> Option<MediaCandidate> {
    let (file_id, file_unique_id, kind, content_type, thumb_file_id) =
        if let Some(photo) = message.photo() {
            let best = photo
                .iter()
                .max_by_key(|size| u64::from(size.width) * u64::from(size.height))?;
            if !fits_size(best.file.size, settings) {
                return None;
            }
            (
                best.file.id.clone(),
                best.file.unique_id.0.clone(),
                "photo",
                "image/jpeg".to_owned(),
                None,
            )
        } else if let Some(video) = message.video() {
            if !fits_size(video.file.size, settings)
                || !fits_duration(video.duration.seconds(), settings)
            {
                return None;
            }
            (
                video.file.id.clone(),
                video.file.unique_id.0.clone(),
                "video",
                mime_or(video.mime_type.as_ref(), "video/mp4"),
                thumb_id(video.thumbnail.as_ref(), settings),
            )
        } else if let Some(animation) = message.animation() {
            if !fits_size(animation.file.size, settings)
                || !fits_duration(animation.duration.seconds(), settings)
            {
                return None;
            }
            (
                animation.file.id.clone(),
                animation.file.unique_id.0.clone(),
                "animation",
                mime_or(animation.mime_type.as_ref(), "video/mp4"),
                thumb_id(animation.thumbnail.as_ref(), settings),
            )
        } else if let Some(document) = message.document() {
            if !fits_size(document.file.size, settings) {
                return None;
            }
            (
                document.file.id.clone(),
                document.file.unique_id.0.clone(),
                "document",
                mime_or(document.mime_type.as_ref(), "application/octet-stream"),
                None,
            )
        } else if let Some(audio) = message.audio() {
            if !fits_size(audio.file.size, settings) {
                return None;
            }
            (
                audio.file.id.clone(),
                audio.file.unique_id.0.clone(),
                "audio",
                mime_or(audio.mime_type.as_ref(), "audio/mpeg"),
                None,
            )
        } else if let Some(voice) = message.voice() {
            if !fits_size(voice.file.size, settings) {
                return None;
            }
            (
                voice.file.id.clone(),
                voice.file.unique_id.0.clone(),
                "voice",
                mime_or(voice.mime_type.as_ref(), "audio/ogg"),
                None,
            )
        } else if let Some(sticker) = message.sticker() {
            if !sticker.is_animated() && !sticker.is_video() {
                if !fits_size(sticker.file.size, settings) {
                    return None;
                }
                (
                    sticker.file.id.clone(),
                    sticker.file.unique_id.0.clone(),
                    "sticker",
                    "image/webp".to_owned(),
                    None,
                )
            } else {
                let thumb = sticker.thumbnail.as_ref()?;
                if !fits_size(thumb.file.size, settings) {
                    return None;
                }
                (
                    thumb.file.id.clone(),
                    thumb.file.unique_id.0.clone(),
                    "sticker",
                    "image/jpeg".to_owned(),
                    None,
                )
            }
        } else {
            let note = message.video_note()?;
            if !fits_size(note.file.size, settings) {
                return None;
            }
            (
                note.file.id.clone(),
                note.file.unique_id.0.clone(),
                "video_note",
                "video/mp4".to_owned(),
                thumb_id(note.thumbnail.as_ref(), settings),
            )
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

fn fits_size(size: u32, settings: &GarageSettings) -> bool {
    size != 0 && u64::from(size) <= settings.max_bytes
}

fn fits_duration(seconds: u32, settings: &GarageSettings) -> bool {
    u64::from(seconds) <= settings.max_video_secs
}

fn mime_or<M: AsRef<str>>(mime: Option<&M>, fallback: &str) -> String {
    mime.map_or_else(|| fallback.to_owned(), |value| value.as_ref().to_owned())
}

pub(crate) fn ingest_allowed(garage_enabled: bool, flags: i64) -> bool {
    garage_enabled && flags & (FLAG_SECRET | FLAG_INJECTION) == 0
}

/// Starts storage for one message without delaying its reply. Secret or
/// injection-flagged messages are skipped: a screenshot with a password must not
/// live in the object store forever.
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
    tokio::spawn(async move {
        ingest(bot_clone, cfg_clone, chosen, usage_site).await;
    });
}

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

/// Stores one downloaded blob and its message binding. Blobs are content
/// addressed, so a repeated byte sequence skips the upload.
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
    let remaining = if !media_store::blob_known(pool, &storage_key)
        .await
        .map_err(|error| IngestError::Store(format!("проверка блоба: {error}")))?
    {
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
            },
        )
        .await
        .map_err(|error| IngestError::Store(format!("запись блоба: {error}")))?;
        vlm_copy
    } else {
        describable.then_some(bytes)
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
    Store(String),
    Upload(String),
}

impl Display for IngestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(detail) => write!(formatter, "store: {detail}"),
            Self::Upload(detail) => write!(formatter, "upload: {detail}"),
        }
    }
}

impl Error for IngestError {}

impl IngestError {
    fn stage(&self) -> &'static str {
        match self {
            Self::Store(_) => "store",
            Self::Upload(_) => "upload",
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut key = String::with_capacity(64);
    for byte in digest {
        let _ = write!(key, "{byte:02x}");
    }
    key
}
