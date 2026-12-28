use crate::retryable;
use crate::rich_message::{delivery_failure, permanent_chat_error};
use crate::*;
use core::mem::take;
use teloxide::types::{ThreadId, User};

/// A media send failure with a user-facing reason.
#[derive(Debug)]
pub(crate) struct DeliveryError {
    /// Text the user may see.
    pub reason: String,
    /// Short label for logs.
    pub diagnostic: FailureDiagnostic,
    /// Whether the cached `file_id` must be dropped.
    pub invalid_cached_file: bool,
    /// Whether Telegram permanently rejected the target chat.
    pub permanent_chat_failure: bool,
}

impl DeliveryError {
    /// Classifies a teloxide request error for the user.
    pub(crate) fn request(error: &teloxide::RequestError, max_bytes: u64) -> Self {
        Self {
            reason: user_errors::request_message(error, max_bytes),
            diagnostic: user_errors::request_diagnostic(error),
            invalid_cached_file: user_errors::invalid_cached_file(error),
            permanent_chat_failure: permanent_chat_error(error),
        }
    }

    /// Builds a failure for media preparation.
    pub(crate) const fn preparation(reason: String) -> Self {
        Self {
            reason,
            diagnostic: FailureDiagnostic::new("preparation", "Media preparation failed"),
            invalid_cached_file: false,
            permanent_chat_failure: false,
        }
    }
}

/// One delivered media message.
pub(crate) struct DeliveryReceipt {
    /// Kind Telegram actually accepted.
    pub kind: MediaKind,
    /// Resulting message.
    pub message: Message,
}

/// A media file ready to upload.
pub(crate) struct PreparedFile {
    /// Upload handle.
    pub input: InputFile,
    /// Kind to send as, possibly after conversion.
    pub kind: MediaKind,
    /// Converted file kept alive until the upload finishes.
    pub converted: Option<tempfile::TempPath>,
}

/// Prepares a media file for sending, converting convertible videos.
///
/// # Errors
///
/// Fails when the audio track, dimensions, or conversion require it.
pub(crate) async fn prepare_media(
    file: &MediaFile,
    max_bytes: u64,
    deadline: time::Instant,
) -> Result<PreparedFile, DeliveryError> {
    let mut kind = file.kind;
    if kind == MediaKind::Video {
        require_video_audio(&file.path, deadline)
            .await
            .map_err(DeliveryError::preparation)?;
    }
    let converted = if kind == MediaKind::Document && convertible_video(&file.path) {
        if let Some(dimensions) = video_dimensions(&file.path, deadline, "V:0")
            .await
            .map_err(DeliveryError::preparation)?
        {
            require_video_audio(&file.path, deadline)
                .await
                .map_err(DeliveryError::preparation)?;
            let output = convert_video(&file.path, dimensions, max_bytes, deadline)
                .await
                .map_err(DeliveryError::preparation)?;
            kind = MediaKind::Video;
            Some(output)
        } else if video_dimensions(&file.path, deadline, "v:0")
            .await
            .map_err(DeliveryError::preparation)?
            .is_some()
        {
            return Err(DeliveryError::preparation(
                "Видеофайл содержит только обложку".into(),
            ));
        } else {
            None
        }
    } else {
        None
    };
    let path: &Path = converted
        .as_ref()
        .map_or(file.path.as_path(), |output| output.as_ref());
    Ok(PreparedFile {
        input: InputFile::file(path.to_path_buf()),
        kind,
        converted,
    })
}

/// Per-send limits and fallback switches.
pub(crate) struct SendPolicy {
    /// Upload size ceiling.
    pub max_bytes: u64,
    /// Whether a rejected media upload may be retried as a document.
    pub allow_document_fallback: bool,
    /// Cached `file_id` deliveries keep the documented cache rule: a network
    /// failure is ambiguous and is not retried.
    pub allow_retry: bool,
    /// Latest moment a retry may start.
    pub deadline: time::Instant,
}

