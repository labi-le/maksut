use crate::bounded_fetch::{Fetched, fetch_until};
use crate::chat_stub::TurnProgress;
use crate::fetch_error::{FetchCategory, FetchError};
use crate::log_fields::content_kind;
use crate::media::MediaKind;
use crate::prelude::*;
use crate::read_url::validate_url;
use crate::read_url_html::html_is_too_complex;
use crate::tool_progress::ProgressDelay;
use core::pin::Pin;
use core::sync::atomic::{AtomicU64, Ordering};
use std::io::Error;
use tokio::fs;

/// Accepted media type for both the page fetch and the image probe.
const ACCEPT_ANY: &str = "*/*";
/// Candidates accepted from one source before later probes are skipped.
const MAX_CANDIDATES: usize = 3;
/// `img[src]` fallbacks kept when the page exposes no metadata candidate.
const MAX_IMAGE_FALLBACK: usize = 2;
/// Node bound for each DOM selection, so hostile markup cannot force a full scan.
const MAX_SCAN_NODES: usize = 256;
/// Prefix inspected for an HTML signature when the server sends no usable type.
const HTML_SNIFF_BYTES: usize = 512;

/// Distinguishes concurrent attachments written within the same millisecond.
static ATTACHMENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Where the accepted bytes came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentOrigin {
    /// The URL itself served the image.
    Direct,
    /// The image was found inside an HTML page (`og:image` or `img[src]`), so
    /// the bytes are the page's preview, not the file the URL named.
    Page,
}

/// A stored image ready to be attached to a Telegram message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedAttachment {
    /// On-disk path of the saved image.
    pub path: PathBuf,
    /// Telegram media kind the image is sent as.
    pub kind: MediaKind,
    /// Generated file name, extension included.
    pub filename: String,
    /// Host that served the bytes, when the fetcher recorded one.
    pub host: Option<String>,
    /// Request path of the image that was actually accepted, without the query.
    pub url_path: Option<String>,
    /// Size of the saved image in bytes.
    pub bytes: u64,
    /// Whether the URL itself or a page preview supplied the bytes.
    pub origin: AttachmentOrigin,
}

impl PreparedAttachment {
    /// The name Telegram shows.
    ///
    /// A page preview must not borrow the requested
    /// file's name: `wallpaper.jpg` from a GitHub blob page is a social card,
    /// and naming it after the wallpaper makes the bot claim a delivery that
    /// never happened.
    pub(crate) fn display_name(&self, requested: &str) -> String {
        match self.origin {
            AttachmentOrigin::Direct => requested.to_owned(),
            AttachmentOrigin::Page => {
                let stem = requested
                    .rsplit_once('.')
                    .map_or(requested, |(stem, _)| stem)
                    .trim();
                let preview_stem = if stem.is_empty() { "image" } else { stem };
                format!("preview-{preview_stem}.{}", self.extension())
            }
        }
    }

    /// File extension carried by the generated file name.
    fn extension(&self) -> &str {
        self.filename.rsplit('.').next().unwrap_or("jpg")
    }
}

/// Why an attachment fetch failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachmentErrorKind {
    /// The source could not be fetched or answered with an error status.
    Fetch,
    /// The response was not an image and no image candidate could be found.
    NotImage,
    /// The image or page exceeded the byte cap.
    TooLarge,
    /// The accepted image could not be stored on disk.
    Io,
    /// An HTML page exposed no image candidate.
    NoCandidate,
}

/// A failed attachment fetch with the context a reply needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttachmentError {
    /// Classifies the failure for the caller and the log fields.
    pub kind: AttachmentErrorKind,
    /// Host of the request that failed, when known.
    pub host: Option<String>,
    /// Request path of the failing request, when known.
    pub path: Option<String>,
    /// HTTP status reported by the source, when there was one.
    pub status: Option<u16>,
    /// Response content kind used for diagnostics.
    pub content_kind: Option<&'static str>,
    /// Wait the server asked for, or what is left of it, when known.
    pub retry_after: Option<Duration>,
    /// Source detail, already safe to show to the user.
    pub message: String,
}

