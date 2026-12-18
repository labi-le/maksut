use crate::user_errors::internal_reason;
use crate::*;
use core::slice;
use core::str::from_utf8;
use reqwest::header::{COOKIE, USER_AGENT};

/// Returns the numeric photo id of a `TikTok` photo URL.
pub(crate) fn tiktok_photo_id(url: &Url) -> Option<&str> {
    if !matches!(
        url.host_str(),
        Some("tiktok.com" | "www.tiktok.com" | "m.tiktok.com")
    ) {
        return None;
    }
    let mut parts = url.path().strip_prefix('/')?.split('/');
    let user = parts.next()?.strip_prefix('@')?;
    if user.is_empty() || user.contains('%') || parts.next()? != "photo" {
        return None;
    }
    let id = parts.next()?;
    (parts.next().is_none() && !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(id)
}

/// Classifies a URL into a supported image source.
pub(crate) fn image_source(url: &Url) -> Option<&'static str> {
    let host = url.host_str()?;
    let source = match host {
        "pin.it"
        | "pinterest.com"
        | "www.pinterest.com"
        | "pinterest.ca"
        | "www.pinterest.ca"
        | "pinterest.co.uk"
        | "www.pinterest.co.uk" => Some("pinterest"),
        "instagram.com" | "www.instagram.com" => Some("instagram"),
        "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com" | "mobile.twitter.com" => {
            Some("twitter")
        }
        "tiktok.com" | "www.tiktok.com" | "m.tiktok.com" if tiktok_photo_id(url).is_some() => {
            Some("tiktok")
        }
        _ => None,
    };
    tracing::debug!(host, source = ?source, "image source classified");
    source
}

/// Returns the URL only when it points at a trusted image CDN host.
pub(crate) fn image_cdn_url(raw: &str, source: &str) -> Option<Url> {
    // Url normalizes explicit :443 away; inspect the original authority too.
    let authority = raw
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    if authority.contains('@') || authority.contains(':') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        tracing::warn!(host, source, "image cdn url rejected");
        return None;
    }
    let trusted = match source {
        "pinterest" => host == "pinimg.com" || host.ends_with(".pinimg.com"),
        "instagram" => ["cdninstagram.com", "fbcdn.net"].iter().any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }),
        "twitter" => host == "pbs.twimg.com" && url.path().starts_with("/media/"),
        "tiktok" => ["tiktokcdn.com", "tiktokcdn-us.com", "tiktokcdn-eu.com"]
            .iter()
            .any(|domain| {
                host.strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
                    && url
                        .query_pairs()
                        .any(|(key, value)| key == "x-signature" && !value.is_empty())
            }),
        _ => false,
    };
    if !trusted {
        tracing::warn!(host, source, "image cdn url rejected");
    }
    trusted.then_some(url)
}

/// Whether the address is a permitted public IPv4 destination.
///
/// The transparent proxy's fake-IP range is not treated as a local network.
pub(crate) fn permitted_ipv4(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = ip else { return false };
    let [first, second, third, _] = v4.octets();
    !(first == 0
        || first == 10
        || first == 127
        || first >= 224
        || (first == 100 && (64..=127).contains(&second))
        || (first == 169 && second == 254)
        || (first == 172 && (16..=31).contains(&second))
        || (first == 192 && (second == 0 || second == 168))
        || (first == 198 && (second == 51 && third == 100))
        || (first == 203 && second == 0 && third == 113))
}

/// Image URLs and caption extracted from a post or page.
#[derive(Default)]
pub(crate) struct ImageMetadata {
    /// Candidate image URLs.
    pub images: Vec<Url>,
    /// Caption or description, when the source exposes one.
    pub description: Option<String>,
    /// The source also contains video.
    pub has_video: bool,
    /// Entries dropped for missing or untrusted data.
    pub skipped: usize,
    /// Entries dropped only because a configured photo cap was reached.
    pub limit_skipped: usize,
    /// Alternative CDN URLs for each collected image.
    pub alternates: Vec<Vec<Url>>,
}

/// Extracts image URLs and metadata from yt-dlp or `TikTok` JSON.
pub(crate) fn collect_images(info: &Value, source: &str) -> ImageMetadata {
    let result = if source == "tiktok" {
        collect_tiktok_images(info)
    } else {
        collect_entry_images(info, source)
    };
    tracing::debug!(
        source,
        images = result.images.len(),
        skipped = result.skipped,
        "images collected"
    );
    result
}