/// Destination of one media delivery.
#[derive(Clone, Copy)]
pub(crate) struct DeliveryTarget<'bot> {
    /// Bot handle used for uploads.
    pub bot: &'bot Bot,
    /// Chat receiving the media.
    pub chat_id: ChatId,
    /// Forum topic to send into.
    pub thread_id: Option<i32>,
    /// Message the upload replies to, when anchored.
    pub reply_to: Option<MessageId>,
    /// Whether Telegram may omit the anchor when it was deleted.
    pub allow_missing: bool,
}

impl DeliveryTarget<'_> {
    /// Reply parameters for this target, when a reply anchor is set.
    fn reply_parameters(self) -> Option<ReplyParameters> {
        let reply_to = self.reply_to?;
        let parameters = ReplyParameters::new(reply_to);
        Some(if self.allow_missing {
            parameters.allow_sending_without_reply()
        } else {
            parameters
        })
    }
}

/// Sends one media item to a chat and forum topic.
///
/// # Errors
///
/// Fails when Telegram rejects the upload and no fallback applies.
pub(crate) async fn send_single_media_to(
    target: DeliveryTarget<'_>,
    input: InputFile,
    kind: MediaKind,
    caption: &str,
    policy: SendPolicy,
) -> Result<DeliveryReceipt, DeliveryError> {
    let fallback_input = document_fallback_source(&input, kind, &policy);
    let started = time::Instant::now();
    match send_kind_once(
        attempt_deadline(kind, &policy),
        target,
        &input,
        kind,
        caption,
    )
    .await
    {
        Ok(message) => Ok(DeliveryReceipt { kind, message }),
        Err(failure) => {
            let document_input = resolve_failed_send(
                kind,
                &failure,
                fallback_input,
                started.elapsed(),
                policy.deadline,
                policy.max_bytes,
            )?;
            tracing::warn!(kind = ?kind, "media upload failed, sending as document");
            send_document_fallback(target, caption, document_input, policy.max_bytes).await
        }
    }
}

/// Keeps the input for a possible document fallback.
fn document_fallback_source(
    input: &InputFile,
    kind: MediaKind,
    policy: &SendPolicy,
) -> Option<InputFile> {
    (policy.allow_document_fallback
        && matches!(kind, MediaKind::Photo | MediaKind::Audio | MediaKind::Video))
    .then(|| input.clone())
}

/// Deadline for the first send attempt.
fn attempt_deadline(kind: MediaKind, policy: &SendPolicy) -> time::Instant {
    if kind == MediaKind::Video && policy.allow_retry {
        policy.deadline
    } else {
        time::Instant::now()
    }
}

/// Picks the document input after a failed send, or the reason to report.
///
/// # Errors
///
/// Returns the mapped Telegram error for an ambiguous outcome or when no
/// fallback applies.
fn resolve_failed_send(
    kind: MediaKind,
    failure: &AttemptFailure<teloxide::RequestError>,
    fallback_input: Option<InputFile>,
    elapsed: Duration,
    deadline: time::Instant,
    max_bytes: u64,
) -> Result<InputFile, DeliveryError> {
    if failure.ambiguous {
        tracing::error!(kind = ?kind, "media send outcome unknown, not retrying");
        return Err(DeliveryError::request(&failure.error, max_bytes));
    }
    document_fallback(fallback_input, kind, &failure.error, elapsed, deadline).ok_or_else(|| {
        tracing::error!(kind = ?kind, "media send failed");
        DeliveryError::request(&failure.error, max_bytes)
    })
}

/// Sends the document fallback after a failed media upload.
///
/// # Errors
///
/// Fails when Telegram rejects the document upload or the request cannot be
/// delivered.
async fn send_document_fallback(
    target: DeliveryTarget<'_>,
    caption: &str,
    document_input: InputFile,
    max_bytes: u64,
) -> Result<DeliveryReceipt, DeliveryError> {
    let mut request = target
        .bot
        .send_document(target.chat_id, document_input)
        .caption(caption)
        .parse_mode(ParseMode::Html)
        .disable_notification(true);
    if let Some(thread_id) = target.thread_id {
        request = request.message_thread_id(ThreadId(MessageId(thread_id)));
    }
    if let Some(reply) = target.reply_parameters() {
        request = request.reply_parameters(reply);
    }
    request
        .await
        .map(|message| DeliveryReceipt {
            kind: MediaKind::Document,
            message,
        })
        .map_err(|send_error| DeliveryError::request(&send_error, max_bytes))
}

