use crate::user_errors::internal_reason;
use crate::*;
use core::mem::take;
use std::io::{Error, ErrorKind};
use tokio::fs;

/// Outcome of one download attempt: selected files plus failure diagnostics.
pub(crate) struct DownloadResult {
    /// Files chosen for upload.
    pub selection: Selection,
    /// Human-readable description of the downloaded media.
    pub description: Option<String>,
    /// Per-file descriptions keyed by path.
    pub file_descriptions: Vec<(PathBuf, String)>,
    /// Whether the downloader process itself exited successfully.
    pub process_ok: bool,
    /// Whether a configured size cap stopped the selection.
    pub limited: bool,
    /// Whether Twitter photo extraction failed while video succeeded.
    pub twitter_photos_failed: bool,
    /// Primary failure diagnostic, when the attempt failed.
    pub diagnostic: Option<FailureDiagnostic>,
    /// Every failure observed during the attempt.
    pub events: Vec<FailureDiagnostic>,
}

/// Extracts `TikTok` photos, refreshing cookies once when authentication fails.
///
/// # Errors
///
/// Returns the last extraction failure, including the cookie-refresh outcome.
pub(crate) async fn tiktok_metadata_with_refresh(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
) -> Result<ImageMetadata, DownloadFailure> {
    let attempt = extract_tiktok_images(url, cfg, deadline).await;
    let first = match attempt {
        Ok(metadata) => return Ok(metadata),
        Err(failure) => failure,
    };
    let mut events = Vec::new();
    if !refresh_after_auth_failure(cfg, "tiktok", dir, deadline, &mut events, &first).await {
        let mut early_failure = first;
        early_failure.events = events;
        return Err(early_failure);
    }
    if time::Instant::now() >= deadline {
        let mut timed_out = first;
        let mut merged = timed_out.events;
        merged.extend(events);
        trace_event(&mut merged, FailureDiagnostic::new("retry", "Timed out"));
        timed_out.events = merged;
        return Err(timed_out);
    }
    match extract_tiktok_images(url, cfg, deadline).await {
        Ok(metadata) => Ok(metadata),
        Err(mut second) => {
            let original = first.diagnostic;
            let mut merged = first.events;
            merged.extend(events);
            trace_event(&mut merged, second.diagnostic);
            second.diagnostic = original;
            second.events = merged;
            Err(second)
        }
    }
}

/// Extracts CDN photo metadata, refreshing cookies once when authentication fails.
///
/// # Errors
///
/// Returns the last extraction failure, including the cookie-refresh outcome.
pub(crate) async fn images_metadata_with_refresh(
    url: &Url,
    cfg: &Settings,
    source: &str,
    dir: &Path,
    deadline: time::Instant,
) -> Result<ImageMetadata, DownloadFailure> {
    let attempt = extract_images(
        url,
        cfg,
        source,
        dir,
        deadline.saturating_duration_since(time::Instant::now()),
    )
    .await;
    let first = match attempt {
        Ok(metadata) => return Ok(metadata),
        Err(failure) => failure,
    };
    let mut events = Vec::new();
    if !refresh_after_auth_failure(cfg, source, dir, deadline, &mut events, &first).await {
        let mut early_failure = first;
        early_failure.events = events;
        return Err(early_failure);
    }
    if time::Instant::now() >= deadline {
        let mut timed_out = first;
        let mut merged = timed_out.events;
        merged.extend(events);
        trace_event(&mut merged, FailureDiagnostic::new("retry", "Timed out"));
        timed_out.events = merged;
        return Err(timed_out);
    }
    match extract_images(
        url,
        cfg,
        source,
        dir,
        deadline.saturating_duration_since(time::Instant::now()),
    )
    .await
    {
        Ok(metadata) => Ok(metadata),
        Err(mut second) => {
            let original = first.diagnostic;
            let mut merged = first.events;
            merged.extend(events);
            trace_event(&mut merged, second.diagnostic);
            second.diagnostic = original;
            second.events = merged;
            Err(second)
        }
    }
}

