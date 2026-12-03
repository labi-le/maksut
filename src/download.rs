use crate::*;
use core::mem::take;
use std::io::{Error, ErrorKind};
use tokio::fs;

pub(crate) struct DownloadResult {
    pub(crate) selection: Selection,
    pub(crate) description: Option<String>,
    pub(crate) file_descriptions: Vec<(PathBuf, String)>,
    pub(crate) process_ok: bool,
    pub(crate) limited: bool,
    pub(crate) twitter_photos_failed: bool,
    pub(crate) diagnostic: Option<FailureDiagnostic>,
    pub(crate) events: Vec<FailureDiagnostic>,
}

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

#[tracing::instrument(skip_all, fields(host = url.host_str(), timeout_ms = duration.as_millis() as u64))]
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
    let deadline = time::Instant::now() + duration;
    let mut refresh_events = Vec::new();
    if let Some(path) = &cfg.cookies_file {
        let valid = validate_cookie_jar_async(path).await.is_ok();
        tracing::debug!(host = url.host_str(), valid, "cookie jar checked");
        if !valid {
            tracing::warn!(
                host = url.host_str(),
                source = cookie_source(url),
                refresh_configured = cfg.cookie_refresh_url.is_some(),
                "cookie jar invalid before download"
            );
        }
        if !valid
            && (!request_cookie_refresh(cfg, cookie_source(url), deadline, &mut refresh_events)
                .await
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
    }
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
    let mut twitter_failed = false;
    let mut twitter_events = Vec::new();
    let mut photo_diagnostic = None;
    // The helper may time out; start yt-dlp at the same time so finished videos
    // are still available when photo extraction fails.
    let (metadata, video_result) = if source == Some("twitter")
        && twitter_status_id(target_url).is_some()
    {
        let remaining = deadline.saturating_duration_since(time::Instant::now());
        let (photos, video) = tokio::join!(
            extract_twitter_images(target_url, cfg, dir, remaining),
            download_videos(target_url, cfg, dir, remaining)
        );
        let video_has_files = video
            .as_ref()
            .is_ok_and(|result| !result.selection.files.is_empty());
        let photo_metadata = match photos {
            Ok(media) => Some(media),
            Err(error) => {
                twitter_failed = true;
                let detail = if error.auth {
                    "Authentication required"
                } else {
                    "Photo metadata failed"
                };
                photo_diagnostic = Some(FailureDiagnostic::new("metadata", detail));
                trace_event(
                    &mut twitter_events,
                    FailureDiagnostic::new("metadata", detail),
                );
                if error.auth
                    && cfg.cookies_file.is_some()
                    && time::Instant::now() < deadline
                    && (retryable_output(dir, cfg.max_media_bytes).await || video_has_files)
                {
                    let mut twitter_refresh_events = Vec::new();
                    tracing::warn!(
                        host = target_url.host_str(),
                        source = "twitter",
                        "refreshing cookies after auth failure"
                    );
                    if request_cookie_refresh(cfg, "twitter", deadline, &mut twitter_refresh_events)
                        .await
                    {
                        if time::Instant::now() >= deadline {
                            twitter_events.append(&mut twitter_refresh_events);
                            trace_event(
                                &mut twitter_events,
                                FailureDiagnostic::new("retry", "Timed out"),
                            );
                            None
                        } else {
                            let retry_remaining =
                                deadline.saturating_duration_since(time::Instant::now());
                            match extract_twitter_images(target_url, cfg, dir, retry_remaining)
                                .await
                            {
                                Ok(recovered) => {
                                    twitter_failed = false;
                                    photo_diagnostic = None;
                                    twitter_events.clear();
                                    Some(recovered)
                                }
                                Err(retry_error) => {
                                    twitter_events.append(&mut twitter_refresh_events);
                                    let retry_detail = if retry_error.auth {
                                        "Authentication required"
                                    } else {
                                        "Photo metadata failed"
                                    };
                                    trace_event(
                                        &mut twitter_events,
                                        FailureDiagnostic::new("metadata", retry_detail),
                                    );
                                    None
                                }
                            }
                        }
                    } else {
                        twitter_events.append(&mut twitter_refresh_events);
                        None
                    }
                } else {
                    None
                }
            }
        };
        (photo_metadata, Some(video))
    } else if source == Some("tiktok") {
        (
            Some(tiktok_metadata_with_refresh(target_url, cfg, dir, deadline).await?),
            None,
        )
    } else if let Some(cdn_source @ ("pinterest" | "instagram")) = source {
        (
            Some(images_metadata_with_refresh(target_url, cfg, cdn_source, dir, deadline).await?),
            None,
        )
    } else {
        (None, None)
    };
    let mut result = if metadata.as_ref().is_none_or(|data| data.has_video) {
        let video = match video_result {
            Some(video) => video,
            None => {
                download_videos(
                    target_url,
                    cfg,
                    dir,
                    deadline.saturating_duration_since(time::Instant::now()),
                )
                .await
            }
        };
        match video {
            Ok(result) => result,
            Err(error)
                if source == Some("twitter")
                    && metadata
                        .as_ref()
                        .is_some_and(|data| !data.images.is_empty()) =>
            {
                DownloadResult {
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
                }
            }
            Err(mut error) => {
                if twitter_failed {
                    error.events.extend(take(&mut twitter_events));
                }
                return Err(error);
            }
        }
    } else {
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
    };
    if let Some(media_metadata) = metadata {
        result.description = media_metadata.description;
        result.selection.skipped += media_metadata.skipped;
        result.selection.limit_skipped += media_metadata.limit_skipped;
        let max_images = if source == Some("tiktok") {
            config().media.max_tiktok_photos
        } else {
            config().media.max_files
        };
        if let Err(failures) = add_images(
            &media_metadata.images,
            &media_metadata.alternates,
            cfg,
            dir,
            max_images,
            &mut result.selection,
            deadline,
        )
        .await
        {
            result.process_ok = false;
            for diagnostic in failures {
                result.diagnostic.get_or_insert(diagnostic);
                trace_event(&mut result.events, diagnostic);
            }
        }
    }
    if twitter_failed {
        result.process_ok = false;
        result.events.extend(twitter_events);
        let photo = photo_diagnostic
            .unwrap_or_else(|| FailureDiagnostic::new("metadata", "Photo metadata failed"));
        if result.diagnostic.is_none()
            || result.diagnostic.is_some_and(|diagnostic| {
                diagnostic.stage == "yt-dlp" && diagnostic.detail == "Download failed"
            })
        {
            result.diagnostic = Some(photo);
        }
        if result.events.iter().all(|event| event.stage != "metadata") {
            trace_event(
                &mut result.events,
                FailureDiagnostic::new("metadata", "Photo metadata failed"),
            );
        }
    }
    result.twitter_photos_failed = twitter_failed;
    let files = result.selection.files.len();
    if let Some(diagnostic) = result.diagnostic {
        if files == 0 {
            tracing::error!(
                stage = diagnostic.stage,
                detail = diagnostic.detail,
                exit_code = diagnostic.exit_code,
                "download failed"
            );
        } else {
            tracing::warn!(
                stage = diagnostic.stage,
                detail = diagnostic.detail,
                files,
                "download partially failed"
            );
        }
    }
    tracing::info!(
        host = target_url.host_str(),
        files = result.selection.files.len(),
        skipped = result.selection.skipped,
        elapsed_ms = elapsed_ms(started),
        "download finished"
    );
    Ok(result)
}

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

pub(crate) async fn clear_failed_attempt(dir: &Path) -> Result<(), String> {
    let describe = |cause: Error| format!("Ошибка очистки загрузки: {cause}");
    // The previous yt-dlp process has exited; only incomplete outputs remain.
    let mut entries = fs::read_dir(dir).await.map_err(describe)?;
    while let Some(entry) = entries.next_entry().await.map_err(describe)? {
        let kind = entry.file_type().await.map_err(describe)?;
        if kind.is_file() || kind.is_symlink() {
            fs::remove_file(entry.path()).await.map_err(describe)?;
        }
    }
    Ok(())
}
