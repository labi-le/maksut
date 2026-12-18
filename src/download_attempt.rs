use crate::user_errors::internal_reason;
use crate::*;
use std::process::ExitStatus;

/// A smaller video that fits the cap is better than the audio-only remnant
/// left by a rejected video+audio pair.
fn size_bounded_formats(max_bytes: u64) -> String {
    format!(
        "b[acodec!=none][filesize<={max_bytes}]/bv[filesize<={max_bytes}]+ba[filesize<={max_bytes}]/bv+ba/b[acodec!=none]"
    )
}

/// Whether a failure happened before yt-dlp produced any result.
fn is_operational(detail: &str) -> bool {
    matches!(
        detail,
        "Launch failed" | "Attempt failed" | "Preparation failed"
    )
}

/// Operational failures never produced a yt-dlp result, so they stay errors.
///
/// # Errors
///
/// Returns the failure unchanged when it is operational; every other failure is
/// converted into a completed-but-empty `DownloadResult`.
pub(crate) fn attempt_result(
    outcome: Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    match outcome {
        Ok(result) => Ok(result),
        Err(failure) if is_operational(failure.detail) => Err(failure),
        Err(failure) => Ok(failed_result(*failure.error)),
    }
}

/// Whether the attempt ended because its deadline expired.
pub(crate) fn timed_out(result: &DownloadResult) -> bool {
    !result.process_ok
        && result
            .diagnostic
            .is_some_and(|diagnostic| diagnostic.detail == "Timeout")
}

/// Converts a yt-dlp failure into the empty result the retry ladder inspects.
fn failed_result(failure: DownloadFailure) -> DownloadResult {
    let limited = failure.diagnostic.detail == "Temporary storage limit";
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
        limited,
        twitter_photos_failed: false,
        diagnostic: Some(failure.diagnostic),
        events: failure.events,
    }
}