/// Downloads media for `url` within `duration`.
///
/// # Errors
///
/// Returns the preflight, short-link resolution or download failure that ended
/// the attempt.
#[tracing::instrument(skip_all, fields(host = url.host_str(), timeout_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)))]
pub(crate) async fn download_with_timeout(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    duration: Duration,
) -> Result<DownloadResult, DownloadFailure> {
    let started = time::Instant::now();
    tracing::info!(
        host = url.host_str(),
        timeout_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        "download started"
    );
    let now = time::Instant::now();
    let deadline = now.checked_add(duration).unwrap_or(now);
    prepare_download_cookies(url, cfg, dir, deadline).await?;
    let resolved = if short_link_family(url).is_some() {
        Some(resolve_short_link(url, deadline).await.ok_or_else(|| {
            DownloadFailure::new(
                "Не удалось разрешить короткую ссылку".into(),
                "short-link",
                "Resolution failed",
            )
        })?)
    } else {
        None
    };
    let target_url = resolved.as_ref().unwrap_or(url);
    let source = image_source(target_url);
    let pass = DownloadPass { cfg, dir, deadline };
    let MediaSources {
        metadata,
        video,
        photos_failed,
        photo_diagnostic,
        mut events,
    } = probe_media(target_url, cfg, dir, deadline, source).await?;
    let mut result = base_result(
        video,
        metadata.as_ref(),
        source,
        target_url,
        &pass,
        photos_failed,
        &mut events,
    )
    .await?;
    if let Some(media_metadata) = metadata {
        attach_metadata(&mut result, media_metadata, source, &pass).await;
    }
    if photos_failed {
        result.process_ok = false;
        result.events.extend(events);
        let photo = photo_diagnostic
            .unwrap_or_else(|| FailureDiagnostic::new("metadata", "Photo metadata failed"));
        if result.diagnostic.as_ref().is_none_or(|diagnostic| {
            diagnostic.stage == "yt-dlp" && diagnostic.detail == "Download failed"
        }) {
            result.diagnostic = Some(photo);
        }
        if result.events.iter().all(|event| event.stage != "metadata") {
            trace_event(
                &mut result.events,
                FailureDiagnostic::new("metadata", "Photo metadata failed"),
            );
        }
    }
    result.twitter_photos_failed = photos_failed;
    log_download_outcome(&result, target_url, started);
    Ok(result)
}

/// Settings and deadline shared by the later download stages.
struct DownloadPass<'pass> {
    /// Downloader settings.
    cfg: &'pass Settings,
    /// Working directory for the downloader.
    dir: &'pass Path,
    /// Point after which no new work starts.
    deadline: time::Instant,
}

/// Writes the closing log line for a finished download.
fn log_download_outcome(result: &DownloadResult, target_url: &Url, started: time::Instant) {
    let files = result.selection.files.len();
    if let Some(diagnostic) = result.diagnostic {
        if files == 0 {
            tracing::error!(
                stage = diagnostic.stage,
                detail = diagnostic.detail,
                host = target_url.host_str(),
                path = target_url.path(),
                exit_code = diagnostic.exit_code,
                "download failed"
            );
        } else {
            tracing::warn!(
                stage = diagnostic.stage,
                detail = diagnostic.detail,
                host = target_url.host_str(),
                path = target_url.path(),
                files,
                "download partially failed"
            );
        }
    }
    tracing::info!(
        host = target_url.host_str(),
        path = target_url.path(),
        files = result.selection.files.len(),
        skipped = result.selection.skipped,
        elapsed_ms = elapsed_ms(started),
        "download finished"
    );
}

/// Validates or refreshes the cookie jar, then stages it for the downloader.
///
/// # Errors
///
/// Returns the preflight failure when cookies stay unavailable or the working
/// directory cannot be prepared.
async fn prepare_download_cookies(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
) -> Result<(), DownloadFailure> {
    let Some(path) = &cfg.cookies_file else {
        return Ok(());
    };
    let mut refresh_events = Vec::new();
    let valid = validate_cookie_jar_async(path).await.is_ok();
    tracing::debug!(host = url.host_str(), valid, "cookie jar checked");
    if !valid {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            source = cookie_source(url),
            refresh_configured = cfg.cookie_refresh_url.is_some(),
            "cookie jar invalid before download"
        );
    }
    if !valid
        && (!request_cookie_refresh(cfg, cookie_source(url), deadline, &mut refresh_events).await
            || validate_cookie_jar_async(path).await.is_err())
    {
        let mut failure = DownloadFailure::new(
            "Не удалось подготовить cookies".into(),
            "preflight",
            "Cookies unavailable",
        );
        failure.events = refresh_events;
        return Err(failure);
    }
    if process_cookies_async(Some(path), dir).await.is_err() {
        let mut failure = DownloadFailure::new(
            "Не удалось подготовить временный каталог".into(),
            "preflight",
            "File I/O error",
        );
        failure.events = refresh_events;
        return Err(failure);
    }
    Ok(())
}

/// Source-specific probes run before the video download.
struct MediaSources {
    /// Photo metadata extracted by the source probe.
    metadata: Option<ImageMetadata>,
    /// Video download already started alongside the probe.
    video: Option<Result<DownloadResult, DownloadFailure>>,
    /// Whether photo extraction failed.
    photos_failed: bool,
    /// Primary diagnostic of the photo failure.
    photo_diagnostic: Option<FailureDiagnostic>,
    /// Photo failure events in occurrence order.
    events: Vec<FailureDiagnostic>,
}

