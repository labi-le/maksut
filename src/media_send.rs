use crate::dialogue_action::{ActionAnchor, ActionDestination};
use crate::garage::GarageClient;
use crate::media_store::{StoredChatMedia, lookup_binding, refresh_binding_file_id};
use crate::*;
use teloxide::types::ThreadId;

#[derive(Debug, PartialEq, Eq)]
/// How the archive media reached Telegram.
pub(crate) enum SendMediaOutcome {
    /// Sent by reusing the stored Telegram file identifier.
    CachedFileId,
    /// Sent by re-uploading the blob from Garage.
    GarageFallback,
}

/// Archived media validated at tool time and delivered with the final reply.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PendingArchivedMedia {
    /// Binding resolved when the model asked for the media.
    pub stored: StoredChatMedia,
}

/// What one `send_chat_media` tool call did.
pub(crate) enum MediaToolOutcome {
    /// Scheduled non-interactive media was sent immediately.
    Sent(String),
    /// Interactive media waits for the final reply anchor.
    Queued {
        /// Media queued for delivery, in call order.
        pending: PendingArchivedMedia,
        /// Text returned to the model; never claims delivery.
        output: String,
    },
}

/// Why one archived media delivery did not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MediaError {
    /// User-facing static reason.
    pub message: &'static str,
    /// Whether Telegram may have delivered the media before failing.
    pub ambiguous: bool,
}

impl MediaError {
    /// Definite failure before or during delivery.
    const fn new(message: &'static str) -> Self {
        Self {
            message,
            ambiguous: false,
        }
    }

    /// Outcome unknown: the media must not be retried.
    const fn ambiguous(message: &'static str) -> Self {
        Self {
            message,
            ambiguous: true,
        }
    }
}

/// Where one media send is anchored.
enum SendDestination<'anchor> {
    /// Scheduled media without reply or forum thread parameters.
    Plain,
    /// Revalidated from the turn's shared anchor before every attempt.
    Anchor(&'anchor ActionAnchor),
}

impl SendDestination<'_> {
    /// Resolves the current destination for one send attempt.
    ///
    /// # Errors
    ///
    /// Returns the anchor failure message when the target is unavailable.
    async fn resolve(&self, pool: &SqlitePool) -> Result<Option<ActionDestination>, MediaError> {
        match self {
            Self::Plain => Ok(None),
            Self::Anchor(anchor) => anchor
                .destination(pool)
                .await
                .map(Some)
                .map_err(|error| MediaError::new(error.message())),
        }
    }
}

/// Returns the file extension used for a stored media kind.
fn extension_for_kind(kind: &str) -> &'static str {
    match kind {
        "photo" => "jpg",
        "video" | "animation" | "video_note" => "mp4",
        "audio" => "mp3",
        "voice" => "ogg",
        "sticker" => "webp",
        _ => "bin",
    }
}

