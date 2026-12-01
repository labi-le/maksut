use crate::*;

#[tracing::instrument(skip_all)]
pub(crate) async fn download_videos(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    duration: Duration,
) -> Result<DownloadResult, DownloadFailure> {
    let started = time::Instant::now();
    tracing::info!(host = url.host_str(), "video download started");
    let finish = |files: usize| {
        tracing::info!(
            host = url.host_str(),
            files,
            elapsed_ms = elapsed_ms(started),
            "video download finished"
        )
    };
    let deadline = time::Instant::now() + duration;
    let selected_format = if youtube_single_video(url) {
        match probe_youtube_mp4(url, cfg, dir, deadline).await {
            Ok(format) => format,
            Err(detail) => {
                tracing::warn!(
                    host = url.host_str(),
                    detail,
                    "youtube probe rejected video"
                );
                return Err(DownloadFailure::new(
                    "Видео слишком длинное или это стрим; такие ролики не скачиваются.".into(),
                    "metadata",
                    detail,
                ));
            }
        }
    } else {
        None
    };
    let mut first = match attempt_result(
        download_selected(deadline, url, cfg, dir, selected_format.as_deref()).await,
    ) {
        Ok(result) => result,
        Err(failure) => {
            tracing::error!(
                host = url.host_str(),
                stage = "yt-dlp",
                "video download failed"
            );
            return Err(*failure.error);
        }
    };
    if let Some(diagnostic) = first.diagnostic {
        trace_event(&mut first.events, diagnostic);
    }
    let interrupted = timed_out(&first);
    if is_auth_retry_candidate(&first, interrupted) {
        let retried = retry_after_cookie_refresh(
            url,
            cfg,
            dir,
            deadline,
            Rung::Selected(selected_format.as_deref()),
            first,
        )
        .await;
        finish(retried.selection.files.len());
        return Ok(retried);
    }
    // `--max-filesize` rejects a video+audio pair whose total exceeds the cap
    // mid-download; yt-dlp then keeps only the audio component and reports
    // success. A size-bounded chain picks a smaller video that fits instead.
    if first.selection.files.is_empty()
        && first.process_ok
        && !first.limited
        && !interrupted
        && time::Instant::now() < deadline
        && disk_usage_async(dir).await.is_ok_and(|usage| usage > 0)
        && retryable_output(dir, cfg.max_media_bytes).await
    {
        match attempt_result(download_bounded(deadline, url, cfg, dir).await) {
            Ok(mut result) => {
                if let Some(diagnostic) = result.diagnostic {
                    trace_event(&mut first.events, diagnostic);
                }
                result.events = first.events;
                if is_auth_retry_candidate(&result, timed_out(&result)) {
                    result =
                        retry_after_cookie_refresh(url, cfg, dir, deadline, Rung::Bounded, result)
                            .await;
                }
                finish(result.selection.files.len());
                return Ok(result);
            }
            Err(_) => {
                trace_event(
                    &mut first.events,
                    FailureDiagnostic::new("format", "Size fallback failed"),
                );
            }
        }
    }
    let can_fallback_after_timeout = interrupted
        && deadline.saturating_duration_since(time::Instant::now()) >= Duration::from_secs(15);
    if selected_format.is_none()
        || first.process_ok
        || first.limited
        || (interrupted && !can_fallback_after_timeout)
        || !first.selection.files.is_empty()
        || time::Instant::now() >= deadline
        || !retryable_output(dir, cfg.max_media_bytes).await
    {
        finish(first.selection.files.len());
        return Ok(first);
    }
    trace_event(
        &mut first.events,
        FailureDiagnostic::new("format", "Fallback started"),
    );
    let mut fallback = match attempt_result(download_bounded(deadline, url, cfg, dir).await) {
        Ok(result) => result,
        Err(failure) => {
            trace_event(
                &mut first.events,
                FailureDiagnostic::new("format", "Fallback failed"),
            );
            let mut error = *failure.error;
            error.events = first.events;
            return Err(error);
        }
    };
    if let Some(diagnostic) = fallback.diagnostic {
        trace_event(&mut first.events, diagnostic);
    }
    fallback.events = first.events;
    if is_auth_retry_candidate(&fallback, timed_out(&fallback)) {
        fallback =
            retry_after_cookie_refresh(url, cfg, dir, deadline, Rung::Bounded, fallback).await;
    }
    finish(fallback.selection.files.len());
    Ok(fallback)
}

