use crate::RouterMode;
use crate::addressing::{
    AddressKind, BotMention, ReplyTarget, address_kind_with_target, classify_bot_mention,
    is_bare_bot_name,
};
use crate::chat_attention::BranchScope;
use crate::chat_style::{
    format_reply_context, resolve_addressed_chat, resolve_addressed_chat_with_target,
};
use crate::prelude::*;
use crate::retry::{AttemptCtx, AttemptFailure, Category, RetryPolicy};
use crate::retryable;
use crate::telegram_file_retry::{
    TelegramFileFault, http_status, teloxide_fault, timeout, transport,
};
use std::sync::LazyLock;
use tokio::sync::{Mutex, SemaphorePermit};

/// Downloaded image bytes and their declared type.
#[derive(Clone)]
pub(crate) struct ChatImage {
    /// Raw image bytes.
    pub bytes: Vec<u8>,
    /// MIME type.
    pub mime: String,
}

/// The image or sticker frame that best represents a message: the largest
/// photo, a static sticker, or a thumbnail for animated and video media.
pub(crate) fn message_image(message: &Message) -> Option<(FileId, String)> {
    if let Some(sizes) = message.photo() {
        let best = sizes
            .iter()
            .max_by_key(|photo| u64::from(photo.width).saturating_mul(u64::from(photo.height)))?;
        return Some((best.file.id.clone(), "image/jpeg".into()));
    }
    if let Some(sticker) = message.sticker() {
        if sticker.is_animated() || sticker.is_video() {
            return sticker
                .thumbnail
                .as_ref()
                .map(|thumbnail| (thumbnail.file.id.clone(), "image/jpeg".into()));
        }
        return Some((sticker.file.id.clone(), "image/webp".into()));
    }
    if let Some(animation) = message.animation() {
        return animation
            .thumbnail
            .as_ref()
            .map(|thumbnail| (thumbnail.file.id.clone(), "image/jpeg".into()));
    }
    if let Some(video) = message.video() {
        return video
            .thumbnail
            .as_ref()
            .map(|thumbnail| (thumbnail.file.id.clone(), "image/jpeg".into()));
    }
    if let Some(note) = message.video_note() {
        return note
            .thumbnail
            .as_ref()
            .map(|thumbnail| (thumbnail.file.id.clone(), "image/jpeg".into()));
    }
    if let Some(document) = message.document() {
        let mime = document.mime_type.as_ref()?.to_string();
        if mime.starts_with("image/") {
            return Some((document.file.id.clone(), mime));
        }
    }
    None
}

/// Bounds concurrent attachment downloads.
static IMAGE_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(config().chat.image_concurrency));

/// One client for every attachment download: building a fresh one per photo
/// message threw away the connection pool and its TLS setup.
static IMAGE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let cfg = config();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(cfg.telegram.connect_timeout_secs))
        .timeout(Duration::from_secs(cfg.chat.image_timeout_secs))
        .pool_idle_timeout(Duration::from_secs(cfg.telegram.pool_idle_timeout_secs))
        .tcp_keepalive(Duration::from_secs(cfg.telegram.tcp_keepalive_secs))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});
/// An image file and its declared type.
type PendingImage = (FileId, String);
/// A remembered image with its age and author.
type RecentImageEntry = (time::Instant, Option<UserId>, PendingImage);

/// Bounded per-chat memory of the last image a message carried.
static RECENT_IMAGES: LazyLock<Mutex<HashMap<ChatId, RecentImageEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Remembers the image of a message that carried no text.
async fn note_recent_image(chat_id: ChatId, author_id: Option<UserId>, img: &PendingImage) {
    let mut guard = RECENT_IMAGES.lock().await;
    let now = time::Instant::now();
    let ttl = Duration::from_secs(300);
    if guard.len() >= 256 && !guard.contains_key(&chat_id) {
        guard.retain(|_, (at, _, _)| now.duration_since(*at) < ttl);
        while guard.len() >= 256 {
            let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (at, _, _))| *at)
                .map(|(chat, _)| *chat)
            else {
                break;
            };
            drop(guard.remove(&oldest));
        }
    }
    drop(guard.insert(chat_id, (now, author_id, img.clone())));
}

/// Takes the remembered image of a chat, dropping it when stale.
pub(crate) async fn take_recent_image(chat_id: ChatId) -> Option<PendingImage> {
    let mut guard = RECENT_IMAGES.lock().await;
    let now = time::Instant::now();
    if guard
        .get(&chat_id)
        .is_some_and(|(at, _, _)| now.duration_since(*at) >= Duration::from_secs(300))
    {
        drop(guard.remove(&chat_id));
        return None;
    }
    guard.remove(&chat_id).map(|(_, _, img)| img)
}