/// Classifies one finished attempt for the retry driver.
///
/// # Errors
///
/// Returns an `AttemptFailure` when the attempt must not be retried as a
/// normal miss: launch and preparation problems, authentication errors, storage
/// limits, and timeouts that should preserve the partial file.
pub(crate) fn attempt_outcome(
    attempt: Result<(DownloadResult, bool), String>,
    retry_interrupted: bool,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    let (result, interrupted) = match attempt {
        Ok(value) => value,
        Err(reason) => {
            let detail = if reason.starts_with("Не удалось запустить yt-dlp") {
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
        return if result.selection.skipped == 0 && retry_interrupted {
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

/// Runs one selected-format attempt and classifies its outcome.
///
/// # Errors
///
/// Returns the failure classification produced by `attempt_outcome`.
pub(crate) async fn download_selected_attempt(
    deadline: time::Instant,
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    format: Option<&str>,
    retry_interrupted: bool,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    attempt_outcome(
        download_videos_attempt(url, cfg, dir, deadline, format).await,
        retry_interrupted,
    )
}

#[retryable(plan = Download, at_least_once)]
pub(crate) async fn download_selected(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    format: Option<&str>,
) -> Result<DownloadResult, AttemptFailure<Box<DownloadFailure>>> {
    // The 45s attempt window belongs to the selected-format probe; a generic
    // chain has no probe and must keep the caller's whole media budget.
    download_selected_attempt(
        attempt_deadline(format.is_some(), ctx.deadline, deadline),
        url,
        cfg,
        dir,
        format,
        config().retry.download.retry_transport,
    )
    .await
}

/// Deadline for one attempt: the plan window for a selected format, otherwise
/// the caller's whole media budget.
pub(crate) const fn attempt_deadline(
    selected: bool,
    plan_deadline: time::Instant,
    overall: time::Instant,
) -> time::Instant {
    if selected { plan_deadline } else { overall }
}

#[retryable(plan = DownloadFallback, at_least_once)]
pub(crate) async fn download_bounded(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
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
    download_selected_attempt(
        ctx.deadline.min(deadline),
        url,
        cfg,
        dir,
        Some(&bounded),
        config().retry.download_fallback.retry_transport,
    )
    .await
}

#[retryable(plan = DownloadFallback, at_least_once)]
pub(crate) async fn download_default(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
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
    download_selected_attempt(
        ctx.deadline.min(deadline),
        url,
        cfg,
        dir,
        None,
        config().retry.download_fallback.retry_transport,
    )
    .await
}

/// Runs one yt-dlp attempt and reports the drained process result.
///
/// # Errors
///
/// Returns a message when the process cannot start, cannot be awaited, or the
/// disk check fails.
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
    let cookie_path = cookie.as_ref().map(|(_, path)| path.as_path());
    let mut process =
        spawn_download_process(cfg, url, &output, &manifest, cookie_path, selected_format)?;
    let (status, limited, interrupted) =
        drain_download(&mut process, dir, cfg.max_media_bytes, deadline).await?;
    let label = process.stderr_label(deadline).await;
    let (selection, file_descriptions) =
        collect_attempt_media(&mut process, dir, &manifest, cfg.max_media_bytes, deadline).await?;
    Ok((
        finish_attempt_result(
            (status, limited, interrupted),
            selection,
            file_descriptions,
            started,
            label,
        ),
        interrupted,
    ))
}

/// Spawns yt-dlp for one attempt with its stdout captured.
///
/// # Errors
///
/// Returns a message when the process cannot be started.
fn spawn_download_process(
    cfg: &Settings,
    url: &Url,
    output: &Path,
    manifest: &Path,
    cookie_path: Option<&Path>,
    selected_format: Option<&str>,
) -> Result<DownloadProcess, String> {
    let mut cmd = download_command(cfg, url, output, manifest, cookie_path, selected_format);
    let child = cmd.spawn().map_err(|error| {
        internal_reason(error, "yt-dlp spawn failed", "Не удалось запустить yt-dlp")
    })?;
    let binary = cfg
        .ytdlp_bin
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("yt-dlp");
    tracing::debug!(binary, "download process spawned");
    let mut process = DownloadProcess::new(child).map_err(|error| {
        internal_reason(error, "yt-dlp spawn failed", "Не удалось запустить yt-dlp")
    })?;
    process.capture_stdout();
    Ok(process)
}

/// Collects the media and descriptions left behind by a finished attempt.
///
/// # Errors
///
/// Returns a message when the downloaded files cannot be read.
async fn collect_attempt_media(
    process: &mut DownloadProcess,
    dir: &Path,
    manifest: &Path,
    max_media_bytes: u64,
    deadline: time::Instant,
) -> Result<(Selection, Vec<(PathBuf, String)>), String> {
    let selection = select_media_async(dir, manifest, max_media_bytes)
        .await
        .map_err(|error| {
            internal_reason(
                error,
                "reading downloaded files failed",
                "Ошибка чтения загруженных файлов",
            )
        })?;
    let file_descriptions = process
        .stdout_records(deadline)
        .await
        .into_iter()
        .filter(|(path, _)| selection.files.iter().any(|file| file.path == *path))
        .collect();
    Ok((selection, file_descriptions))
}

/// Builds the attempt result and records its outcome.
fn finish_attempt_result(
    (status, limited, interrupted): (ExitStatus, bool, bool),
    selection: Selection,
    file_descriptions: Vec<(PathBuf, String)>,
    started: time::Instant,
    label: &'static str,
) -> DownloadResult {
    let (process_ok, diagnostic) =
        classify_finished_attempt(status, interrupted, limited, &selection, label);
    tracing::info!(
        files = selection.files.len(),
        skipped = selection.skipped,
        size_skipped = selection.size_skipped,
        exit_code = status.code(),
        elapsed_ms = elapsed_ms(started),
        "video attempt finished"
    );
    DownloadResult {
        selection,
        process_ok,
        limited,
        twitter_photos_failed: false,
        description: None,
        file_descriptions,
        diagnostic,
        events: Vec::new(),
    }
}

/// Reports whether the attempt produced media and which diagnostic describes it.
fn classify_finished_attempt(
    status: ExitStatus,
    interrupted: bool,
    limited: bool,
    selection: &Selection,
    label: &'static str,
) -> (bool, Option<FailureDiagnostic>) {
    let exit_code = status.code();
    // yt-dlp reports `--max-downloads` as exit code 101, not only genuine failures.
    let reached_media_limit =
        exit_code == Some(101_i32) && selection.files.len() == config().media.max_files;
    let process_ok = !interrupted && !limited && (status.success() || reached_media_limit);
    let size_skipped = selection.size_skipped != 0 || label == "Size limit";
    let diagnostic =
        (!process_ok || size_skipped || exit_code == Some(101_i32)).then_some(FailureDiagnostic {
            stage: if !interrupted && !limited && (size_skipped || exit_code == Some(101_i32)) {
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
            } else if exit_code == Some(101_i32) {
                "Media limit"
            } else {
                label
            },
            exit_code,
        });
    (process_ok, diagnostic)
}

/// Builds the yt-dlp command for one attempt.
fn download_command(
    cfg: &Settings,
    url: &Url,
    output: &Path,
    manifest: &Path,
    cookie_path: Option<&Path>,
    selected_format: Option<&str>,
) -> Command {
    let mut cmd = Command::new(&cfg.ytdlp_bin);
    let _base: &mut Command = cmd
        .arg("--quiet")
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
        .arg(manifest)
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
        let _tiktok: &mut Command = cmd
            .arg("--add-header")
            .arg(format!("User-Agent: {TIKTOK_USER_AGENT}"))
            .arg("-S")
            .arg("vcodec:h264,res");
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
        let _youtube: &mut Command = cmd
            .arg("--match-filter")
            .arg(youtube_duration_filter())
            .arg("--socket-timeout")
            .arg("15")
            .arg("--retries")
            .arg("10");
    }
    if image_source(url).is_some() {
        let _image: &mut Command = cmd.arg("--ignore-no-formats-error");
    }
    if let Some(path) = cookie_path {
        let _cookies: &mut Command = cmd.arg("--cookies").arg(path);
    }
    if let Some(format) = selected_format {
        let _format: &mut Command = cmd
            .arg("-f")
            .arg(format)
            .arg("--merge-output-format")
            .arg("mp4");
    } else if filter_applied {
        // Prefer native Telegram inline-playable H.264 + AAC MP4 on YouTube;
        // fall back to generic video+audio (transcoded via ffmpeg) or standalone audio.
        let _format: &mut Command = cmd
            .arg("-f")
            .arg("bv[vcodec^=avc1][ext=mp4]+ba[acodec^=mp4a][ext=m4a]/b[vcodec^=avc1][acodec^=mp4a][ext=mp4]/bv+ba/b[acodec!=none]/ba");
    } else {
        // Never fall back to a video-only stream; keep standalone audio supported.
        let _format: &mut Command = cmd.arg("-f").arg("bv+ba/b[acodec!=none]/ba");
    }
    let _url: &mut Command = cmd.arg("--").arg(url.as_str());
    #[cfg(unix)]
    let _group = cmd.as_std_mut().process_group(0);
    cmd
}

/// Polls the yt-dlp process until exit, timeout, or storage overflow.
///
/// # Errors
///
/// Returns a message when the process cannot be awaited or the disk check fails.
#[expect(
    clippy::integer_division_remainder_used,
    reason = "tokio::select! expansion uses modulo on an internal counter"
)]
async fn drain_download(
    process: &mut DownloadProcess,
    dir: &Path,
    max_media_bytes: u64,
    deadline: time::Instant,
) -> Result<(ExitStatus, bool, bool), String> {
    // Checking once per second detects storage overflow before it becomes critical.
    let tick = time::Instant::now()
        .checked_add(Duration::from_secs(1))
        .unwrap_or_else(time::Instant::now);
    let mut interval = time::interval_at(tick, Duration::from_secs(1));
    let timeout = time::sleep_until(deadline);
    tokio::pin!(timeout);
    let mut limited = false;
    let mut interrupted = false;
    let status = loop {
        tokio::select! {
            result = process.wait() => break result.map_err(|error| internal_reason(error, "yt-dlp wait failed", "Ошибка процесса yt-dlp"))?,
            () = &mut timeout => {
                interrupted = true;
                process.stop();
                break process.wait().await.map_err(|error| internal_reason(error, "yt-dlp wait failed", "Ошибка процесса yt-dlp"))?;
            }
            _ = interval.tick() => {
                let Ok(usage) = disk_usage_async(dir).await else {
                    process.stop();
                    drop(process.wait().await);
                    return Err("Ошибка проверки места для загрузки".into());
                };
                if usage
                    > max_media_bytes
                        .saturating_mul(u64::try_from(config().media.max_files).unwrap_or(u64::MAX))
                {
                    limited = true;
                    process.stop();
                    break process.wait().await.map_err(|error| internal_reason(error, "yt-dlp wait failed", "Ошибка процесса yt-dlp"))?;
                }
            }
        }
    };
    Ok((status, limited, interrupted))
}
