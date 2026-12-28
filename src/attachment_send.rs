use crate::attachment_image::{
    AttachmentErrorKind, AttachmentFetcher, PreparedAttachment, prepare,
};
use crate::bounded_fetch::fetch;
use crate::delivery::{DeliveryTarget, SendPolicy, send_single_media_to};
use crate::dialogue_action::ActionAnchor;
use crate::fetch_error::FetchCategory;
use crate::log_fields::{content_kind, elapsed_ms};
use crate::media::MediaKind;
use crate::prelude::*;
use crate::reply_target::TargetError;
use crate::research_attachments::ResearchAttachment;
use crate::torrent_providers::download_cookie;
use std::io::ErrorKind;
use tokio::fs as tokio_fs;

/// `Accept` header for attachment downloads: any type may be delivered as a file.
const ACCEPT: &str = "*/*";

/// How many attachments of one reply were delivered and how many failed.
#[derive(Default)]
pub(crate) struct AttachmentReport {
    /// Attachments uploaded successfully.
    pub sent: usize,
    /// Attachments that failed at any stage.
    pub failed: usize,
    /// Whether Telegram permanently rejected the target chat.
    pub permanent_failure: bool,
    /// Confirmed Telegram id of the first uploaded attachment.
    pub first_message_id: Option<i32>,
}

/// A file this delivery owns: `path` is a temp file removed exactly once, after
/// the upload succeeded and after every failure that got this far.
pub(crate) struct ResolvedAttachment {
    /// Temp file holding the upload bytes.
    pub path: PathBuf,
    /// Media kind used for the upload.
    pub kind: MediaKind,
    /// File name shown in chat.
    pub filename: String,
    /// Host the file came from, never its query string.
    pub host: Option<String>,
    /// Request path of the accepted file, never its query string.
    pub url_path: Option<String>,
    /// Size of the file when known.
    pub bytes: Option<u64>,
    /// `prepared` when `read_url` already downloaded the file, `delivery` when
    /// the delivery-time detector fetched it, `direct` for the byte-for-byte
    /// non-image path.
    pub source: &'static str,
}

/// Why one attachment failed: the static fields a log may carry, plus the one
/// sentence a chat participant could read.
pub(crate) struct AttachmentFailure {
    /// Pipeline stage that failed.
    pub stage: &'static str,
    /// Retry class of the failure.
    pub category: &'static str,
    /// Sentence shown to a chat participant.
    pub reason: String,
    /// Host the failure came from, never its query string.
    pub host: Option<String>,
    /// Path the failure came from, never its query string.
    pub path: Option<String>,
    /// HTTP status when the failure came from a response.
    pub status: Option<u16>,
    /// Wait the server asked for, or what is left of it, when known.
    pub retry_after: Option<Duration>,
    /// Response media type when the failure came from a rejected body.
    pub content_kind: Option<&'static str>,
    /// Attempt number when the failing stage counts its own attempts.
    pub attempt: Option<u32>,
}

impl AttachmentFailure {
    /// Builds a failure with no coordinates and no attempt number yet.
    fn new(stage: &'static str, category: &'static str, reason: impl Into<String>) -> Self {
        Self {
            stage,
            category,
            reason: reason.into(),
            host: None,
            path: None,
            status: None,
            retry_after: None,
            content_kind: None,
            attempt: None,
        }
    }
}

/// Removes prepared files when a reply is dropped before delivery (a PASS
/// branch or an error return). Delivery removes its own file after the upload.
pub(crate) async fn cleanup(attachments: &[ResearchAttachment]) {
    for attachment in attachments {
        if let Some(prepared) = &attachment.prepared {
            drop(tokio_fs::remove_file(&prepared.path).await);
        }
    }
}

/// One file per attachment, each independently bounded and each failure
/// reported: a rejected tracker file must not swallow the rest of the reply.
pub(crate) async fn send(
    bot: &Bot,
    chat_id: ChatId,
    attachments: &[ResearchAttachment],
    fetcher: &dyn AttachmentFetcher,
) -> AttachmentReport {
    send_all(bot, chat_id, None, attachments, fetcher).await
}