/// Picks the document fallback input after a failed upload.
fn document_fallback(
    input: Option<InputFile>,
    kind: MediaKind,
    error: &teloxide::RequestError,
    elapsed: Duration,
    deadline: time::Instant,
) -> Option<InputFile> {
    input.filter(|_| {
        user_errors::rejected_media_upload(error)
            || (kind == MediaKind::Video
                && user_errors::upload_retry(error)
                && time::Instant::now()
                    .checked_add(elapsed)
                    .is_some_and(|retry_at| retry_at < deadline))
    })
}

#[retryable(plan = Delivery, at_most_once)]
async fn send_kind_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    target: DeliveryTarget<'_>,
    input: &InputFile,
    kind: MediaKind,
    caption: &str,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let started = time::Instant::now();
    let result = send_kind(target, InputFile::clone(input), kind, caption)
        .await
        .map_err(delivery_failure);
    let Err(failure) = result else {
        return result;
    };
    // A retry must fit the measured upload duration plus the backoff; the
    // driver only checks that some time is left.
    let wait = failure
        .retry_after
        .unwrap_or_else(|| config().retry.delivery.delay(ctx.attempt));
    let retry_fits = time::Instant::now()
        .checked_add(started.elapsed())
        .and_then(|started_at| started_at.checked_add(wait))
        .is_some_and(|retry_at| retry_at < deadline);
    if failure.decision == RetryDecision::Retry && !retry_fits {
        return Err(AttemptFailure::stop(failure.error, failure.detail));
    }
    Err(failure)
}

/// Sends one input under a concrete media kind.
///
/// # Errors
///
/// Returns the teloxide error when the request fails.
async fn send_kind(
    target: DeliveryTarget<'_>,
    input: InputFile,
    kind: MediaKind,
    caption: &str,
) -> Result<Message, teloxide::RequestError> {
    let thread = target.thread_id.map(|id| ThreadId(MessageId(id)));
    match kind {
        MediaKind::Photo => {
            let mut request = target
                .bot
                .send_photo(target.chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true);
            if let Some(topic) = thread {
                request = request.message_thread_id(topic);
            }
            if let Some(reply) = target.reply_parameters() {
                request = request.reply_parameters(reply);
            }
            request.await
        }
        MediaKind::Video => {
            let mut request = target
                .bot
                .send_video(target.chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .supports_streaming(true)
                .disable_notification(true);
            if let Some(topic) = thread {
                request = request.message_thread_id(topic);
            }
            if let Some(reply) = target.reply_parameters() {
                request = request.reply_parameters(reply);
            }
            request.await
        }
        MediaKind::Audio => {
            let mut request = target
                .bot
                .send_audio(target.chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true);
            if let Some(topic) = thread {
                request = request.message_thread_id(topic);
            }
            if let Some(reply) = target.reply_parameters() {
                request = request.reply_parameters(reply);
            }
            request.await
        }
        MediaKind::Document => {
            let mut request = target
                .bot
                .send_document(target.chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true);
            if let Some(topic) = thread {
                request = request.message_thread_id(topic);
            }
            if let Some(reply) = target.reply_parameters() {
                request = request.reply_parameters(reply);
            }
            request.await
        }
    }
}

/// Prepares and sends a single media file to a chat and forum topic.
///
/// # Errors
///
/// Fails when preparation or the upload fails.
pub(crate) async fn send_media_to(
    target: DeliveryTarget<'_>,
    file: &MediaFile,
    caption: &str,
    max_bytes: u64,
    deadline: time::Instant,
) -> Result<DeliveryReceipt, DeliveryError> {
    let prepared = prepare_media(file, max_bytes, deadline).await?;
    // The converted TempPath remains owned here until the upload has completed.
    let receipt = send_single_media_to(
        target,
        prepared.input,
        prepared.kind,
        caption,
        SendPolicy {
            max_bytes,
            allow_document_fallback: true,
            allow_retry: true,
            deadline,
        },
    )
    .await?;
    Ok(receipt)
}

/// One pending media item in a batch.
pub(crate) struct DeliveryItem<'description> {
    /// Source file, taken once the item is sent.
    pub input: Option<InputFile>,
    /// Kind to send as.
    pub kind: MediaKind,
    /// Caption for this item.
    pub caption: String,
    /// Description used for the media cache.
    pub description: Option<&'description str>,
}