impl AttachmentError {
    /// User-facing reason for the failure.
    pub(crate) fn user_reason(&self) -> String {
        match self.kind {
            AttachmentErrorKind::Fetch => match self.status {
                Some(401 | 403) => "сайт требует авторизацию".into(),
                Some(404 | 410) => "файл не найден".into(),
                Some(429) => "сайт ограничил запросы".into(),
                _ if !self.message.is_empty() => self.message.clone(),
                _ => "не удалось скачать изображение".into(),
            },
            AttachmentErrorKind::NotImage => "по ссылке не изображение".into(),
            AttachmentErrorKind::TooLarge => "изображение слишком большое".into(),
            AttachmentErrorKind::Io => "не удалось сохранить файл".into(),
            AttachmentErrorKind::NoCandidate => "на странице не найдено изображение".into(),
        }
    }

    /// Stable category label for structured logging.
    pub(crate) const fn category(&self) -> &'static str {
        match self.kind {
            AttachmentErrorKind::Fetch => "fetch",
            AttachmentErrorKind::NotImage => "not_image",
            AttachmentErrorKind::TooLarge => "too_large",
            AttachmentErrorKind::Io => "io",
            AttachmentErrorKind::NoCandidate => "no_candidate",
        }
    }

    /// Maps a fetch failure onto the attachment error classes.
    fn from_fetch(error: FetchError) -> Self {
        let kind = match error.category {
            FetchCategory::TooLarge => AttachmentErrorKind::TooLarge,
            FetchCategory::Http
            | FetchCategory::Timeout
            | FetchCategory::Transport
            | FetchCategory::Redirect
            | FetchCategory::InvalidUrl => AttachmentErrorKind::Fetch,
        };
        Self {
            kind,
            host: error.host,
            path: error.path,
            status: error.status,
            content_kind: None,
            retry_after: error.retry_after,
            message: error.message,
        }
    }

    /// Builds the "not an image" error from a successful-but-wrong response.
    fn not_image(
        host: Option<String>,
        path: Option<String>,
        status: Option<u16>,
        content_type: &str,
    ) -> Self {
        Self {
            kind: AttachmentErrorKind::NotImage,
            host,
            path,
            status,
            content_kind: Some(content_kind(content_type)),
            retry_after: None,
            message: String::new(),
        }
    }

    /// Builds the error used when the attachment budget ran out.
    fn timeout() -> Self {
        Self {
            kind: AttachmentErrorKind::Fetch,
            host: None,
            path: None,
            status: None,
            content_kind: None,
            retry_after: None,
            message: "сайт не ответил вовремя".into(),
        }
    }

    /// Builds the error for a failed disk write.
    fn io(error: &Error) -> Self {
        Self {
            kind: AttachmentErrorKind::Io,
            host: None,
            path: None,
            status: None,
            content_kind: None,
            retry_after: None,
            message: format!("{:?}", error.kind()),
        }
    }
}

/// Image formats the sniffer recognises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageFormat {
    /// JPEG.
    Jpeg,
    /// PNG.
    Png,
    /// `WebP`.
    Webp,
}

impl ImageFormat {
    /// Extension used for the saved image.
    const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }

    /// MIME type of the recognized bytes.
    pub(crate) const fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
        }
    }
}

/// Content sniffing decides; a server label or a file extension is only a hint,
/// and a page can lie about both.
pub(crate) fn sniff_image(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(ImageFormat::Png);
    }
    let webp_magic = bytes.get(8..12).is_some_and(|magic| magic == b"WEBP");
    if bytes.starts_with(b"RIFF") && webp_magic {
        return Some(ImageFormat::Webp);
    }
    None
}

