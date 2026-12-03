use crate::retryable;
use crate::rich_message::delivery_failure;
use crate::*;
use core::mem::take;
use teloxide::types::User;

#[derive(Debug)]
pub(crate) struct DeliveryError {
    pub(crate) reason: String,
    pub(crate) diagnostic: FailureDiagnostic,
    pub(crate) invalid_cached_file: bool,
}

impl DeliveryError {
    pub(crate) fn request(error: teloxide::RequestError, max_bytes: u64) -> Self {
        Self {
            reason: user_errors::request_message(&error, max_bytes),
            diagnostic: user_errors::request_diagnostic(&error),
            invalid_cached_file: user_errors::invalid_cached_file(&error),
        }
    }

    pub(crate) fn preparation(reason: String) -> Self {
        Self {
            reason,
            diagnostic: FailureDiagnostic::new("preparation", "Media preparation failed"),
            invalid_cached_file: false,
        }
    }
}

pub(crate) struct DeliveryReceipt {
    pub(crate) kind: MediaKind,
    pub(crate) message: Message,
}

pub(crate) struct PreparedFile {
    pub(crate) input: InputFile,
    pub(crate) kind: MediaKind,
    pub(crate) converted: Option<tempfile::TempPath>,
}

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

pub(crate) struct SendPolicy {
    pub(crate) max_bytes: u64,
    pub(crate) allow_document_fallback: bool,
    /// Cached `file_id` deliveries keep the documented cache rule: a network
    /// failure is ambiguous and is not retried.
    pub(crate) allow_retry: bool,
    /// Latest moment a retry or network-failure fallback may start. Callers
    /// without a media deadline pass `now + telegram.request_timeout_secs`, so
    /// a flaky video cannot hold one of the two download permits beyond one
    /// media deadline.
    pub(crate) deadline: time::Instant,
}

pub(crate) async fn send_single_media(
    bot: &Bot,
    chat_id: ChatId,
    input: InputFile,
    kind: MediaKind,
    caption: &str,
    policy: SendPolicy,
) -> Result<DeliveryReceipt, DeliveryError> {
    let fallback_input = (policy.allow_document_fallback
        && matches!(kind, MediaKind::Photo | MediaKind::Audio | MediaKind::Video))
    .then(|| input.clone());
    // Only a fresh video may be replayed after a network failure; a cached
    // `file_id` and other kinds take one shot, so their budget is empty.
    let retry_deadline = if kind == MediaKind::Video && policy.allow_retry {
        policy.deadline
    } else {
        time::Instant::now()
    };
    let started = time::Instant::now();
    match send_kind_once(retry_deadline, bot, chat_id, &input, kind, caption).await {
        Ok(message) => Ok(DeliveryReceipt { kind, message }),
        Err(failure) => {
            let elapsed = started.elapsed();
            let ambiguous = failure.ambiguous;
            let error = failure.error;
            if ambiguous {
                tracing::error!(kind = ?kind, "media send outcome unknown, not retrying");
                return Err(DeliveryError::request(error, policy.max_bytes));
            }
            let fallback = fallback_input.filter(|_| {
                user_errors::rejected_media_upload(&error)
                    || (kind == MediaKind::Video
                        && user_errors::upload_retry(&error)
                        && time::Instant::now() + elapsed < policy.deadline)
            });
            if let Some(document_input) = fallback {
                tracing::warn!(kind = ?kind, "media upload failed, sending as document");
                return bot
                    .send_document(chat_id, document_input)
                    .caption(caption)
                    .parse_mode(ParseMode::Html)
                    .disable_notification(true)
                    .await
                    .map(|message| DeliveryReceipt {
                        kind: MediaKind::Document,
                        message,
                    })
                    .map_err(|send_error| DeliveryError::request(send_error, policy.max_bytes));
            }
            tracing::error!(kind = ?kind, "media send failed");
            Err(DeliveryError::request(error, policy.max_bytes))
        }
    }
}

