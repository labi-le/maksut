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
                // The first attempt's journal must ride on the bounded result so
                // a cookie refresh preserves its retry steps.
                result.events = first.events;
                if is_auth_retry_candidate(&result, timed_out(&result)) {
                    result =
                        retry_after_cookie_refresh(url, cfg, dir, deadline, Rung::Bounded, result)
                            .await;
                }
                // The size-bounded chain is a preference, not a dead end: if it
                // produced nothing usable, the default chain still runs.
                if !result.selection.files.is_empty()
                    || result.limited
                    || (timed_out(&result)
                        && deadline.saturating_duration_since(time::Instant::now())
                            < Duration::from_secs(15))
                {
                    finish(result.selection.files.len());
                    return Ok(result);
                }
                // The bounded chain failed; hand its journal back so the default
                // chain keeps every diagnostic.
                first.events = result.events;
                trace_event(
                    &mut first.events,
                    FailureDiagnostic::new("format", "Size fallback failed"),
                );
                let fallback = default_fallback(url, cfg, dir, deadline, first).await?;
                finish(fallback.selection.files.len());
                return Ok(fallback);
            }
            Err(_) => {
                trace_event(
                    &mut first.events,
                    FailureDiagnostic::new("format", "Size fallback failed"),
                );
                let fallback = default_fallback(url, cfg, dir, deadline, first).await?;
                finish(fallback.selection.files.len());
                return Ok(fallback);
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
    let fallback = default_fallback(url, cfg, dir, deadline, first).await?;
    finish(fallback.selection.files.len());
    Ok(fallback)
}

/// The default chain is the last rung: it runs after a failed selected format
/// and after a failed size-bounded chain, with the caller's whole budget.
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