/// Interactive attachments keep the turn's verified anchor and topic.
pub(crate) async fn send_interactive(
    bot: &Bot,
    anchor: &ActionAnchor,
    pool: &SqlitePool,
    attachments: &[ResearchAttachment],
    fetcher: &dyn AttachmentFetcher,
) -> AttachmentReport {
    send_all(
        bot,
        anchor.chat_id,
        Some(InteractiveUpload { anchor, pool }),
        attachments,
        fetcher,
    )
    .await
}

/// Anchor and archive used to revalidate the destination of each upload.
#[derive(Clone, Copy)]
struct InteractiveUpload<'upload> {
    /// Turn anchor supplying the reply target and topic.
    anchor: &'upload ActionAnchor,
    /// Pool used to revalidate the anchor before each upload.
    pool: &'upload SqlitePool,
}

/// Delivers every attachment and summarizes the outcomes.
async fn send_all(
    bot: &Bot,
    chat_id: ChatId,
    interactive: Option<InteractiveUpload<'_>>,
    attachments: &[ResearchAttachment],
    fetcher: &dyn AttachmentFetcher,
) -> AttachmentReport {
    let mut report = AttachmentReport::default();
    if attachments.is_empty() {
        return report;
    }
    let dir = PathBuf::from(&config().paths.download_dir);
    if tokio_fs::create_dir_all(&dir).await.is_err() {
        tracing::warn!(count = attachments.len(), "attachment dir unavailable");
        report.failed = attachments.len();
        return report;
    }
    tracing::debug!(count = attachments.len(), "attachments started");
    for (index, attachment) in attachments.iter().enumerate() {
        match send_one(bot, chat_id, interactive, &dir, index, attachment, fetcher).await {
            Ok(message_id) => {
                report.sent = report.sent.saturating_add(1);
                if report.first_message_id.is_none() {
                    report.first_message_id = Some(message_id);
                }
            }
            Err(SendFailure::ChatUnavailable) => {
                report.failed = report.failed.saturating_add(1);
                report.permanent_failure = true;
            }
            Err(SendFailure::Other) => report.failed = report.failed.saturating_add(1),
        }
    }
    report
}

/// Bot API `sendPhoto` caps a photo at 10 MB; a bigger image is delivered as a
/// document so the original bytes still arrive instead of a failed upload.
const TELEGRAM_PHOTO_MAX_BYTES: u64 = 10_000_000;

/// The delivery kind differs from the attachment kind for a large image:
/// Telegram refuses it as a photo, and the original is not downscaled for
/// delivery.
pub(crate) const fn delivery_kind(kind: MediaKind, bytes: Option<u64>) -> MediaKind {
    match (kind, bytes) {
        (MediaKind::Photo, Some(photo_bytes)) if photo_bytes > TELEGRAM_PHOTO_MAX_BYTES => {
            MediaKind::Document
        }
        _ => kind,
    }
}

/// Whether one attachment failure permanently rejected the target chat.
enum SendFailure {
    /// Telegram rejected the chat itself.
    ChatUnavailable,
    /// The attachment failed for a non-permanent reason.
    Other,
}