/// A smaller video that fits the cap is better than the audio-only remnant
/// left by a rejected video+audio pair.
fn size_bounded_formats(max_bytes: u64) -> String {
    format!(
        "b[acodec!=none][filesize<={max_bytes}]/bv[filesize<={max_bytes}]+ba[filesize<={max_bytes}]/bv+ba/b[acodec!=none]"
    )
}

fn is_auth_retry_candidate(result: &DownloadResult, interrupted: bool) -> bool {
    !result.process_ok
        && !result.limited
        && !interrupted
        && result.selection.files.is_empty()
        && result
            .diagnostic
            .is_some_and(|diagnostic| is_cookie_auth_detail(diagnostic.detail))
}

#[derive(Clone, Copy)]
enum Rung<'a> {
    Selected(Option<&'a str>),
    Bounded,
}

async fn retry_after_cookie_refresh(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
    rung: Rung<'_>,
    mut attempt: DownloadResult,
) -> DownloadResult {
    if cfg.cookies_file.is_some()
        && time::Instant::now() < deadline
        && retryable_output(dir, cfg.max_media_bytes).await
        && request_cookie_refresh(cfg, cookie_source(url), deadline, &mut attempt.events).await
        && time::Instant::now() < deadline
    {
        if clear_failed_attempt(dir).await.is_ok() && time::Instant::now() < deadline {
            trace_event(
                &mut attempt.events,
                FailureDiagnostic::new("retry", "Started"),
            );
            let outcome = match rung {
                Rung::Selected(format) => download_selected(deadline, url, cfg, dir, format).await,
                Rung::Bounded => download_bounded(deadline, url, cfg, dir).await,
            };
            match attempt_result(outcome) {
                Ok(retry) => return adopt_retry(attempt, retry),
                Err(failure) => trace_event(
                    &mut attempt.events,
                    FailureDiagnostic::new("retry", failure.detail),
                ),
            }
        } else {
            trace_event(
                &mut attempt.events,
                FailureDiagnostic::new("retry", "Preparation failed"),
            );
        }
    }
    attempt
}

/// Keeps the first attempt's diagnostic when the retry produced nothing usable.
fn adopt_retry(mut attempt: DownloadResult, mut retry: DownloadResult) -> DownloadResult {
    if let Some(diagnostic) = retry.diagnostic {
        trace_event(&mut attempt.events, diagnostic);
    }
    if !retry.process_ok || retry.selection.files.is_empty() {
        retry.diagnostic = attempt.diagnostic;
    }
    retry.events = attempt.events;
    retry
}

fn is_operational(detail: &str) -> bool {
    matches!(
        detail,
        "Launch failed" | "Attempt failed" | "Preparation failed"
    )
}

/// Operational failures never produced a yt-dlp result, so they stay errors.
fn attempt_result(
    outcome: Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    match outcome {
        Ok(result) => Ok(result),
        Err(failure) if is_operational(failure.detail) => Err(failure),
        Err(failure) => Ok(failed_result(*failure.error)),
    }
}

fn timed_out(result: &DownloadResult) -> bool {
    !result.process_ok
        && result
            .diagnostic
            .is_some_and(|diagnostic| diagnostic.detail == "Timeout")
}

fn failed_result(failure: DownloadFailure) -> DownloadResult {
    DownloadResult {
        selection: Selection {
            files: Vec::new(),
            skipped: 0,
            size_skipped: 0,
            limit_skipped: 0,
        },
        description: None,
        file_descriptions: Vec::new(),
        process_ok: false,
        limited: false,
        twitter_photos_failed: false,
        diagnostic: Some(failure.diagnostic),
        events: failure.events,
    }
}