/// Validates the `send_chat_media` arguments.
///
/// # Errors
///
/// Returns the rejection message when neither selector is present or the
/// storage key is not a 64-character hex digest.
pub(crate) fn parse_send_args(args: &Value) -> Result<(Option<i64>, Option<String>), String> {
    let message_id = args
        .get("message_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    let storage_key = args
        .get("storage_key")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    if let Some(key) = &storage_key
        && (key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("storage_key должен быть 64-символьным sha256".into());
    }
    if message_id.is_none() && storage_key.is_none() {
        return Err("укажи message_id или storage_key из chat_search".into());
    }
    Ok((message_id, storage_key))
}

/// Validates archived media for the current chat and queues or sends it.
///
/// # Errors
///
/// Returns a user-facing refusal when the selector is invalid, the binding is
/// absent or forgotten, or a scheduled Telegram delivery fails.
pub(crate) async fn run_tool(
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<MediaToolOutcome, String> {
    let (message_id, storage_key) = parse_send_args(args)?;
    let Some(bot) = ctx.bot else {
        return Err("отправка медиа недоступна в этом контексте".into());
    };
    let stored =
        match lookup_binding(ctx.pool, ctx.chat_id.0, message_id, storage_key.as_deref()).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err("медиа для этого сообщения не найдено в архиве чата".into()),
            Err(_) => return Err("ошибка чтения архива медиа".into()),
        };
    if source_forgotten(ctx.pool, stored.chat_id, stored.message_id)
        .await
        .unwrap_or(true)
    {
        return Err("медиа из забытого сообщения недоступно в архиве чата".into());
    }
    if !ctx.scheduled_run {
        let output = queued_summary(&stored);
        return Ok(MediaToolOutcome::Queued {
            pending: PendingArchivedMedia { stored },
            output,
        });
    }
    let garage = GarageClient::from_config();
    let (sent, _) =
        deliver_stored_media(bot, ctx.pool, ctx.chat_id, &stored, garage.as_ref(), None)
            .await
            .map_err(|error| error.message.to_owned())?;
    let receipt = rich_message::MessageReceipt::from_message(ctx.chat_id, &sent);
    drop(
        record_message(
            ctx.pool,
            RecordMessage::new(
                ctx.chat_id,
                i64::try_from(ctx.user_id.0).unwrap_or_default(),
                "максут",
                "assistant",
                &delivery_log_text(&stored),
            )
            .with_message_id(Some(receipt.message_id))
            .with_flags(0)
            .with_dialogue_links(receipt.reply_to, None),
        )
        .await,
    );
    Ok(MediaToolOutcome::Sent(sent_summary(&stored)))
}

/// Log text stored for one delivered archived media item.
pub(crate) fn delivery_log_text(stored: &StoredChatMedia) -> String {
    let kind = &stored.kind;
    let archived_message_id = stored.message_id;
    match stored.description.as_deref() {
        Some(desc) if !desc.trim().is_empty() => {
            format!("[отправил {kind} из архива (message_id={archived_message_id}): {desc}]")
        }
        _ => format!("[отправил {kind} из архива (message_id={archived_message_id})]"),
    }
}

/// Summary returned after an immediate scheduled send.
fn sent_summary(stored: &StoredChatMedia) -> String {
    let kind = &stored.kind;
    let archived_message_id = stored.message_id;
    let archived_storage_key = &stored.storage_key;
    stored
        .description
        .as_deref()
        .filter(|description| !description.trim().is_empty())
        .map_or_else(
            || {
                format!(
                    "отправлено {kind} из архива чата (message_id={archived_message_id}, storage_key={archived_storage_key})"
                )
            },
            |desc| {
                format!(
                    "отправлено {kind} из архива чата (message_id={archived_message_id}, storage_key={archived_storage_key}, описание: {desc})"
                )
            },
        )
}

/// Summary returned when interactive media waits for the final reply.
fn queued_summary(stored: &StoredChatMedia) -> String {
    let kind = &stored.kind;
    let archived_message_id = stored.message_id;
    let archived_storage_key = &stored.storage_key;
    stored
        .description
        .as_deref()
        .filter(|description| !description.trim().is_empty())
        .map_or_else(
            || {
                format!(
                    "подготовлено {kind} из архива чата к отправке с финальным ответом (message_id={archived_message_id}, storage_key={archived_storage_key}); медиа ещё не доставлено в чат"
                )
            },
            |desc| {
                format!(
                    "подготовлено {kind} из архива чата к отправке с финальным ответом (message_id={archived_message_id}, storage_key={archived_storage_key}, описание: {desc}); медиа ещё не доставлено в чат"
                )
            },
        )
}

/// Whether any archived row for this Telegram message was forgotten.
///
/// # Errors
///
/// Returns the database error when the lookup fails.
async fn source_forgotten(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i64,
) -> Result<bool, sqlx::Error> {
    let hidden: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM chat_messages \
         WHERE chat_id = ? AND message_id = ? AND (flags & ?) <> 0 LIMIT 1",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(FLAG_FORGOTTEN)
    .fetch_optional(pool)
    .await?;
    Ok(hidden.is_some())
}

/// Re-reads one binding with its current cached file id and description.
///
/// # Errors
///
/// Returns the database error when the lookup fails.
async fn current_binding(
    pool: &SqlitePool,
    expected: &StoredChatMedia,
) -> Result<Option<StoredChatMedia>, sqlx::Error> {
    let row: Option<(i64, i64, String, String, String, String, String)> = sqlx::query_as(
        "SELECT c.chat_id, c.message_id, c.kind, c.file_id, c.storage_key, \
                COALESCE(b.description, ''), COALESCE(b.mime, '') \
         FROM chat_media c \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE c.chat_id = ? AND c.message_id = ? AND c.storage_key = ? LIMIT 1",
    )
    .bind(expected.chat_id)
    .bind(expected.message_id)
    .bind(&expected.storage_key)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(chat_id, message_id, kind, file_id, storage_key, description, mime)| StoredChatMedia {
            chat_id,
            message_id,
            kind,
            file_id,
            storage_key,
            description: (!description.trim().is_empty()).then_some(description),
            mime,
        },
    ))
}