#[retryable(plan = Delivery, at_most_once)]
async fn send_kind_once(
    ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: ChatId,
    input: &InputFile,
    kind: MediaKind,
    caption: &str,
) -> Result<Message, AttemptFailure<teloxide::RequestError>> {
    let started = time::Instant::now();
    let result = send_kind(bot, chat_id, InputFile::clone(input), kind, caption)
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
    let retry_fits = time::Instant::now() + started.elapsed() + wait < ctx.deadline;
    if failure.decision == RetryDecision::Retry && !retry_fits {
        return Err(AttemptFailure::stop(failure.error, failure.detail));
    }
    Err(failure)
}

async fn send_kind(
    bot: &Bot,
    chat_id: ChatId,
    input: InputFile,
    kind: MediaKind,
    caption: &str,
) -> Result<Message, teloxide::RequestError> {
    match kind {
        MediaKind::Photo => {
            bot.send_photo(chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true)
                .await
        }
        MediaKind::Video => {
            bot.send_video(chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .supports_streaming(true)
                .disable_notification(true)
                .await
        }
        MediaKind::Audio => {
            bot.send_audio(chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true)
                .await
        }
        MediaKind::Document => {
            bot.send_document(chat_id, input)
                .caption(caption)
                .parse_mode(ParseMode::Html)
                .disable_notification(true)
                .await
        }
    }
}

pub(crate) async fn send_media(
    bot: &Bot,
    chat_id: ChatId,
    file: &MediaFile,
    caption: &str,
    max_bytes: u64,
    deadline: time::Instant,
) -> Result<DeliveryReceipt, DeliveryError> {
    let prepared = prepare_media(file, max_bytes, deadline).await?;
    // The converted TempPath remains owned here until the upload has completed.
    let receipt = send_single_media(
        bot,
        chat_id,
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

pub(crate) struct DeliveryItem<'a> {
    pub(crate) input: Option<InputFile>,
    pub(crate) kind: MediaKind,
    pub(crate) caption: String,
    pub(crate) description: Option<&'a str>,
}

pub(crate) struct DeliveryReport {
    pub(crate) delivered: usize,
    pub(crate) first_kind: Option<MediaKind>,
    pub(crate) first_message_id: Option<i32>,
    pub(crate) cached_items: Option<Vec<CachedMedia>>,
    pub(crate) error: Option<DeliveryError>,
}

impl DeliveryReport {
    pub(crate) fn new() -> Self {
        Self {
            delivered: 0,
            first_kind: None,
            first_message_id: None,
            cached_items: Some(Vec::new()),
            error: None,
        }
    }

    pub(crate) fn push(&mut self, kind: MediaKind, message: Message, description: Option<&str>) {
        self.delivered += 1;
        self.first_kind.get_or_insert(kind);
        self.first_message_id.get_or_insert(message.id.0);
        let file_id = match kind {
            MediaKind::Photo => message
                .photo()
                .and_then(|photos| {
                    photos
                        .iter()
                        .max_by_key(|photo| u64::from(photo.width) * u64::from(photo.height))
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
                let mut units = 0;
                text.chars()
                    .take_while(|ch| {
                        units += ch.len_utf16();
                        units <= 1024
                    })
                    .collect()
            }),
        });
    }
}

pub(crate) async fn record_media_delivery(
    pool: &SqlitePool,
    chat_id: ChatId,
    url: &Url,
    report: &DeliveryReport,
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
                .with_message_id(report.first_message_id),
        )
        .await,
    );
}

pub(crate) fn album_compatible(first: MediaKind, next: MediaKind) -> bool {
    first == next
        || matches!(
            (first, next),
            (MediaKind::Photo, MediaKind::Video) | (MediaKind::Video, MediaKind::Photo)
        )
}