/// Reads the remembered image of a chat without consuming it.
async fn peek_recent_image(
    chat_id: ChatId,
    sender_id: Option<UserId>,
    addressed: bool,
) -> Option<PendingImage> {
    let mut guard = RECENT_IMAGES.lock().await;
    let now = time::Instant::now();
    let ttl = Duration::from_secs(300);
    if guard
        .get(&chat_id)
        .is_some_and(|(at, _, _)| now.duration_since(*at) >= ttl)
    {
        drop(guard.remove(&chat_id));
        return None;
    }
    let hidden = guard.get(&chat_id).is_some_and(|(_, author_id, _)| {
        !addressed && author_id.is_some() && *author_id != sender_id
    });
    if hidden {
        return None;
    }
    guard.get(&chat_id).map(|(_, _, img)| img.clone())
}

/// Whether a message text likely refers to the chat's last image.
fn references_recent_image(text: &str, private: bool) -> bool {
    const STEMS: &[&str] = &["картинк", "фотк", "изображени", "пикч", "скриншот"];
    const PRIVATE_STEMS: &[&str] = &["перевед", "перевод"];
    const WORDS: &[&str] = &[
        "скрин",
        "скрине",
        "скрина",
        "скрину",
        "скрином",
        "фото",
        "мем",
        "меме",
        "мема",
        "видео",
        "видос",
        "видосе",
        "видоса",
        "ролик",
        "ролике",
        "ролика",
        "гифк",
        "гифке",
        "гифки",
    ];
    const SHORT: &[&str] = &[
        "че это",
        "чё это",
        "что это",
        "это че",
        "это чё",
        "а это",
        "а эту",
        "а этот",
        "а тут",
        "а здесь",
        "держи еще раз",
        "держи ещё раз",
    ];
    let lower = text.to_lowercase();
    let word_hit = lower
        .split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .any(|word| {
            WORDS.contains(&word)
                || STEMS.iter().any(|stem| word.starts_with(stem))
                || (private && PRIVATE_STEMS.iter().any(|stem| word.starts_with(stem)))
        });
    let short_hit = SHORT.iter().any(|phrase| {
        lower.match_indices(phrase).any(|(start, _)| {
            lower
                .get(start.saturating_add(phrase.len())..)
                .and_then(|rest| rest.chars().next())
                .is_none_or(|ch| !ch.is_alphanumeric())
        })
    });
    word_hit || (lower.chars().count() <= 40 && short_hit)
}

/// Downloads the pending image, holding a permit only when bytes were read.
pub(crate) async fn download_pending_image(
    bot: &Bot,
    pending: Option<&(FileId, String)>,
) -> (Option<ChatImage>, Option<SemaphorePermit<'static>>) {
    let Some((file_id, mime)) = pending else {
        return (None, None);
    };
    let Ok(permit) = IMAGE_SEMAPHORE.acquire().await else {
        return (None, None);
    };
    let img = download_image(bot, file_id, mime).await;
    let held = img.is_some().then_some(permit);
    (img, held)
}

/// Downloads one image under the image byte cap.
pub(crate) async fn download_image(bot: &Bot, file_id: &FileId, mime: &str) -> Option<ChatImage> {
    let bytes = download_file_bytes(bot, file_id, config().chat.image_max_bytes).await?;
    Some(ChatImage {
        bytes,
        mime: mime.to_owned(),
    })
}

/// Downloads a file of any kind under the semaphore and a byte cap.
pub(crate) async fn download_raw_file(
    bot: &Bot,
    file_id: &FileId,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let Ok(permit) = IMAGE_SEMAPHORE.acquire().await else {
        return None;
    };
    let bytes = download_file_bytes(bot, file_id, max_bytes).await;
    drop(permit);
    bytes
}

/// Runs one download attempt chain with a 60-second deadline.
async fn download_file_bytes(bot: &Bot, file_id: &FileId, max_bytes: u64) -> Option<Vec<u8>> {
    let deadline = time::Instant::now().checked_add(Duration::from_secs(60))?;
    let result = file_once(deadline, bot, file_id, max_bytes).await;
    if result.is_err() {
        tracing::warn!("Chat attachment download failed");
    }
    result.ok()
}