/// Runs the probes, starting the video download alongside Twitter photos.
///
/// # Errors
///
/// Propagates the `TikTok` or CDN extraction failure.
async fn probe_media(
    target_url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
    source: Option<&str>,
) -> Result<MediaSources, DownloadFailure> {
    if source == Some("twitter") && twitter_status_id(target_url).is_some() {
        let remaining = deadline.saturating_duration_since(time::Instant::now());
        let (photos, video) = tokio::join!(
            extract_twitter_images(target_url, cfg, dir, remaining),
            download_videos(target_url, cfg, dir, remaining)
        );
        let video_has_files = video
            .as_ref()
            .is_ok_and(|result| !result.selection.files.is_empty());
        let probe =
            recover_twitter_photos(photos, video_has_files, target_url, cfg, dir, deadline).await;
        return Ok(MediaSources {
            metadata: probe.metadata,
            video: Some(video),
            photos_failed: probe.failed,
            photo_diagnostic: probe.diagnostic,
            events: probe.events,
        });
    }
    if source == Some("tiktok") {
        return Ok(MediaSources {
            metadata: Some(tiktok_metadata_with_refresh(target_url, cfg, dir, deadline).await?),
            video: None,
            photos_failed: false,
            photo_diagnostic: None,
            events: Vec::new(),
        });
    }
    if let Some(cdn_source @ ("pinterest" | "instagram")) = source {
        return Ok(MediaSources {
            metadata: Some(
                images_metadata_with_refresh(target_url, cfg, cdn_source, dir, deadline).await?,
            ),
            video: None,
            photos_failed: false,
            photo_diagnostic: None,
            events: Vec::new(),
        });
    }
    Ok(MediaSources {
        metadata: None,
        video: None,
        photos_failed: false,
        photo_diagnostic: None,
        events: Vec::new(),
    })
}

/// Outcome of Twitter photo extraction after the optional cookie refresh.
struct TwitterPhotos {
    /// Extracted photo metadata, present only on success.
    metadata: Option<ImageMetadata>,
    /// Whether the extraction ultimately failed.
    failed: bool,
    /// Primary diagnostic of the failure.
    diagnostic: Option<FailureDiagnostic>,
    /// Failure events in occurrence order.
    events: Vec<FailureDiagnostic>,
}

/// Converts a Twitter photo result into diagnostics, retrying once after an
/// auth failure when output or a finished video gives the retry something to
/// keep.
async fn recover_twitter_photos(
    photos: Result<ImageMetadata, TwitterImagesError>,
    video_has_files: bool,
    target_url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
) -> TwitterPhotos {
    match photos {
        Ok(media) => TwitterPhotos {
            metadata: Some(media),
            failed: false,
            diagnostic: None,
            events: Vec::new(),
        },
        Err(error) => {
            let detail = if error.auth {
                "Authentication required"
            } else {
                "Photo metadata failed"
            };
            let diagnostic = Some(FailureDiagnostic::new("metadata", detail));
            let mut events = vec![FailureDiagnostic::new("metadata", detail)];
            if error.auth
                && cfg.cookies_file.is_some()
                && time::Instant::now() < deadline
                && (retryable_output(dir, cfg.max_media_bytes).await || video_has_files)
            {
                let mut refresh_events = Vec::new();
                tracing::warn!(
                    host = target_url.host_str(),
                    path = target_url.path(),
                    source = "twitter",
                    "refreshing cookies after auth failure"
                );
                if request_cookie_refresh(cfg, "twitter", deadline, &mut refresh_events).await {
                    if time::Instant::now() >= deadline {
                        events.append(&mut refresh_events);
                        trace_event(&mut events, FailureDiagnostic::new("retry", "Timed out"));
                    } else {
                        let retry_remaining =
                            deadline.saturating_duration_since(time::Instant::now());
                        match extract_twitter_images(target_url, cfg, dir, retry_remaining).await {
                            Ok(recovered) => {
                                return TwitterPhotos {
                                    metadata: Some(recovered),
                                    failed: false,
                                    diagnostic: None,
                                    events: Vec::new(),
                                };
                            }
                            Err(retry_error) => {
                                events.append(&mut refresh_events);
                                let retry_detail = if retry_error.auth {
                                    "Authentication required"
                                } else {
                                    "Photo metadata failed"
                                };
                                trace_event(
                                    &mut events,
                                    FailureDiagnostic::new("metadata", retry_detail),
                                );
                            }
                        }
                    }
                } else {
                    events.append(&mut refresh_events);
                }
            }
            TwitterPhotos {
                metadata: None,
                failed: true,
                diagnostic,
                events,
            }
        }
    }
}