/// Collects images from a `TikTok` photo-page payload.
fn collect_tiktok_images(info: &Value) -> ImageMetadata {
    let mut result = ImageMetadata {
        description: info
            .get("__DEFAULT_SCOPE__")
            .and_then(|scope| scope.get("webapp.video-detail"))
            .and_then(|detail| detail.get("itemInfo"))
            .and_then(|item| item.get("itemStruct"))
            .and_then(|item| item.get("desc"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        ..ImageMetadata::default()
    };
    let images = info
        .get("__DEFAULT_SCOPE__")
        .and_then(|scope| scope.get("webapp.video-detail"))
        .and_then(|detail| detail.get("itemInfo"))
        .and_then(|item| item.get("itemStruct"))
        .and_then(|item| item.get("imagePost"))
        .and_then(|post| post.get("images"))
        .and_then(Value::as_array);
    if let Some(image_entries) = images {
        for image in image_entries.iter().take(config().media.max_tiktok_photos) {
            let mut candidates = image
                .get("imageURL")
                .and_then(|media| media.get("urlList"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|raw| image_cdn_url(raw, "tiktok"));
            if let Some(url) = candidates.next() {
                result.images.push(url);
                result.alternates.push(candidates.collect());
            } else {
                result.skipped = result.skipped.saturating_add(1);
            }
        }
        let overflow = image_entries
            .len()
            .saturating_sub(config().media.max_tiktok_photos);
        result.skipped = result.skipped.saturating_add(overflow);
        result.limit_skipped = result.limit_skipped.saturating_add(overflow);
    }
    result
}

/// Collects images from a yt-dlp metadata payload.
fn collect_entry_images(info: &Value, source: &str) -> ImageMetadata {
    let mut result = ImageMetadata::default();
    let items: &[Value] = info
        .get("entries")
        .and_then(Value::as_array)
        .map_or_else(|| slice::from_ref(info), Vec::as_slice);
    result.description = caption_text(
        info.get("title").and_then(Value::as_str),
        info.get("description")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .or_else(|| {
                items.iter().find_map(|item| {
                    item.get("description")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                })
            }),
    );
    let overflow = items
        .iter()
        .skip(config().media.max_files)
        .filter(|item| !item.is_null())
        .count();
    result.skipped = result.skipped.saturating_add(overflow);
    result.limit_skipped = result.limit_skipped.saturating_add(overflow);
    for item in items.iter().take(config().media.max_files) {
        if item.is_null() {
            result.skipped = result.skipped.saturating_add(1);
            continue;
        }
        let formats = item
            .get("formats")
            .and_then(Value::as_array)
            .is_some_and(|formats| !formats.is_empty());
        let video_url = item
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.is_empty())
            && !matches!(
                item.get("ext").and_then(Value::as_str),
                Some("jpg" | "jpeg" | "png" | "webp")
            );
        if formats || video_url {
            result.has_video = true;
            continue;
        }
        let best = item
            .get("thumbnails")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|thumbnail| {
                let url = image_cdn_url(thumbnail.get("url")?.as_str()?, source)?;
                let width = thumbnail.get("width").and_then(Value::as_u64).unwrap_or(0);
                let height = thumbnail.get("height").and_then(Value::as_u64).unwrap_or(0);
                Some((width.saturating_mul(height), url))
            })
            .max_by_key(|(size, _)| *size);
        if let Some((_, url)) = best {
            result.images.push(url);
        } else {
            result.skipped = result.skipped.saturating_add(1);
        }
    }
    result
}

/// Extracts the rehydration JSON embedded in a `TikTok` page.
pub(crate) fn tiktok_rehydration(html: &str) -> Option<Value> {
    let mut remaining = html;
    while let Some(start) = remaining.find("<script") {
        remaining = remaining.get(start.checked_add("<script".len())?..)?;
        let tag_end = remaining.find('>')?;
        let tag = remaining.get(..tag_end)?;
        let body = remaining.get(tag_end.checked_add(1)?..)?;
        let end = body.find("</script>")?;
        if tag.split_ascii_whitespace().any(|attribute| {
            matches!(
                attribute,
                "id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\""
                    | "id='__UNIVERSAL_DATA_FOR_REHYDRATION__'"
            )
        }) {
            return serde_json::from_str(body.get(..end)?).ok();
        }
        remaining = body.get(end.checked_add("</script>".len())?..)?;
    }
    None
}

/// Extracts image metadata from a `TikTok` photo page.
///
/// # Errors
///
/// Returns a download failure when the URL is not a photo, cookies or the page
/// fetch fail, the page exceeds the metadata cap, or the metadata is invalid.
pub(crate) async fn extract_tiktok_images(
    url: &Url,
    cfg: &Settings,
    deadline: time::Instant,
) -> Result<ImageMetadata, DownloadFailure> {
    let invalid = || {
        DownloadFailure::new(
            "Некорректная ссылка на фото TikTok".into(),
            "photo-page",
            "Photo metadata failed",
        )
    };
    let invalid_url = |error: url::ParseError| {
        DownloadFailure::new(
            internal_reason(
                error,
                "tiktok photo url parse failed",
                "Некорректная ссылка на фото TikTok",
            ),
            "photo-page",
            "Photo metadata failed",
        )
    };
    let id = tiktok_photo_id(url).ok_or_else(invalid)?;
    let mut page = url.clone();
    page.set_scheme("https").map_err(|()| invalid())?;
    page.set_host(Some("www.tiktok.com")).map_err(invalid_url)?;
    page.set_path(&url.path().replacen("/photo/", "/video/", 1));
    page.set_query(None);
    let cookies = tiktok_page_cookies_async(cfg.cookies_file.as_deref(), &page)
        .await
        .map_err(|reason| DownloadFailure::new(reason, "photo-page", "Cookies unavailable"))?;
    let info = fetch_tiktok_page(page, cookies, deadline).await?;
    validate_tiktok_metadata(&info, id)?;
    let images = collect_images(&info, "tiktok");
    if images.images.is_empty() {
        return Err(DownloadFailure::new(
            "Не найдены фото TikTok".into(),
            "photo-page",
            "Media not found",
        ));
    }
    Ok(images)
}

/// Fetches and parses the rehydration payload of a `TikTok` page.
///
/// # Errors
///
/// Returns a download failure on transport, HTTP, size, or metadata errors.
async fn fetch_tiktok_page(
    page: Url,
    cookies: Option<String>,
    deadline: time::Instant,
) -> Result<Value, DownloadFailure> {
    let failure = |reason: &str, detail: &'static str| {
        DownloadFailure::new(reason.to_owned(), "photo-page", detail)
    };
    time::timeout_at(deadline, async {
        let client = pinned_client(&page).await.map_err(|reason| {
            DownloadFailure::new(reason, "photo-page", "Photo metadata failed")
        })?;
        let mut request = client.get(page).header(USER_AGENT, TIKTOK_USER_AGENT);
        if let Some(cookie_header) = cookies {
            request = request.header(COOKIE, cookie_header);
        }
        let mut response = request.send().await.map_err(|error| {
            failure(
                "Не удалось загрузить страницу TikTok",
                if error.is_timeout() {
                    "Timeout"
                } else {
                    "Photo metadata failed"
                },
            )
        })?;
        if !response.status().is_success() {
            return Err(failure(
                "Страница TikTok вернула ошибку или перенаправление",
                user_errors::http_detail(response.status().as_u16()),
            ));
        }
        if response
            .content_length()
            .is_some_and(|size| size > config().media.max_metadata_bytes)
        {
            return Err(failure(
                "Превышен лимит страницы TikTok",
                "Photo metadata failed",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            failure(
                "Ошибка чтения страницы TikTok",
                if error.is_timeout() {
                    "Timeout"
                } else {
                    "Photo metadata failed"
                },
            )
        })? {
            if u64::try_from(chunk.len()).unwrap_or(u64::MAX)
                > config()
                    .media
                    .max_metadata_bytes
                    .saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX))
            {
                return Err(failure(
                    "Превышен лимит страницы TikTok",
                    "Photo metadata failed",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let html = from_utf8(&bytes).map_err(|error| {
            failure(
                &internal_reason(
                    error,
                    "tiktok page decode failed",
                    "Некорректная страница TikTok",
                ),
                "Photo metadata failed",
            )
        })?;
        let rehydrated = tiktok_rehydration(html);
        tracing::debug!(hit = rehydrated.is_some(), "tiktok rehydration");
        rehydrated.ok_or_else(|| failure("Нет метаданных фото TikTok", "Photo metadata failed"))
    })
    .await
    .map_err(|error| {
        tracing::warn!(%error, "tiktok page fetch timed out");
        failure("Время извлечения фото TikTok истекло", "Timeout")
    })?
}

/// Checks the `TikTok` item id and status code.
///
/// # Errors
///
/// Returns a download failure when the payload is missing or mismatched.
fn validate_tiktok_metadata(info: &Value, id: &str) -> Result<(), DownloadFailure> {
    let failure = |reason: &str| {
        DownloadFailure::new(reason.to_owned(), "photo-page", "Photo metadata failed")
    };
    let detail = info
        .get("__DEFAULT_SCOPE__")
        .and_then(|scope| scope.get("webapp.video-detail"))
        .ok_or_else(|| failure("Нет информации о фото TikTok"))?;
    if detail.get("statusCode").and_then(Value::as_i64) != Some(0)
        || detail
            .get("itemInfo")
            .and_then(|item| item.get("itemStruct"))
            .and_then(|item| item.get("id"))
            .and_then(Value::as_str)
            != Some(id)
    {
        return Err(failure("Некорректные метаданные фото TikTok"));
    }
    Ok(())
}

/// Builds the yt-dlp metadata command for one URL.
fn metadata_command(cfg: &Settings, url: &Url, cookie_path: Option<&Path>) -> Command {
    let mut cmd = Command::new(&cfg.ytdlp_bin);
    let _: &mut Command = cmd
        .arg("--quiet")
        .arg("--no-warnings")
        .arg("--skip-download")
        .arg("--ignore-no-formats-error")
        .arg("--dump-single-json")
        .arg("--playlist-end")
        .arg(config().media.max_files.to_string())
        .arg("--max-filesize")
        .arg(cfg.max_media_bytes.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = cookie_path {
        let _: &mut Command = cmd.arg("--cookies").arg(path);
    }
    let _: &mut Command = cmd.arg("--").arg(url.as_str());
    #[cfg(unix)]
    let _: &mut _ = cmd.as_std_mut().process_group(0);
    cmd
}

/// Extracts image metadata from a yt-dlp-supported URL.
///
/// # Errors
///
/// Returns a download failure when cookies, yt-dlp, its timeout, or its JSON
/// output fail.
pub(crate) async fn extract_images(
    url: &Url,
    cfg: &Settings,
    source: &str,
    dir: &Path,
    duration: Duration,
) -> Result<ImageMetadata, DownloadFailure> {
    let failure = |reason: &str, detail: &'static str| {
        DownloadFailure::new(reason.to_owned(), "metadata", detail)
    };
    let cookie = process_cookies_async(cfg.cookies_file.as_deref(), dir)
        .await
        .map_err(|reason| DownloadFailure::new(reason, "metadata", "Cookies unavailable"))?;
    let deadline = time::Instant::now()
        .checked_add(duration)
        .ok_or_else(|| failure("Недопустимый срок извлечения метаданных", "Timeout"))?;
    let mut cmd = metadata_command(cfg, url, cookie.as_ref().map(|(_, path)| path.as_path()));
    let child = cmd.spawn().map_err(|error| {
        failure(
            &internal_reason(
                error,
                "yt-dlp metadata spawn failed",
                "Не удалось запустить yt-dlp для метаданных",
            ),
            "Launch failed",
        )
    })?;
    let mut process = DownloadProcess::new(child).map_err(|error| {
        failure(
            &internal_reason(
                error,
                "yt-dlp metadata spawn failed",
                "Не удалось запустить yt-dlp для метаданных",
            ),
            "Launch failed",
        )
    })?;
    let mut stdout = process
        .take_stdout(config().media.max_metadata_bytes.saturating_add(1))
        .map_err(|error| {
            failure(
                &internal_reason(
                    error,
                    "yt-dlp metadata spawn failed",
                    "Не удалось запустить yt-dlp для метаданных",
                ),
                "Launch failed",
            )
        })?;
    let (bytes, status) = time::timeout_at(deadline, async {
        let mut bytes = Vec::new();
        let _: usize = stdout.read_to_end(&mut bytes).await.map_err(|error| {
            failure(
                &internal_reason(error, "metadata read failed", "Ошибка чтения метаданных"),
                "Metadata failed",
            )
        })?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > config().media.max_metadata_bytes {
            return Err(failure("Превышен лимит JSON метаданных", "Metadata failed"));
        }
        let status = process.wait().await.map_err(|error| {
            failure(
                &internal_reason(
                    error,
                    "yt-dlp metadata wait failed",
                    "Ошибка процесса yt-dlp",
                ),
                "Attempt failed",
            )
        })?;
        Ok::<_, DownloadFailure>((bytes, status))
    })
    .await
    .map_err(|error| {
        failure(
            &internal_reason(
                error,
                "metadata extraction timed out",
                "Время извлечения метаданных истекло",
            ),
            "Timeout",
        )
    })??;
    let label = process.stderr_label(deadline).await;
    if !status.success() {
        let mut failed = failure("yt-dlp не смог извлечь метаданные публикации", label);
        failed.diagnostic.exit_code = status.code();
        return Err(failed);
    }
    let info: Value = serde_json::from_slice(&bytes).map_err(|error| {
        failure(
            &internal_reason(
                error,
                "metadata json parse failed",
                "yt-dlp вернул некорректные JSON метаданные",
            ),
            "Metadata failed",
        )
    })?;
    Ok(collect_images(&info, source))
}

/// Maps a MIME type or extension to the stored image extension.
pub(crate) fn image_extension(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "image/jpeg" => Some("jpg"),
        "png" | "image/png" => Some("png"),
        "webp" | "image/webp" => Some("webp"),
        _ => None,
    }
}