/// Resolves and uploads one attachment, logging either outcome.
///
/// # Errors
///
/// Returns the failure class when resolution or the upload fails.
async fn send_one(
    bot: &Bot,
    chat_id: ChatId,
    interactive: Option<InteractiveUpload<'_>>,
    dir: &Path,
    index: usize,
    attachment: &ResearchAttachment,
    fetcher: &dyn AttachmentFetcher,
) -> Result<i32, SendFailure> {
    let started = time::Instant::now();
    let kind = attachment.kind();
    let resolved = match resolve_attachment(dir, index, attachment, fetcher).await {
        Ok(resolved) => resolved,
        Err(failure) => {
            log_resolve_failure(index, kind, &failure, started);
            return Err(SendFailure::Other);
        }
    };
    let target = match interactive {
        Some(upload) => match upload.anchor.destination(upload.pool).await {
            Ok(destination) => DeliveryTarget {
                bot,
                chat_id,
                thread_id: destination.thread_id,
                reply_to: Some(destination.reply_to),
                allow_missing: destination.allow_missing,
            },
            Err(error) => {
                log_target_failure(index, &resolved, error, started);
                remove_temp(&resolved.path).await;
                return Err(SendFailure::Other);
            }
        },
        None => DeliveryTarget {
            bot,
            chat_id,
            thread_id: None,
            reply_to: None,
            allow_missing: false,
        },
    };
    let (_, max_bytes) = byte_cap();
    let send_kind = delivery_kind(resolved.kind, resolved.bytes);
    let budget = Duration::from_secs(config().telegram.request_timeout_secs);
    let deadline = time::Instant::now()
        .checked_add(budget)
        .unwrap_or_else(time::Instant::now);
    let sent = send_single_media_to(
        target,
        InputFile::file(resolved.path.clone()).file_name(resolved.filename.clone()),
        send_kind,
        "",
        SendPolicy {
            max_bytes,
            allow_document_fallback: true,
            allow_retry: true,
            deadline,
        },
    )
    .await;
    remove_temp(&resolved.path).await;
    match sent {
        Ok(receipt) => {
            log_delivered(index, send_kind, &resolved, started);
            Ok(receipt.message.id.0)
        }
        Err(error) => {
            log_upload_failure(
                index,
                send_kind,
                &resolved,
                (error.diagnostic.stage, error.diagnostic.detail),
                error.reason.as_str(),
                started,
            );
            Err(if error.permanent_chat_failure {
                SendFailure::ChatUnavailable
            } else {
                SendFailure::Other
            })
        }
    }
}

/// Logs a pre-upload failure with its request coordinates.
fn log_resolve_failure(
    index: usize,
    kind: MediaKind,
    failure: &AttachmentFailure,
    started: time::Instant,
) {
    tracing::warn!(
        index,
        kind = ?kind,
        host = failure.host.as_deref(),
        path = failure.path.as_deref(),
        stage = failure.stage,
        category = failure.category,
        reason = failure.reason.as_str(),
        status = failure.status,
        retry_after = ?failure.retry_after,
        content_kind = failure.content_kind,
        attempt = failure.attempt,
        elapsed_ms = elapsed_ms(started),
        bytes = None::<u64>,
        "attachment failed"
    );
}

/// Logs a failed target recheck before upload.
fn log_target_failure(
    index: usize,
    resolved: &ResolvedAttachment,
    error: TargetError,
    started: time::Instant,
) {
    tracing::warn!(
        index,
        kind = ?resolved.kind,
        host = resolved.host.as_deref(),
        path = resolved.url_path.as_deref(),
        stage = "validate",
        category = "target_unavailable",
        reason = error.message(),
        source = resolved.source,
        elapsed_ms = elapsed_ms(started),
        bytes = resolved.bytes,
        "attachment failed"
    );
}

/// Logs a successful upload.
fn log_delivered(
    index: usize,
    send_kind: MediaKind,
    resolved: &ResolvedAttachment,
    started: time::Instant,
) {
    tracing::debug!(
        index,
        kind = ?send_kind,
        host = resolved.host.as_deref(),
        path = resolved.url_path.as_deref(),
        stage = "upload",
        status = "ok",
        source = resolved.source,
        elapsed_ms = elapsed_ms(started),
        bytes = resolved.bytes,
        "attachment delivered"
    );
}

/// Logs a failed upload with the diagnostic the delivery layer reports.
fn log_upload_failure(
    index: usize,
    send_kind: MediaKind,
    resolved: &ResolvedAttachment,
    (stage, category): (&'static str, &'static str),
    reason: &str,
    started: time::Instant,
) {
    tracing::warn!(
        index,
        kind = ?send_kind,
        host = resolved.host.as_deref(),
        path = resolved.url_path.as_deref(),
        stage,
        category,
        reason,
        status = None::<u16>,
        attempt = Some(1_u32),
        source = resolved.source,
        elapsed_ms = elapsed_ms(started),
        bytes = resolved.bytes,
        "attachment failed"
    );
}