fn attempt_outcome(
    attempt: Result<(DownloadResult, bool), String>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    let (result, interrupted) = match attempt {
        Ok(value) => value,
        Err(reason) => {
            let detail = if reason == "Не удалось запустить yt-dlp" {
                "Launch failed"
            } else {
                "Attempt failed"
            };
            return Err(AttemptFailure::stop(
                Box::new(DownloadFailure::new(reason, "yt-dlp", "Download failed")),
                detail,
            ));
        }
    };
    if !result.selection.files.is_empty() {
        return Ok(result);
    }
    let detail = result
        .diagnostic
        .map_or("Download failed", |diagnostic| diagnostic.detail);
    let failure = Box::new(DownloadFailure {
        reason: "Не удалось скачать видео".into(),
        diagnostic: result
            .diagnostic
            .unwrap_or_else(|| FailureDiagnostic::new("yt-dlp", detail)),
        events: result.events.clone(),
    });
    if interrupted {
        // Resuming only helps the partial file; a recorded skip is evidence the
        // ladder must see, and another attempt cannot unskip it.
        return if result.selection.skipped == 0 {
            Err(AttemptFailure::keep_state(failure, "Timeout"))
        } else {
            Ok(result)
        };
    }
    if is_cookie_auth_detail(detail) {
        return Err(AttemptFailure::stop(failure, detail));
    }
    if result.limited {
        return Err(AttemptFailure::stop(failure, "Temporary storage limit"));
    }
    if !result.process_ok {
        return Err(AttemptFailure::stop(failure, detail));
    }
    Ok(result)
}

pub(crate) async fn download_selected_attempt(
    deadline: time::Instant,
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    format: Option<&str>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    attempt_outcome(download_videos_attempt(url, cfg, dir, deadline, format).await)
}

#[retryable(plan = Download, at_least_once)]
async fn download_selected(
    ctx: AttemptCtx,
    _deadline: time::Instant,
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    format: Option<&str>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    download_selected_attempt(ctx.deadline, url, cfg, dir, format).await
}

#[retryable(plan = DownloadFallback, at_least_once)]
async fn download_bounded(
    ctx: AttemptCtx,
    _deadline: time::Instant,
    url: &Url,
    cfg: &Settings,
    dir: &Path,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    if let Err(reason) = clear_failed_attempt(dir).await {
        return Err(AttemptFailure::stop(
            Box::new(DownloadFailure::new(reason, "yt-dlp", "Download failed")),
            "Preparation failed",
        ));
    }
    let bounded = size_bounded_formats(cfg.max_media_bytes);
    download_selected_attempt(ctx.deadline, url, cfg, dir, Some(&bounded)).await
}

