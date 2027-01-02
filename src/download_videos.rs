use crate::*;

/// Returns the deadline `duration` from now, logging when the clock cannot hold it.
fn deadline_after(duration: Duration) -> time::Instant {
    let now = time::Instant::now();
    now.checked_add(duration).unwrap_or_else(|| {
        tracing::error!(?duration, "download deadline overflows the instant range");
        now
    })
}

/// Downloads a video with format probing and fallback chains.
///
/// # Errors
///
/// Returns the failure of the last attempt when no chain produced a result.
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
        );
    };
    let deadline = deadline_after(duration);
    let selected_format = probe_format(url, cfg, dir, deadline).await?;
    let mut first = match attempt_result(
        download_selected(deadline, url, cfg, dir, selected_format.as_deref()).await,
    ) {
        Ok(result) => result,
        Err(failure) => {
            tracing::error!(
                host = url.host_str(),
                path = url.path(),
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
    if first.selection.files.is_empty()
        && first.process_ok
        && !first.limited
        && !interrupted
        && time::Instant::now() < deadline
        && disk_usage_async(dir).await.is_ok_and(|usage| usage > 0)
        && retryable_output(dir, cfg.max_media_bytes).await
    {
        let result = bounded_attempt(url, cfg, dir, deadline, first).await?;
        finish(result.selection.files.len());
        return Ok(result);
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
    let fallback = default_fallback(url, cfg, dir, deadline, first).await?;
    finish(fallback.selection.files.len());
    Ok(fallback)
}

/// Probes the selected format for a single `YouTube` video.
///
/// # Errors
///
/// Returns a metadata failure when the video is too long or is a stream.
async fn probe_format(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
) -> Result<Option<String>, DownloadFailure> {
    if !youtube_single_video(url) {
        return Ok(None);
    }
    match probe_youtube_mp4(url, cfg, dir, deadline).await {
        Ok(format) => Ok(format),
        Err(detail) => {
            tracing::warn!(
                host = url.host_str(),
                path = url.path(),
                detail,
                "youtube probe rejected video"
            );
            Err(DownloadFailure::new(
                "Видео слишком длинное или это стрим; такие ролики не скачиваются.".into(),
                "metadata",
                detail,
            ))
        }
    }
}

/// Runs the size-bounded chain and falls back to the default chain.
///
/// # Errors
///
/// Returns the failure of the default chain when the bounded chain failed and
/// the fallback could not produce a result.
async fn bounded_attempt(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
    mut first: DownloadResult,
) -> Result<DownloadResult, DownloadFailure> {
    if let Ok(mut result) = attempt_result(download_bounded(deadline, url, cfg, dir).await) {
        if let Some(diagnostic) = result.diagnostic {
            trace_event(&mut first.events, diagnostic);
        }
        result.events = first.events;
        if is_auth_retry_candidate(&result, timed_out(&result)) {
            result =
                retry_after_cookie_refresh(url, cfg, dir, deadline, Rung::Bounded, result).await;
        }
        if !result.selection.files.is_empty()
            || result.limited
            || (timed_out(&result)
                && deadline.saturating_duration_since(time::Instant::now())
                    < Duration::from_secs(15))
        {
            return Ok(result);
        }
        first.events = result.events;
    }
    trace_event(
        &mut first.events,
        FailureDiagnostic::new("format", "Size fallback failed"),
    );
    default_fallback(url, cfg, dir, deadline, first).await
}

/// The default chain is the last rung: it runs after a failed selected format
/// and after a failed size-bounded chain, with the caller's whole budget.
///
/// # Errors
///
/// Returns the failure of the default chain, carrying the earlier attempt's
/// journal.
async fn default_fallback(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
    mut first: DownloadResult,
) -> Result<DownloadResult, DownloadFailure> {
    trace_event(
        &mut first.events,
        FailureDiagnostic::new("format", "Fallback started"),
    );
    let mut fallback = match attempt_result(download_default(deadline, url, cfg, dir).await) {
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
            retry_after_cookie_refresh(url, cfg, dir, deadline, Rung::Selected(None), fallback)
                .await;
    }
    Ok(fallback)
}

/// Whether the attempt failed in a way a cookie refresh can fix.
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
/// The download chain a cookie retry must repeat.
enum Rung<'source> {
    /// Retry the selected yt-dlp format.
    Selected(Option<&'source str>),
    /// Retry the size-bounded chain.
    Bounded,
}

/// Retries a failed attempt after refreshing cookies.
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