/// Outcome of one batch delivery.
pub(crate) struct DeliveryReport {
    /// Number of delivered messages.
    pub delivered: usize,
    /// Kind of the first delivered message.
    pub first_kind: Option<MediaKind>,
    /// Telegram id of the first delivered message.
    pub first_message_id: Option<i32>,
    /// Telegram-confirmed reply parent of the first delivered message.
    pub first_reply_to_message_id: Option<i32>,
    /// Cache entries to persist, or `None` when caching is off.
    pub cached_items: Option<Vec<CachedMedia>>,
    /// First failure, if any.
    pub error: Option<DeliveryError>,
}

impl DeliveryReport {
    /// Creates an empty report with caching enabled.
    pub(crate) const fn new() -> Self {
        Self {
            delivered: 0,
            first_kind: None,
            first_message_id: None,
            first_reply_to_message_id: None,
            cached_items: Some(Vec::new()),
            error: None,
        }
    }

    /// Records a delivered message and its cache entry.
    pub(crate) fn push(
        &mut self,
        chat_id: ChatId,
        kind: MediaKind,
        message: &Message,
        description: Option<&str>,
    ) {
        let receipt = rich_message::MessageReceipt::from_message(chat_id, message);
        self.delivered = self.delivered.saturating_add(1);
        if self.first_message_id.is_none() {
            self.first_kind = Some(kind);
            self.first_message_id = Some(receipt.message_id);
            self.first_reply_to_message_id = receipt.reply_to;
        }
        let file_id = match kind {
            MediaKind::Photo => message
                .photo()
                .and_then(|photos| {
                    photos.iter().max_by_key(|photo| {
                        u64::from(photo.width).saturating_mul(u64::from(photo.height))
                    })
                })
                .map(|photo| &photo.file.id.0),
            MediaKind::Video => message.video().map(|video| &video.file.id.0),
            MediaKind::Audio => message.audio().map(|audio| &audio.file.id.0),
            MediaKind::Document => message.document().map(|document| &document.file.id.0),
        };
        let Some(selected_file_id) = file_id.filter(|id| !id.is_empty()) else {
            self.cached_items = None;
            return;
        };
        let Some(cached_items) = self.cached_items.as_mut() else {
            return;
        };
        cached_items.push(CachedMedia {
            kind,
            file_id: selected_file_id.clone(),
            description: description.map(|text| {
                let mut units = 0_usize;
                text.chars()
                    .take_while(|ch| {
                        units = units.saturating_add(ch.len_utf16());
                        units <= 1024
                    })
                    .collect()
            }),
        });
    }
}

/// Records one media delivery summary in the chat transcript.
pub(crate) async fn record_media_delivery(
    pool: &SqlitePool,
    chat_id: ChatId,
    url: &Url,
    report: &DeliveryReport,
    trigger_message_id: Option<i32>,
    thread_id: Option<i32>,
) {
    let Some(kind) = report.first_kind else {
        return;
    };
    let label = match kind {
        MediaKind::Video => "видео",
        MediaKind::Photo => "фото",
        MediaKind::Audio => "аудио",
        MediaKind::Document => "файл",
    };
    let mut clean = url.clone();
    clean.set_query(None);
    clean.set_fragment(None);
    let n = report.delivered;
    let summary = if n > 1 {
        format!("[отправил {label} ({n} шт.) по ссылке {clean}]")
    } else {
        format!("[отправил {label} по ссылке {clean}]")
    };
    drop(
        record_message(
            pool,
            RecordMessage::new(chat_id, 0, "максут", "assistant", &summary)
                .with_message_id(report.first_message_id)
                .with_thread_id(thread_id)
                .with_dialogue_links(report.first_reply_to_message_id, trigger_message_id),
        )
        .await,
    );
}