/// Everything that happens before the upload.
///
/// A prepared attachment already paid for its download in the image detector,
/// so it must not be fetched again; a photo the detector never resolved is the
/// only kind that may turn into a prepared one here, because every other format
/// is delivered byte-for-byte from the source URL.
///
/// # Errors
///
/// Returns the stage and reason of the first failing step.
pub(crate) async fn resolve_attachment(
    dir: &Path,
    index: usize,
    attachment: &ResearchAttachment,
    fetcher: &dyn AttachmentFetcher,
) -> Result<ResolvedAttachment, Box<AttachmentFailure>> {
    if let Some(prepared) = &attachment.prepared {
        let name = prepared.display_name(&attachment.filename);
        return Ok(from_prepared(prepared, &name, "prepared"));
    }
    let mut url = Url::parse(&attachment.url).map_err(|error| {
        tracing::debug!(%error, "invalid attachment url");
        Box::new(AttachmentFailure::new(
            "validate",
            "invalid_url",
            "ссылка невалидна",
        ))
    })?;
    url.set_fragment(None);
    let (cap, _) = byte_cap();
    if attachment.kind() == MediaKind::Photo {
        return prepare_photo(fetcher, url, cap, dir, &attachment.filename).await;
    }
    fetch_and_store(
        url,
        cap,
        dir,
        index,
        attachment.kind(),
        &attachment.filename,
    )
    .await
}

/// Downloads a photo through the image detector and reports its temp file.
///
/// # Errors
///
/// Returns the detector's failure with the stage and reason it produced.
async fn prepare_photo(
    fetcher: &dyn AttachmentFetcher,
    url: Url,
    cap: usize,
    dir: &Path,
    filename: &str,
) -> Result<ResolvedAttachment, Box<AttachmentFailure>> {
    let budget = Duration::from_secs(config().read_url.total_timeout_secs);
    let deadline = time::Instant::now()
        .checked_add(budget)
        .unwrap_or_else(time::Instant::now);
    let prepared = prepare(fetcher, url, cap, dir, deadline, None, None)
        .await
        .map_err(|error| {
            Box::new(AttachmentFailure {
                stage: match error.kind {
                    AttachmentErrorKind::Io => "write",
                    AttachmentErrorKind::Fetch
                    | AttachmentErrorKind::NotImage
                    | AttachmentErrorKind::TooLarge
                    | AttachmentErrorKind::NoCandidate => "fetch",
                },
                category: error.category(),
                reason: error.user_reason(),
                host: error.host,
                path: error.path,
                status: error.status,
                retry_after: error.retry_after,
                content_kind: error.content_kind,
                // The retry budget lives in `bounded_fetch`, so the caller
                // cannot count the requests the detector made.
                attempt: None,
            })
        })?;
    let name = prepared.display_name(filename);
    Ok(from_prepared(&prepared, &name, "delivery"))
}