/// MIME type of stored blob bytes, for vision requests.
///
/// The media kind alone cannot tell a WebP sticker from an animated sticker's
/// JPEG thumbnail (both are stored as `sticker`), so the bytes decide whenever
/// the sniffer recognizes them.
pub(crate) fn stored_image_mime(kind: &str, bytes: &[u8]) -> &'static str {
    match sniff_image(bytes) {
        Some(format) => format.mime(),
        None if kind == "sticker" => "image/webp",
        None => "image/jpeg",
    }
}

/// Whether a response is an HTML page rather than an image.
pub(crate) fn looks_like_html(content_type: &str, bytes: &[u8]) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if mime.contains("html") {
        return true;
    }
    let head = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let window = head.get(..head.len().min(HTML_SNIFF_BYTES)).unwrap_or(head);
    let lowered = String::from_utf8_lossy(window).to_ascii_lowercase();
    let trimmed = lowered.trim_start();
    trimmed.starts_with("<!doctype html")
        || trimmed.starts_with("<html")
        || trimmed.starts_with("<head")
}

/// Metadata first, then `image_src`, then a bounded `img[src]` fallback.
///
/// A page with neither metadata nor a recognisable image URL yields nothing,
/// because guessing further turns a page fetch into uncontrolled downloads.
pub(crate) fn image_candidates(html: &str, base: &Url) -> Vec<Url> {
    // An attachment fetch may legally be much larger than a page read; parsing
    // tens of MiB of hostile markup is CPU work, so the reader's page bound
    // stays the ceiling before the DOM is built.
    if html.len() > config().read_url.max_bytes {
        return Vec::new();
    }
    if html_is_too_complex(html) {
        return Vec::new();
    }
    let document = dom_query::Document::from(html);
    let max_chars = config().read_url.max_link_chars;
    let mut ranked: Vec<(u8, String)> = Vec::new();
    for node in document.select("meta").iter().take(MAX_SCAN_NODES) {
        let key = node
            .attr("property")
            .or_else(|| node.attr("name"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let rank = match key.as_str() {
            "og:image" | "og:image:url" | "og:image:secure_url" => 0_u8,
            "twitter:image" | "twitter:image:src" => 1,
            _ => continue,
        };
        if let Some(content) = node.attr("content") {
            ranked.push((rank, content.to_string()));
        }
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    let mut candidates: Vec<Url> = Vec::new();
    for (_, raw) in ranked {
        if let Some(url) = resolve_candidate(&raw, base, max_chars) {
            push_candidate(&mut candidates, url);
        }
        if candidates.len() >= MAX_CANDIDATES {
            return candidates;
        }
    }
    for node in document.select("link").iter().take(MAX_SCAN_NODES) {
        let is_image_src = node
            .attr("rel")
            .unwrap_or_default()
            .split_whitespace()
            .any(|value| value.eq_ignore_ascii_case("image_src"));
        if !is_image_src {
            continue;
        }
        if let Some(href) = node.attr("href")
            && let Some(url) = resolve_candidate(&href, base, max_chars)
        {
            push_candidate(&mut candidates, url);
        }
        if candidates.len() >= MAX_CANDIDATES {
            return candidates;
        }
    }
    if !candidates.is_empty() {
        return candidates;
    }
    for node in document.select("img[src]").iter().take(MAX_SCAN_NODES) {
        let Some(src) = node.attr("src") else {
            continue;
        };
        let Some(url) = resolve_candidate(&src, base, max_chars) else {
            continue;
        };
        if !has_image_extension(url.path()) {
            continue;
        }
        push_candidate(&mut candidates, url);
        if candidates.len() >= MAX_IMAGE_FALLBACK {
            break;
        }
    }
    candidates
}

/// Resolves one raw candidate against the page and rejects unsafe URLs.
fn resolve_candidate(raw: &str, base: &Url, max_chars: usize) -> Option<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(mut url) = base.join(trimmed) else {
        return None;
    };
    url.set_fragment(None);
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().len() > max_chars
        || validate_url(&url).is_err()
    {
        return None;
    }
    Some(url)
}

/// Whether a URL path ends in a known image extension.
fn has_image_extension(path: &str) -> bool {
    let lowered = path.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".webp"]
        .iter()
        .any(|extension| lowered.ends_with(extension))
}

/// Adds a candidate unless it is a duplicate or the list is already full.
fn push_candidate(candidates: &mut Vec<Url>, url: Url) {
    if candidates.len() < MAX_CANDIDATES && !candidates.contains(&url) {
        candidates.push(url);
    }
}

/// Boundary that performs one bounded HTTP fetch for an attachment.
pub(crate) trait AttachmentFetcher: Send + Sync {
    /// Fetches `url` under `cap` bytes and `deadline`.
    fn fetch<'fetch>(
        &'fetch self,
        url: Url,
        accept: &'static str,
        cap: usize,
        deadline: time::Instant,
    ) -> Pin<Box<dyn Future<Output = Result<Fetched, FetchError>> + Send + 'fetch>>;
}