/// Whether two kinds may sit in the same album.
pub(crate) fn album_compatible(first: MediaKind, next: MediaKind) -> bool {
    first == next
        || matches!(
            (first, next),
            (MediaKind::Photo, MediaKind::Video) | (MediaKind::Video, MediaKind::Photo)
        )
}

/// Delivers items in contiguous album-compatible groups.
#[tracing::instrument(skip_all, fields(chat_id = target.chat_id.0, items = items.len()))]
pub(crate) async fn deliver_items(
    target: DeliveryTarget<'_>,
    mut items: Vec<DeliveryItem<'_>>,
    max_bytes: u64,
    allow_document_fallback: bool,
    deadline: time::Instant,
) -> DeliveryReport {
    let mut report = DeliveryReport::new();
    if !allow_document_fallback {
        report.cached_items = None;
    }
    let mut start = 0;
    while let Some(head) = items.get(start) {
        if head.input.is_none() {
            start = start.saturating_add(1);
            continue;
        }
        let kind = head.kind;
        let mut end = start.saturating_add(1);
        while end.saturating_sub(start) < 10 {
            let Some(next) = items.get(end) else {
                break;
            };
            if next.input.is_none() || !album_compatible(kind, next.kind) {
                break;
            }
            end = end.saturating_add(1);
        }
        let Some(group) = items.get_mut(start..end) else {
            break;
        };
        let failed = if group.len() == 1 {
            let Some(item) = group.first_mut() else {
                break;
            };
            deliver_single(
                target,
                &mut report,
                item,
                max_bytes,
                allow_document_fallback,
                deadline,
            )
            .await
        } else {
            deliver_album(target, &mut report, group, kind, max_bytes).await
        };
        if failed {
            break;
        }
        start = end;
    }
    delivery_batch(report.delivered, report.error.is_some());
    report
}

/// Sends one item and records its outcome.
async fn deliver_single(
    target: DeliveryTarget<'_>,
    report: &mut DeliveryReport,
    item: &mut DeliveryItem<'_>,
    max_bytes: u64,
    allow_document_fallback: bool,
    deadline: time::Instant,
) -> bool {
    let Some(input) = item.input.take() else {
        return false;
    };
    let policy = SendPolicy {
        max_bytes,
        allow_document_fallback,
        // Cached `file_id` deliveries are never retried.
        allow_retry: allow_document_fallback,
        deadline,
    };
    match send_single_media_to(target, input, item.kind, &item.caption, policy).await {
        Ok(receipt) => {
            report.push(
                target.chat_id,
                receipt.kind,
                &receipt.message,
                item.description,
            );
            false
        }
        Err(error) => {
            tracing::warn!(reason = %error.reason, "media skipped");
            report.error = Some(error);
            true
        }
    }
}