#[tracing::instrument(skip_all, fields(chat_id = chat_id.0, items = items.len()))]
pub(crate) async fn deliver_items(
    bot: &Bot,
    chat_id: ChatId,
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
            start += 1;
            continue;
        }
        let kind = head.kind;
        let mut end = start + 1;
        while end - start < 10 {
            let Some(next) = items.get(end) else {
                break;
            };
            if next.input.is_none() || !album_compatible(kind, next.kind) {
                break;
            }
            end += 1;
        }
        let Some(group) = items.get_mut(start..end) else {
            break;
        };
        let failed = match group {
            [item] => {
                let Some(input) = item.input.take() else {
                    start = end;
                    continue;
                };
                match send_single_media(
                    bot,
                    chat_id,
                    input,
                    item.kind,
                    &item.caption,
                    SendPolicy {
                        max_bytes,
                        allow_document_fallback,
                        // Cached `file_id` deliveries are never retried.
                        allow_retry: allow_document_fallback,
                        deadline,
                    },
                )
                .await
                {
                    Ok(receipt) => {
                        report.push(receipt.kind, receipt.message, item.description);
                        false
                    }
                    Err(error) => {
                        tracing::warn!(reason = %error.reason, "media skipped");
                        report.error = Some(error);
                        true
                    }
                }
            }
            _ => {
                let mut seen_captions: Vec<String> = Vec::new();
                let media: Vec<_> = group
                    .iter_mut()
                    .filter_map(|item| {
                        let input = item.input.take()?;
                        let caption = take(&mut item.caption);
                        // Telegram shows per-item album captions, so a shared attribution block
                        // would repeat once per image. Keep each distinct caption, but attach an
                        // already-delivered identical caption only to its first album item.
                        let duplicate = seen_captions.contains(&caption);
                        if !caption.is_empty() && !duplicate {
                            seen_captions.push(caption.clone());
                        }
                        let effective_caption = if duplicate { String::new() } else { caption };
                        Some(match item.kind {
                            MediaKind::Photo => {
                                let mut media = InputMediaPhoto::new(input);
                                if !effective_caption.is_empty() {
                                    media = media
                                        .caption(effective_caption)
                                        .parse_mode(ParseMode::Html);
                                }
                                InputMedia::Photo(media)
                            }
                            MediaKind::Video => {
                                let mut media =
                                    InputMediaVideo::new(input).supports_streaming(true);
                                if !effective_caption.is_empty() {
                                    media = media
                                        .caption(effective_caption)
                                        .parse_mode(ParseMode::Html);
                                }
                                InputMedia::Video(media)
                            }
                            MediaKind::Audio => {
                                let mut media = InputMediaAudio::new(input);
                                if !effective_caption.is_empty() {
                                    media = media
                                        .caption(effective_caption)
                                        .parse_mode(ParseMode::Html);
                                }
                                InputMedia::Audio(media)
                            }
                            MediaKind::Document => {
                                let mut media = InputMediaDocument::new(input);
                                if !effective_caption.is_empty() {
                                    media = media
                                        .caption(effective_caption)
                                        .parse_mode(ParseMode::Html);
                                }
                                InputMedia::Document(media)
                            }
                        })
                    })
                    .collect();
                let expected = group.len();
                match bot
                    .send_media_group(chat_id, media)
                    .disable_notification(true)
                    .await
                {
                    Ok(messages) if messages.len() == expected => {
                        for (item, message) in group.iter().zip(messages) {
                            report.push(item.kind, message, item.description);
                        }
                        false
                    }
                    Ok(_) => {
                        tracing::warn!(kind = ?kind, items = expected, "album response invalid");
                        // A successful but unexpected response may already have delivered the album.
                        report.error = Some(DeliveryError {
                            reason: "Telegram вернул некорректный ответ на отправку альбома."
                                .into(),
                            diagnostic: FailureDiagnostic::new("delivery", "Invalid response"),
                            invalid_cached_file: false,
                        });
                        true
                    }
                    Err(error) => {
                        report.error = Some(DeliveryError::request(error, max_bytes));
                        true
                    }
                }
            }
        };
        if failed {
            break;
        }
        start = end;
    }
    delivery_batch(report.delivered, report.error.is_some());
    report
}

#[tracing::instrument(skip_all, fields(chat_id = chat_id.0, items = result.selection.files.len()))]
pub(crate) async fn deliver_fresh(
    bot: &Bot,
    chat_id: ChatId,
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
                });
                return report;
            }
        };
        match send_media(bot, chat_id, file, &caption, max_bytes, deadline).await {
            Ok(receipt) => report.push(receipt.kind, receipt.message, file_description),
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
    let mut batch_report = deliver_items(bot, chat_id, items, max_bytes, true, deadline).await;
    if batch_report.error.is_none() {
        batch_report.error = preparation_error;
    }
    batch_report
}