async fn download_videos_attempt(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
    selected_format: Option<&str>,
) -> Result<(DownloadResult, bool), String> {
    let started = time::Instant::now();
    tracing::info!(
        host = url.host_str(),
        format = selected_format,
        "video attempt started"
    );
    let cookie = process_cookies_async(cfg.cookies_file.as_deref(), dir).await?;
    let manifest = dir.join("completed-paths.txt");
    let output = dir.join("%(playlist_index|0)s-%(id)s-%(autonumber)s.%(ext)s");
    let mut cmd = Command::new(&cfg.ytdlp_bin);
    cmd.arg("--quiet")
        .arg("--no-progress")
        .arg("--max-downloads")
        .arg(config().media.max_files.to_string())
        .arg("--playlist-end")
        .arg(config().media.max_files.to_string())
        .arg("--max-filesize")
        .arg(cfg.max_media_bytes.to_string())
        .arg("--output")
        .arg(output)
        .arg("--print-to-file")
        .arg("after_move:filepath")
        .arg(&manifest)
        .arg("--print")
        .arg("after_move:%(filepath)j\t%(title)j\t%(description)j")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // TikTok returns Site Maintenance for Chrome-like UAs on this network;
    // metadata and downloads work with Firefox's User-Agent.
    if url
        .host_str()
        .is_some_and(|host| short_link_host_allowed(host, "tiktok"))
    {
        cmd.arg("--add-header")
            .arg(format!("User-Agent: {TIKTOK_USER_AGENT}"));
        // HEVC (bytevc1) renditions on TikTok are rejected by Telegram inline
        // video playback; put `vcodec:h264` first so H.264 wins over higher-res HEVC.
        cmd.arg("-S").arg("vcodec:h264,res");
    }
    let filter_applied = matches!(
        url.host_str(),
        Some(
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be"
        )
    );
    if filter_applied {
        // yt-dlp rejects live/upcoming and overlong entries before opening a
        // media stream. This is the backstop when the metadata probe fails.
        // Ten retries is yt-dlp's own default, and the outer download deadline
        // still bounds the whole attempt: two retries abandoned a Short whose
        // next connection finished in six seconds.
        cmd.arg("--match-filter")
            .arg(youtube_duration_filter())
            .arg("--socket-timeout")
            .arg("15")
            .arg("--retries")
            .arg("10");
    }
    if image_source(url).is_some() {
        cmd.arg("--ignore-no-formats-error");
    }
    if let Some((_, path)) = &cookie {
        cmd.arg("--cookies").arg(path);
    }
    if let Some(format) = selected_format {
        cmd.arg("-f")
            .arg(format)
            .arg("--merge-output-format")
            .arg("mp4");
    } else if filter_applied {
        // Prefer native Telegram inline-playable H.264 + AAC MP4 on YouTube;
        // fall back to generic video+audio (transcoded via ffmpeg) or standalone audio.
        cmd.arg("-f")
            .arg("bv[vcodec^=avc1][ext=mp4]+ba[acodec^=mp4a][ext=m4a]/b[vcodec^=avc1][acodec^=mp4a][ext=mp4]/bv+ba/b[acodec!=none]/ba");
    } else {
        // Never fall back to a video-only stream; keep standalone audio supported.
        cmd.arg("-f").arg("bv+ba/b[acodec!=none]/ba");
    }
    cmd.arg("--").arg(url.as_str());
    #[cfg(unix)]
    cmd.as_std_mut().process_group(0);
    let child = cmd
        .spawn()
        .map_err(|_| "Не удалось запустить yt-dlp".to_string())?;
    let binary = cfg
        .ytdlp_bin
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("yt-dlp");
    tracing::debug!(binary, "download process spawned");
    let mut process =
        DownloadProcess::new(child).map_err(|_| "Не удалось запустить yt-dlp".to_string())?;
    process.capture_stdout();
    // Checking once per second detects storage overflow before it becomes critical.
    let mut interval = time::interval_at(
        time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    let timeout = time::sleep_until(deadline);
    tokio::pin!(timeout);
    let mut limited = false;
    let mut interrupted = false;
    let status = loop {
        tokio::select! {
            result = process.wait() => break result.map_err(|_| "Ошибка процесса yt-dlp".to_string())?,
            _ = &mut timeout => {
                interrupted = true;
                process.stop();
                break process.wait().await.map_err(|_| "Ошибка процесса yt-dlp".to_string())?;
            }
            _ = interval.tick() => {
                let usage = match disk_usage_async(dir).await {
                    Ok(usage) => usage,
                    Err(_) => {
                        process.stop();
                        let _ = process.wait().await;
                        return Err("Ошибка проверки места для загрузки".into());
                    }
                };
                if usage > cfg.max_media_bytes.saturating_mul(config().media.max_files as u64) {
                    limited = true;
                    process.stop();
                    break process.wait().await.map_err(|_| "Ошибка процесса yt-dlp".to_string())?;
                }
            }
        }
    };
    let label = process.stderr_label(deadline).await;
    let selection = select_media_async(dir, &manifest, cfg.max_media_bytes)
        .await
        .map_err(|_| "Ошибка чтения загруженных файлов".to_string())?;
    let file_descriptions = process
        .stdout_records(deadline)
        .await
        .into_iter()
        .filter(|(path, _)| selection.files.iter().any(|file| file.path == *path))
        .collect();
    // yt-dlp uses exit code 101 for --max-downloads, not just genuine failures.
    let process_ok = !interrupted
        && !limited
        && (status.success()
            || (status.code() == Some(101) && selection.files.len() == config().media.max_files));
    let size_skipped = selection.size_skipped != 0 || label == "Size limit";
    let diagnostic =
        (!process_ok || size_skipped || status.code() == Some(101)).then_some(FailureDiagnostic {
            stage: if !interrupted && !limited && (size_skipped || status.code() == Some(101)) {
                "selection"
            } else {
                "yt-dlp"
            },
            detail: if interrupted {
                "Timeout"
            } else if limited {
                "Temporary storage limit"
            } else if size_skipped {
                "Size limit"
            } else if status.code() == Some(101) {
                "Media limit"
            } else {
                label
            },
            exit_code: status.code(),
        });
    tracing::info!(
        files = selection.files.len(),
        skipped = selection.skipped,
        size_skipped = selection.size_skipped,
        exit_code = status.code(),
        elapsed_ms = elapsed_ms(started),
        "video attempt finished"
    );
    Ok((
        DownloadResult {
            selection,
            process_ok,
            limited,
            twitter_photos_failed: false,
            description: None,
            file_descriptions,
            diagnostic,
            events: Vec::new(),
        },
        interrupted,
    ))
}