/// Sends one compatible group as a single album.
async fn deliver_album(
    target: DeliveryTarget<'_>,
    report: &mut DeliveryReport,
    group: &mut [DeliveryItem<'_>],
    kind: MediaKind,
    max_bytes: u64,
) -> bool {
    let mut seen_captions: Vec<String> = Vec::new();
    let media: Vec<_> = group
        .iter_mut()
        .filter_map(|item| {
            let input = item.input.take()?;
            let caption = take(&mut item.caption);
            // An identical caption repeats per item, so only the first copy keeps it.
            let duplicate = seen_captions.contains(&caption);
            if !caption.is_empty() && !duplicate {
                seen_captions.push(caption.clone());
            }
            let effective_caption = if duplicate { String::new() } else { caption };
            Some(match item.kind {
                MediaKind::Photo => {
                    let mut media = InputMediaPhoto::new(input);
                    if !effective_caption.is_empty() {
                        media = media.caption(effective_caption).parse_mode(ParseMode::Html);
                    }
                    InputMedia::Photo(media)
                }
                MediaKind::Video => {
                    let mut media = InputMediaVideo::new(input).supports_streaming(true);
                    if !effective_caption.is_empty() {
                        media = media.caption(effective_caption).parse_mode(ParseMode::Html);
                    }
                    InputMedia::Video(media)
                }
                MediaKind::Audio => {
                    let mut media = InputMediaAudio::new(input);
                    if !effective_caption.is_empty() {
                        media = media.caption(effective_caption).parse_mode(ParseMode::Html);
                    }
                    InputMedia::Audio(media)
                }
                MediaKind::Document => {
                    let mut media = InputMediaDocument::new(input);
                    if !effective_caption.is_empty() {
                        media = media.caption(effective_caption).parse_mode(ParseMode::Html);
                    }
                    InputMedia::Document(media)
                }
            })
        })
        .collect();
    let expected = group.len();
    let mut request = target
        .bot
        .send_media_group(target.chat_id, media)
        .disable_notification(true);
    if let Some(thread_id) = target.thread_id {
        request = request.message_thread_id(ThreadId(MessageId(thread_id)));
    }
    match request.await {
        Ok(messages) if messages.len() == expected => {
            for (item, message) in group.iter().zip(messages) {
                report.push(target.chat_id, item.kind, &message, item.description);
            }
            false
        }
        Ok(_) => {
            tracing::warn!(kind = ?kind, items = expected, "album response invalid");
            // A successful but unexpected response may already have delivered the album.
            report.error = Some(DeliveryError {
                reason: "Telegram вернул некорректный ответ на отправку альбома.".into(),
                diagnostic: FailureDiagnostic::new("delivery", "Invalid response"),
                invalid_cached_file: false,
                permanent_chat_failure: false,
            });
            true
        }
        Err(error) => {
            report.error = Some(DeliveryError::request(&error, max_bytes));
            true
        }
    }
}

/// Prepares and delivers the files of a fresh download.
#[tracing::instrument(skip_all, fields(chat_id = target.chat_id.0, items = result.selection.files.len()))]
pub(crate) async fn deliver_fresh(
    target: DeliveryTarget<'_>,
    result: &DownloadResult,
    sender: &User,
    url: &Url,
    max_bytes: u64,
    deadline: time::Instant,
) -> DeliveryReport {
    let description = |file: &MediaFile| {
        let found = result
            .file_descriptions
            .iter()
            .find(|(path, _)| path == &file.path);
        found
            .map(|(_, text)| text.as_str())
            .or(result.description.as_deref())
    };
    let mut report = DeliveryReport::new();
    // A one-item publication uses the same preparation and singleton upload entry point.
    if let [file] = result.selection.files.as_slice() {
        let file_description = description(file);
        let caption = match media_caption(sender, url, file_description) {
            Ok(caption) => caption,
            Err(reason) => {
                report.error = Some(DeliveryError {
                    reason: reason.into(),
                    diagnostic: FailureDiagnostic::new("caption", "Caption too long"),
                    invalid_cached_file: false,
                    permanent_chat_failure: false,
                });
                return report;
            }
        };
        match send_media_to(target, file, &caption, max_bytes, deadline).await {
            Ok(receipt) => report.push(
                target.chat_id,
                receipt.kind,
                &receipt.message,
                file_description,
            ),
            Err(error) => report.error = Some(error),
        }
        return report;
    }
    let mut items = Vec::with_capacity(result.selection.files.len());
    let mut converted = Vec::new();
    let mut preparation_error = None;
    for file in &result.selection.files {
        let file_description = description(file);
        let caption = match media_caption(sender, url, file_description) {
            Ok(caption) => caption,
            Err(reason) => {
                report.error = Some(DeliveryError {
                    reason: reason.into(),
                    diagnostic: FailureDiagnostic::new("caption", "Caption too long"),
                    invalid_cached_file: false,
                    permanent_chat_failure: false,
                });
                return report;
            }
        };
        match prepare_media(file, max_bytes, deadline).await {
            Ok(prepared) => {
                items.push(DeliveryItem {
                    input: Some(prepared.input),
                    kind: prepared.kind,
                    caption,
                    description: file_description,
                });
                if let Some(output) = prepared.converted {
                    converted.push(output);
                }
            }
            Err(error) => {
                tracing::warn!(reason = %error.reason, "media preparation failed");
                preparation_error = Some(error);
            }
        }
    }
    // All conversion guards remain live while contiguous compatibility batches are uploaded.
    let mut batch_report = deliver_items(target, items, max_bytes, true, deadline).await;
    drop(converted);
    if batch_report.error.is_none() {
        batch_report.error = preparation_error;
    }
    batch_report
}