/// Refuses a send when the binding disappeared or its source was forgotten.
///
/// # Errors
///
/// Returns a stale-binding failure when the binding is missing or forgotten,
/// or a read failure when the archive lookup fails.
async fn ensure_available(pool: &SqlitePool, stored: &StoredChatMedia) -> Result<(), MediaError> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM chat_media WHERE chat_id = ? AND message_id = ? AND storage_key = ?",
    )
    .bind(stored.chat_id)
    .bind(stored.message_id)
    .bind(&stored.storage_key)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::warn!(?error, "chat media archive read failed");
        MediaError::new("ошибка чтения архива медиа")
    })?;
    if exists.is_none() {
        return Err(MediaError::new(
            "медиа из архива недоступно: привязка устарела или сообщение забыто",
        ));
    }
    if source_forgotten(pool, stored.chat_id, stored.message_id)
        .await
        .unwrap_or(true)
    {
        return Err(MediaError::new(
            "медиа из архива недоступно: привязка устарела или сообщение забыто",
        ));
    }
    Ok(())
}

/// Delivers one queued media item against the turn's verified anchor.
///
/// # Errors
///
/// Returns a static failure when the binding is stale, the selected target is
/// unavailable, the blob cannot be fetched, or Telegram rejects the send.
pub(crate) async fn deliver_pending(
    bot: &Bot,
    pool: &SqlitePool,
    chat_id: ChatId,
    pending: &PendingArchivedMedia,
    garage: Option<&GarageClient>,
    anchor: &ActionAnchor,
) -> Result<(Message, SendMediaOutcome), MediaError> {
    let stored = current_binding(pool, &pending.stored)
        .await
        .map_err(|error| {
            tracing::warn!(?error, "chat media archive read failed");
            MediaError::new("ошибка чтения архива медиа")
        })?
        .ok_or(MediaError::new(
            "медиа из архива недоступно: привязка устарела или сообщение забыто",
        ))?;
    deliver_stored_media(bot, pool, chat_id, &stored, garage, Some(anchor)).await
}

/// Sends stored media with a Garage fallback.
///
/// Falls back only after a definite stale file identifier rejection. `None`
/// is the unattended plain send; a shared anchor revalidates its selected
/// target before every attempt.
///
/// # Errors
///
/// Returns a static failure when the binding is stale, the destination is
/// unavailable, the blob cannot be fetched, or Telegram rejects the send.
pub(crate) async fn deliver_stored_media(
    bot: &Bot,
    pool: &SqlitePool,
    chat_id: ChatId,
    stored: &StoredChatMedia,
    garage: Option<&GarageClient>,
    anchor: Option<&ActionAnchor>,
) -> Result<(Message, SendMediaOutcome), MediaError> {
    let destination = anchor.map_or(SendDestination::Plain, SendDestination::Anchor);
    deliver_stored_media_to(bot, pool, chat_id, stored, garage, &destination).await
}

/// Shared send path for cached file ids and Garage fallback.
///
/// # Errors
///
/// Returns a static failure when the binding is stale, the destination is
/// unavailable, the blob cannot be fetched, or Telegram rejects the send.
async fn deliver_stored_media_to(
    bot: &Bot,
    pool: &SqlitePool,
    chat_id: ChatId,
    stored: &StoredChatMedia,
    garage: Option<&GarageClient>,
    destination: &SendDestination<'_>,
) -> Result<(Message, SendMediaOutcome), MediaError> {
    if !stored.file_id.trim().is_empty() {
        ensure_available(pool, stored).await?;
        let target = destination.resolve(pool).await?;
        let input = InputFile::file_id(FileId(stored.file_id.clone()));
        let error = match send_by_kind(bot, chat_id, &stored.kind, input, target).await {
            Ok(sent) => return Ok((sent, SendMediaOutcome::CachedFileId)),
            Err(error) => error,
        };
        let stale_file_id = user_errors::invalid_cached_file(&error);
        let failure = rich_message::delivery_failure(error);
        if failure.ambiguous {
            tracing::warn!(
                detail = failure.detail,
                "cached media outcome unknown; not retrying from Garage"
            );
            return Err(MediaError::ambiguous(
                "не удалось подтвердить доставку медиа в Telegram",
            ));
        }
        if !stale_file_id {
            tracing::warn!(
                detail = failure.detail,
                "cached media send rejected; not falling back to Garage"
            );
            return Err(MediaError::new("не удалось отправить медиа в Telegram"));
        }
    }
    let Some(client) = garage else {
        return Err(MediaError::new(
            "file_id устарел, а хранилище Garage не настроено",
        ));
    };
    let bytes = client.get(&stored.storage_key).await.map_err(|error| {
        tracing::warn!(?error, "garage blob fetch failed");
        MediaError::new("не удалось загрузить блоб из Garage")
    })?;
    ensure_available(pool, stored).await?;
    let target = destination.resolve(pool).await?;
    let prefix = stored.storage_key.get(..12).unwrap_or(&stored.storage_key);
    let name = format!("media-{prefix}.{}", extension_for_kind(&stored.kind));
    let input = InputFile::memory(bytes).file_name(name);
    let sent = send_by_kind(bot, chat_id, &stored.kind, input, target)
        .await
        .map_err(|error| {
            let failure = rich_message::delivery_failure(error);
            tracing::warn!(
                detail = failure.detail,
                ambiguous = failure.ambiguous,
                "telegram media send failed"
            );
            if failure.ambiguous {
                MediaError::ambiguous("не удалось подтвердить доставку медиа в Telegram")
            } else {
                MediaError::new("не удалось отправить медиа в Telegram")
            }
        })?;
    if let Some(fresh_id) = extract_sent_file_id(&sent)
        && fresh_id != stored.file_id
    {
        drop(refresh_binding_file_id(pool, stored.chat_id, stored.message_id, &fresh_id).await);
    }
    Ok((sent, SendMediaOutcome::GarageFallback))
}