#[retryable(plan = TelegramFile, at_least_once)]
async fn file_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    bot: &Bot,
    file_id: &FileId,
    max_bytes: u64,
) -> Result<Vec<u8>, AttemptFailure<TelegramFileFault>> {
    let policy = &config().retry.telegram_file;
    // `ctx.deadline` is the window-capped form of `deadline`.
    let remaining = ctx
        .deadline
        .min(deadline)
        .saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop(
            TelegramFileFault::Permanent,
            "deadline",
        ));
    }
    match time::timeout(
        remaining,
        download_bytes_once(bot, file_id, max_bytes, policy),
    )
    .await
    {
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

/// Fetches the file bytes in one HTTP stream.
///
/// # Errors
///
/// Fails with a permanent or transient fault from the file request or stream.
async fn download_bytes_once(
    bot: &Bot,
    file_id: &FileId,
    max_bytes: u64,
    policy: &RetryPolicy,
) -> Result<Vec<u8>, TelegramFileFault> {
    let file = bot
        .get_file(file_id.clone())
        .await
        .map_err(|err| teloxide_fault(policy, &err))?;
    let url = bot
        .api_url()
        .join(&format!("file/bot{}/{}", bot.token(), file.path))
        .map_err(|error| {
            tracing::debug!(%error, "chat file url is unusable");
            TelegramFileFault::Permanent
        })?;
    let mut response = IMAGE_CLIENT.get(url).send().await.map_err(|error| {
        tracing::debug!(
            timeout = error.is_timeout(),
            connect = error.is_connect(),
            body = error.is_body(),
            "chat attachment download request failed"
        );
        transport(policy)
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(http_status(policy, status.as_u16()));
    }
    if response.content_length().is_some_and(|len| len > max_bytes) {
        return Err(TelegramFileFault::Permanent);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        tracing::debug!(
            timeout = error.is_timeout(),
            connect = error.is_connect(),
            body = error.is_body(),
            "chat attachment chunk read failed"
        );
        transport(policy)
    })? {
        let next_len = u64::try_from(bytes.len().saturating_add(chunk.len())).unwrap_or(u64::MAX);
        if next_len > max_bytes {
            return Err(TelegramFileFault::Permanent);
        }
        bytes.extend_from_slice(&chunk);
    }
    (!bytes.is_empty())
        .then_some(bytes)
        .ok_or(TelegramFileFault::Permanent)
}

/// Input resolved from one chat message.
pub(crate) struct ResolvedChatInput {
    /// Prompt text.
    pub prompt: String,
    /// Whether this continues an active chat.
    pub followup: bool,
    /// How the message addressed the bot.
    pub address: AddressKind,
    /// The message is only a bot name, a wake word.
    pub wake_name: bool,
    /// Recent chat messages supplied to the router classifier.
    pub router_history: String,
    /// Image to describe with the prompt.
    pub pending_media: Option<(FileId, String)>,
    /// Whether a missing image warrants a warning.
    pub warn_missing_image: bool,
    /// Rendered reply context.
    pub reply_context: Option<String>,
    /// Who the Telegram reply targets.
    pub reply_target: ReplyTarget,
    /// How the message mentions the bot by name.
    pub bot_mention: BotMention,
}

/// Whether the message itself carries a photo or image document.
pub(crate) fn message_has_own_photo(message: &Message) -> bool {
    message.photo().is_some()
        || message
            .document()
            .and_then(|doc| doc.mime_type.as_ref())
            .is_some_and(|mime| mime.as_ref().starts_with("image/"))
}

/// Whether the message carries any downloadable attachment.
pub(crate) fn message_has_attachment(message: &Message) -> bool {
    message.photo().is_some()
        || message.video().is_some()
        || message.animation().is_some()
        || message.document().is_some()
        || message.audio().is_some()
        || message.voice().is_some()
        || message.video_note().is_some()
}

/// Media facts resolved once for one incoming message.
struct ResolvedMessageMedia {
    /// The message carries non-blank own text or caption.
    has_own_text: bool,
    /// The current message itself has an image.
    has_current_media: bool,
    /// The replied-to message carries an image.
    has_reply_photo: bool,
    /// Best image carried by the message or its reply.
    media: Option<(FileId, String)>,
}

/// Resolves message media and records uncaptioned current images.
async fn resolve_message_media(message: &Message, reply_ignored: bool) -> ResolvedMessageMedia {
    let own_text = message.text().or_else(|| message.caption()).unwrap_or("");
    let current_media = message_image(message);
    let has_current_media = current_media.is_some();
    if own_text.trim().is_empty()
        && (message_has_own_photo(message)
            || message.video().is_some()
            || message.animation().is_some()
            || message.video_note().is_some())
        && let Some(img) = &current_media
    {
        note_recent_image(
            message.chat.id,
            message.from.as_ref().map(|user| user.id),
            img,
        )
        .await;
    }
    let has_reply_photo = !reply_ignored
        && message
            .reply_to_message()
            .is_some_and(message_has_own_photo);
    let media = current_media.or_else(|| {
        (!reply_ignored)
            .then(|| message.reply_to_message().and_then(message_image))
            .flatten()
    });
    ResolvedMessageMedia {
        has_own_text: !own_text.trim().is_empty(),
        has_current_media,
        has_reply_photo,
        media,
    }
}

/// Resolves addressing, wake-name, reply-target, and mention facts once.
fn resolve_router_facts(
    message: &Message,
    text: &str,
    bot_username: &str,
    router_mode: RouterMode,
    private: bool,
) -> (AddressKind, bool, ReplyTarget, BotMention) {
    // New classifier facts are only read by a non-off group gate; skip every
    // new scan in off mode and private chats.
    let (reply_target, bot_mention) = if router_mode == RouterMode::Off || private {
        (ReplyTarget::None, BotMention::None)
    } else {
        (
            ReplyTarget::classify(message, bot_username),
            classify_bot_mention(text, bot_username),
        )
    };
    let address = if router_mode == RouterMode::Off {
        AddressKind::None
    } else if private {
        AddressKind::Explicit
    } else {
        address_kind_with_target(message, text, bot_username, reply_target)
    };
    let wake_name =
        router_mode != RouterMode::Off && !private && is_bare_bot_name(text, bot_username);
    (address, wake_name, reply_target, bot_mention)
}

/// Resolves the prompt, addressing, and media of a chat message.
pub(crate) async fn resolve_chat_input(
    message: &Message,
    text: &str,
    cfg: &crate::Settings,
    reply_ignored: bool,
    router_mode: RouterMode,
) -> Option<ResolvedChatInput> {
    let chat = cfg.chat.as_ref()?;
    let private = message.chat.is_private();
    let media = resolve_message_media(message, reply_ignored).await;
    let (address, wake_name, reply_target, bot_mention) =
        resolve_router_facts(message, text, &cfg.bot_username, router_mode, private);
    let (resolved_addressed, bare_sticker_reply) = if router_mode == RouterMode::Off || private {
        resolve_addressed_chat(message, text, &cfg.bot_username, media.media.is_some())
    } else {
        resolve_addressed_chat_with_target(
            message,
            text,
            &cfg.bot_username,
            media.media.is_some(),
            reply_target,
        )
    };
    let addressed = if router_mode == RouterMode::Off
        || matches!(address, AddressKind::Explicit | AddressKind::Named)
    {
        resolved_addressed
    } else {
        None
    };
    let is_addressed = addressed.is_some();
    let (prompt, followup) = match addressed {
        Some(pair) => pair,
        None if !private => {
            let trimmed = text.trim();
            let active = if !trimmed.is_empty()
                && (!media.has_current_media || message_has_own_photo(message))
            {
                chat.followup_active(BranchScope::from_message(message))
                    .await
            } else {
                false
            };
            if active {
                (trimmed.to_owned(), true)
            } else if router_mode != RouterMode::Off && !trimmed.is_empty() {
                // A router mode may wake the bot on an unaddressed message;
                // the decision happens before any model or media work.
                (trimmed.to_owned(), false)
            } else {
                return None;
            }
        }
        None => return None,
    };
    let reply_context = message
        .reply_to_message()
        .and_then(|reply| format_reply_context(reply, reply_ignored, &cfg.bot_username));
    let direct_media = media
        .media
        .filter(|_| !followup || media.has_current_media || media.has_reply_photo);
    let pending_media = match direct_media {
        Some(img) => {
            if media.has_current_media && media.has_own_text {
                drop(take_recent_image(message.chat.id).await);
            }
            Some(img)
        }
        None if !reply_ignored
            && (is_addressed || followup)
            && references_recent_image(
                prompt.split("[файл ").next().unwrap_or(&prompt),
                message.chat.is_private(),
            ) =>
        {
            peek_recent_image(
                message.chat.id,
                message.from.as_ref().map(|user| user.id),
                is_addressed,
            )
            .await
        }
        None => None,
    };
    let warn_missing_image = pending_media.is_some() && !bare_sticker_reply;
    Some(ResolvedChatInput {
        prompt,
        followup,
        address,
        wake_name,
        router_history: String::new(),
        pending_media,
        warn_missing_image,
        reply_context,
        reply_target,
        bot_mention,
    })
}

/// Encodes bytes as standard base64 with padding.
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for chunk in bytes.chunks(3) {
        let Some((first, rest)) = chunk.split_first() else {
            continue;
        };
        let second = rest.first().copied().unwrap_or(0);
        let third = rest.get(1).copied().unwrap_or(0);
        let quad = [
            usize::from(first >> 2_u8),
            usize::from(((first & 0x03) << 4_u8) | (second >> 4_u8)),
            usize::from(((second & 0x0f) << 2_u8) | (third >> 6_u8)),
            usize::from(third & 0x3f),
        ];
        for (index, padded) in quad
            .into_iter()
            .zip([false, false, rest.is_empty(), rest.len() < 2])
        {
            if padded {
                encoded.push('=');
            } else {
                encoded.extend(TABLE.get(index).copied().map(char::from));
            }
        }
    }
    encoded
}