/// Production fetcher backed by the shared bounded HTTP client.
pub(crate) struct HttpAttachmentFetcher;

impl AttachmentFetcher for HttpAttachmentFetcher {
    fn fetch<'fetch>(
        &'fetch self,
        url: Url,
        accept: &'static str,
        cap: usize,
        deadline: time::Instant,
    ) -> Pin<Box<dyn Future<Output = Result<Fetched, FetchError>> + Send + 'fetch>> {
        Box::pin(async move { fetch_until(url, accept, None, cap, deadline).await })
    }
}

/// Validates an attachment URL before any progress phase or fetch starts.
///
/// # Errors
///
/// Returns the mapped fetch error for an unsupported scheme, credentials,
/// forbidden port, or local host.
pub(crate) fn validate_attachment_url(url: &Url) -> Result<(), AttachmentError> {
    validate_url(url).map_err(|error| {
        AttachmentError::from_fetch(
            FetchError::new(FetchCategory::InvalidUrl, error.message()).at(url),
        )
    })
}

/// Fetches an image, following one HTML preview when the URL itself is a page.
///
/// # Errors
///
/// Returns `AttachmentError` when the fetch fails, the bytes are not an
/// image, the page has no usable candidate, or the image cannot be stored.
pub(crate) async fn prepare(
    fetcher: &dyn AttachmentFetcher,
    url: Url,
    cap: usize,
    dir: &Path,
    deadline: time::Instant,
    progress: Option<&TurnProgress>,
    progress_delay: Option<&ProgressDelay>,
) -> Result<PreparedAttachment, AttachmentError> {
    let page = fetcher
        .fetch(url.clone(), ACCEPT_ANY, cap, deadline)
        .await
        .map_err(AttachmentError::from_fetch)?;
    let mut progress_spent = Duration::ZERO;
    let initial_elapsed = format_check_phase(progress, progress_delay).await;
    progress_spent = progress_spent.saturating_add(initial_elapsed);
    let mut effective_deadline = deadline.checked_add(progress_spent).unwrap_or(deadline);
    if let Some(format) = sniff_image(&page.body) {
        return save(&page, format, cap, dir, AttachmentOrigin::Direct).await;
    }
    let page_host = page.host.clone();
    let page_path = page.path.clone();
    if !looks_like_html(&page.content_type, &page.body) {
        return Err(AttachmentError::not_image(
            page_host,
            page_path,
            None,
            &page.content_type,
        ));
    }
    // A page larger than the reader's own byte cap would be parsed only to be
    // discarded by `image_candidates`; refuse it before the lossy copy and the
    // DOM build.
    if page.body.len() > config().read_url.max_bytes {
        return Err(AttachmentError {
            kind: AttachmentErrorKind::NoCandidate,
            host: page_host,
            path: page_path,
            status: None,
            content_kind: Some("html"),
            retry_after: None,
            message: String::new(),
        });
    }
    let html = String::from_utf8_lossy(&page.body);
    let candidates = image_candidates(&html, &url);
    drop(html);
    drop(page);
    if candidates.is_empty() {
        return Err(AttachmentError {
            kind: AttachmentErrorKind::NoCandidate,
            host: page_host,
            path: page_path,
            status: None,
            content_kind: Some("html"),
            retry_after: None,
            message: String::new(),
        });
    }
    let mut last = None;
    for candidate in candidates {
        if time::Instant::now() >= effective_deadline {
            last = Some(AttachmentError::timeout());
            break;
        }
        match fetcher
            .fetch(candidate, ACCEPT_ANY, cap, effective_deadline)
            .await
        {
            Ok(preview) => {
                let preview_elapsed = format_check_phase(progress, progress_delay).await;
                progress_spent = progress_spent.saturating_add(preview_elapsed);
                effective_deadline = deadline.checked_add(progress_spent).unwrap_or(deadline);
                match sniff_image(&preview.body) {
                    Some(format) => {
                        return save(&preview, format, cap, dir, AttachmentOrigin::Page).await;
                    }
                    None => {
                        last = Some(AttachmentError::not_image(
                            preview.host,
                            preview.path,
                            None,
                            &preview.content_type,
                        ));
                    }
                }
            }
            Err(error) => last = Some(AttachmentError::from_fetch(error)),
        }
    }
    Err(last.unwrap_or_else(|| AttachmentError {
        kind: AttachmentErrorKind::NoCandidate,
        host: page_host,
        path: page_path,
        status: None,
        content_kind: Some("html"),
        retry_after: None,
        message: String::new(),
    }))
}