/// Applies the same verified reply and topic options to distinct Telegram builders.
macro_rules! media_sender {
    ($name:ident, $send:ident $(, $builder:ident($value:expr))?) => {
        /// Sends one media kind through its Telegram method.
        ///
        /// # Errors
        ///
        /// Returns the Telegram request error when the send call fails.
        async fn $name(
            bot: &Bot,
            chat_id: ChatId,
            input: InputFile,
            reply_parameters: Option<ReplyParameters>,
            thread_id: Option<ThreadId>,
        ) -> Result<Message, teloxide::RequestError> {
            let mut request = bot.$send(chat_id, input);
            $(
                request = request.$builder($value);
            )?
            request = request.disable_notification(true);
            if let Some(parameters) = reply_parameters {
                request = request.reply_parameters(parameters);
            }
            if let Some(topic) = thread_id {
                request = request.message_thread_id(topic);
            }
            request.await
        }
    };
}

media_sender!(send_photo_request, send_photo);
media_sender!(send_video_request, send_video, supports_streaming(true));
media_sender!(send_animation_request, send_animation);
media_sender!(send_audio_request, send_audio);
media_sender!(send_voice_request, send_voice);
media_sender!(send_video_note_request, send_video_note);
media_sender!(send_sticker_request, send_sticker);
media_sender!(send_document_request, send_document);

/// Sends one media input with the Telegram method matching its kind.
///
/// # Errors
///
/// Returns the Telegram request error when the send call fails.
async fn send_by_kind(
    bot: &Bot,
    chat_id: ChatId,
    kind: &str,
    input: InputFile,
    destination: Option<ActionDestination>,
) -> Result<Message, teloxide::RequestError> {
    let reply_parameters = destination.map(|target| {
        let parameters = ReplyParameters::new(target.reply_to);
        if target.allow_missing {
            parameters.allow_sending_without_reply()
        } else {
            parameters
        }
    });
    let thread_id = destination
        .and_then(|target| target.thread_id)
        .map(|id| ThreadId(MessageId(id)));
    match kind {
        "photo" => send_photo_request(bot, chat_id, input, reply_parameters, thread_id).await,
        "video" => send_video_request(bot, chat_id, input, reply_parameters, thread_id).await,
        "animation" => {
            send_animation_request(bot, chat_id, input, reply_parameters, thread_id).await
        }
        "audio" => send_audio_request(bot, chat_id, input, reply_parameters, thread_id).await,
        "voice" => send_voice_request(bot, chat_id, input, reply_parameters, thread_id).await,
        "video_note" => {
            send_video_note_request(bot, chat_id, input, reply_parameters, thread_id).await
        }
        "sticker" => send_sticker_request(bot, chat_id, input, reply_parameters, thread_id).await,
        _ => send_document_request(bot, chat_id, input, reply_parameters, thread_id).await,
    }
}

/// Extracts the freshest file identifier from a sent message.
fn extract_sent_file_id(message: &Message) -> Option<String> {
    if let Some(sizes) = message.photo() {
        return sizes
            .iter()
            .max_by_key(|size| u64::from(size.width).saturating_mul(u64::from(size.height)))
            .map(|size| size.file.id.0.clone());
    }
    if let Some(video) = message.video() {
        return Some(video.file.id.0.clone());
    }
    if let Some(animation) = message.animation() {
        return Some(animation.file.id.0.clone());
    }
    if let Some(audio) = message.audio() {
        return Some(audio.file.id.0.clone());
    }
    if let Some(voice) = message.voice() {
        return Some(voice.file.id.0.clone());
    }
    if let Some(note) = message.video_note() {
        return Some(note.file.id.0.clone());
    }
    if let Some(sticker) = message.sticker() {
        return Some(sticker.file.id.0.clone());
    }
    message.document().map(|doc| doc.file.id.0.clone())
}