/// Downloads the video when the probe expects motion, or reports an empty
/// success when the source has only images.
///
/// # Errors
///
/// Returns the video download failure unless Twitter photos already succeeded.
async fn base_result(
    video: Option<Result<DownloadResult, DownloadFailure>>,
    metadata: Option<&ImageMetadata>,
    source: Option<&str>,
    target_url: &Url,
    pass: &DownloadPass<'_>,
    photos_failed: bool,
    events: &mut Vec<FailureDiagnostic>,
) -> Result<DownloadResult, DownloadFailure> {
    if metadata.is_some_and(|data| !data.has_video) {
        return Ok(empty_download_result());
    }
    let video_bytes = match video {
        Some(result) => result,
        None => {
            download_videos(
                target_url,
                pass.cfg,
                pass.dir,
                pass.deadline
                    .saturating_duration_since(time::Instant::now()),
            )
            .await
        }
    };
    match video_bytes {
        Ok(result) => Ok(result),
        Err(error)
            if source == Some("twitter")
                && metadata.is_some_and(|data| !data.images.is_empty()) =>
        {
            Ok(DownloadResult {
                selection: Selection {
                    files: Vec::new(),
                    skipped: 0,
                    size_skipped: 0,
                    limit_skipped: 0,
                },
                process_ok: false,
                limited: false,
                twitter_photos_failed: false,
                diagnostic: Some(error.diagnostic),
                description: None,
                file_descriptions: Vec::new(),
                events: error.events,
            })
        }
        Err(mut error) => {
            if photos_failed {
                error.events.extend(take(events));
            }
            Err(error)
        }
    }
}

/// An empty selection that reports success.
const fn empty_download_result() -> DownloadResult {
    DownloadResult {
        selection: Selection {
            files: Vec::new(),
            skipped: 0,
            size_skipped: 0,
            limit_skipped: 0,
        },
        process_ok: true,
        limited: false,
        twitter_photos_failed: false,
        diagnostic: None,
        description: None,
        file_descriptions: Vec::new(),
        events: Vec::new(),
    }
}

/// Merges photo metadata into `result` and appends the downloadable images.
async fn attach_metadata(
    result: &mut DownloadResult,
    metadata: ImageMetadata,
    source: Option<&str>,
    pass: &DownloadPass<'_>,
) {
    result.description = metadata.description;
    result.selection.skipped = result.selection.skipped.saturating_add(metadata.skipped);
    result.selection.limit_skipped = result
        .selection
        .limit_skipped
        .saturating_add(metadata.limit_skipped);
    let max_images = if source == Some("tiktok") {
        config().media.max_tiktok_photos
    } else {
        config().media.max_files
    };
    if let Err(failures) = add_images(
        &metadata.images,
        &metadata.alternates,
        pass.cfg,
        pass.dir,
        max_images,
        &mut result.selection,
        pass.deadline,
    )
    .await
    {
        result.process_ok = false;
        for diagnostic in failures {
            let _: &mut FailureDiagnostic = result.diagnostic.get_or_insert(diagnostic);
            trace_event(&mut result.events, diagnostic);
        }
    }
}

/// Whether leftover output in `dir` can be retried within `max_bytes`.
pub(crate) async fn retryable_output(dir: &Path, max_bytes: u64) -> bool {
    // A manifest entry may be finished but unsendable; never discard it.
    let manifest = dir.join("completed-paths.txt");
    match fs::read_to_string(&manifest).await {
        Ok(paths) if !paths.trim().is_empty() => return false,
        Err(error) if error.kind() != ErrorKind::NotFound => return false,
        _ => {}
    }
    let files = u64::try_from(config().media.max_files).unwrap_or(u64::MAX);
    let limit = max_bytes.saturating_mul(files);
    matches!(disk_usage_async(dir).await, Ok(usage) if usage <= limit)
}

/// Removes incomplete outputs left by a finished downloader process.
///
/// # Errors
///
/// Returns a description when the directory or an entry cannot be read or a
/// file cannot be removed.
pub(crate) async fn clear_failed_attempt(dir: &Path) -> Result<(), String> {
    let describe = |cause: Error| {
        internal_reason(
            cause,
            "failed attempt cleanup failed",
            "Ошибка очистки загрузки",
        )
    };
    // The previous yt-dlp process has exited; only incomplete outputs remain.
    let mut entries = fs::read_dir(dir).await.map_err(describe)?;
    while let Some(entry) = entries.next_entry().await.map_err(describe)? {
        let kind = entry.file_type().await.map_err(describe)?;
        if !kind.is_dir() {
            fs::remove_file(entry.path()).await.map_err(describe)?;
        }
    }
    Ok(())
}