/// Publishes the format-check phase and returns its elapsed time.
async fn format_check_phase(
    progress: Option<&TurnProgress>,
    progress_delay: Option<&ProgressDelay>,
) -> Duration {
    let Some(writer) = progress else {
        return Duration::ZERO;
    };
    let started = time::Instant::now();
    writer.show("🔎 Проверяю формат").await;
    let elapsed = started.elapsed();
    if let Some(delay) = progress_delay {
        delay.add(elapsed);
    }
    elapsed
}

/// Stores an accepted image under a generated name.
///
/// # Errors
///
/// Returns `AttachmentError` when the image exceeds `cap` or the file cannot
/// be written.
async fn save(
    fetched: &Fetched,
    format: ImageFormat,
    cap: usize,
    dir: &Path,
    origin: AttachmentOrigin,
) -> Result<PreparedAttachment, AttachmentError> {
    if fetched.body.len() > cap {
        return Err(AttachmentError {
            kind: AttachmentErrorKind::TooLarge,
            host: fetched.host.clone(),
            path: fetched.path.clone(),
            status: None,
            content_kind: None,
            retry_after: None,
            message: "ответ слишком большой".into(),
        });
    }
    fs::create_dir_all(dir)
        .await
        .map_err(|error| AttachmentError::io(&error))?;
    let filename = attachment_filename(format);
    let path = dir.join(&filename);
    if let Err(error) = fs::write(&path, &fetched.body).await {
        let _removal: Result<(), Error> = fs::remove_file(&path).await;
        return Err(AttachmentError::io(&error));
    }
    Ok(PreparedAttachment {
        path,
        kind: MediaKind::Photo,
        filename,
        host: fetched.host.clone(),
        url_path: fetched.path.clone(),
        bytes: u64::try_from(fetched.body.len()).unwrap_or(u64::MAX),
        origin,
    })
}

/// Generates a unique name that keeps the extension the sniffer selected.
fn attachment_filename(format: ImageFormat) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let sequence = ATTACHMENT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("attach-{millis}-{sequence}.{}", format.extension())
}