/// Fetches a non-image attachment byte-for-byte and writes its temp file.
///
/// # Errors
///
/// Returns a failure for a missing tracker cookie, a failed fetch, markup
/// instead of a file, or a write error.
async fn fetch_and_store(
    url: Url,
    cap: usize,
    dir: &Path,
    index: usize,
    kind: MediaKind,
    filename: &str,
) -> Result<ResolvedAttachment, Box<AttachmentFailure>> {
    let host = url.host_str().map(str::to_owned);
    let url_path = Some(url.path().to_owned());
    // A `.torrent` lives on the tracker that produced the hit and needs that
    // tracker's session; any other host resolves to no cookie.
    let cookie = download_cookie(&url).await.map_err(|reason| {
        Box::new(AttachmentFailure {
            stage: "fetch",
            category: "cookie",
            reason,
            host: host.clone(),
            path: url_path.clone(),
            status: None,
            retry_after: None,
            content_kind: None,
            attempt: Some(1),
        })
    })?;
    let downloaded = fetch(url, ACCEPT, cookie.as_deref(), cap)
        .await
        .map_err(|error| {
            let reason = error.user_reason();
            Box::new(AttachmentFailure {
                stage: "fetch",
                category: fetch_category(error.category),
                reason,
                host: error.host.or(host),
                path: error.path.or(url_path),
                status: error.status,
                retry_after: error.retry_after,
                content_kind: None,
                // The retry budget of `fetch` is internal, so the request count
                // of a failed fetch is not observable from here.
                attempt: None,
            })
        })?;
    reject_markup(&downloaded.content_type).map_err(|reason| {
        Box::new(AttachmentFailure {
            stage: "validate",
            category: "markup",
            reason,
            host: downloaded.host.clone(),
            path: downloaded.path.clone(),
            status: None,
            retry_after: None,
            content_kind: Some(content_kind(&downloaded.content_type)),
            attempt: Some(1),
        })
    })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let path = dir.join(format!("attach-{stamp}-{index}-{filename}"));
    if tokio_fs::write(&path, &downloaded.body).await.is_err() {
        drop(tokio_fs::remove_file(&path).await);
        return Err(Box::new(AttachmentFailure {
            stage: "write",
            category: "io",
            reason: "файл не сохранён".to_owned(),
            host: downloaded.host,
            path: downloaded.path,
            status: None,
            retry_after: None,
            content_kind: None,
            attempt: Some(1),
        }));
    }
    Ok(ResolvedAttachment {
        path,
        kind,
        filename: filename.to_owned(),
        host: downloaded.host,
        url_path: downloaded.path,
        bytes: u64::try_from(downloaded.body.len()).ok(),
        source: "direct",
    })
}

/// Reuses the temp file the image detector already wrote.
fn from_prepared(
    prepared: &PreparedAttachment,
    display_name: &str,
    source: &'static str,
) -> ResolvedAttachment {
    ResolvedAttachment {
        path: prepared.path.clone(),
        kind: prepared.kind,
        filename: display_name.to_owned(),
        host: prepared.host.clone(),
        url_path: prepared.url_path.clone(),
        bytes: Some(prepared.bytes),
        source,
    }
}

/// The temp file is owned by this delivery alone, so exactly one call site
/// removes it. A failed unlink leaks one file; it must not turn an attachment
/// that was already delivered into a failure.
async fn remove_temp(path: &Path) {
    if let Err(error) = tokio_fs::remove_file(path).await
        && error.kind() != ErrorKind::NotFound
    {
        tracing::debug!(kind = ?error.kind(), "attachment temp file not removed");
    }
}

/// One byte cap for the download and the upload: the smaller of the configured
/// attachment cap and what the Bot API accepts.
fn byte_cap() -> (usize, u64) {
    let max_bytes = config()
        .research
        .attachment_max_bytes
        .min(config().telegram.file_limit_bytes);
    (usize::try_from(max_bytes).unwrap_or(usize::MAX), max_bytes)
}

/// Maps a fetch category to the short label used in attachment logs.
const fn fetch_category(category: FetchCategory) -> &'static str {
    match category {
        FetchCategory::Http => "http",
        FetchCategory::Timeout => "timeout",
        FetchCategory::Transport => "transport",
        FetchCategory::TooLarge => "too_large",
        FetchCategory::Redirect => "redirect",
        FetchCategory::InvalidUrl => "invalid_url",
    }
}

/// Rejects a body that is a page rather than the promised file.
///
/// A login page, a Cloudflare challenge, or an error page is not the file the
/// release promised: uploading it as `name.torrent` misleads the user.
///
/// # Errors
///
/// Returns the chat-visible reason when `content_type` is `text/*` or XHTML.
pub(crate) fn reject_markup(content_type: &str) -> Result<(), String> {
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if kind.starts_with("text/") || kind == "application/xhtml+xml" {
        return Err("получена страница вместо файла".to_owned());
    }
    Ok(())
}
