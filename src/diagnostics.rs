use crate::Selection;
use crate::prelude::*;
use crate::rich_message::send_quiet_message;
use crate::user_errors::diagnostic_message;
use core::fmt::{self, Display, Write as _};
use sqlx::sqlite::SqliteQueryResult;

/// One failed download stage, with an optional process exit code.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FailureDiagnostic {
    /// Stage that reported the failure.
    pub stage: &'static str,
    /// Machine-readable failure detail.
    pub detail: &'static str,
    /// Exit code when the stage spawned a process.
    pub exit_code: Option<i32>,
}

impl FailureDiagnostic {
    /// Builds a diagnostic without an exit code.
    pub(crate) const fn new(stage: &'static str, detail: &'static str) -> Self {
        Self {
            stage,
            detail,
            exit_code: None,
        }
    }
}

impl Display for FailureDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail)
    }
}

/// A failed download with its user-facing reason and the full event chain.
#[derive(Debug)]
pub(crate) struct DownloadFailure {
    /// Short reason shown to the chat.
    pub reason: String,
    /// Primary failure chosen for display.
    pub diagnostic: FailureDiagnostic,
    /// Ordered events recorded while resolving the failure.
    pub events: Vec<FailureDiagnostic>,
}

impl DownloadFailure {
    /// Builds a failure with an empty event chain.
    pub(crate) const fn new(reason: String, stage: &'static str, detail: &'static str) -> Self {
        Self {
            reason,
            diagnostic: FailureDiagnostic::new(stage, detail),
            events: Vec::new(),
        }
    }
}

/// Appends an event while the chain has room for it.
pub(crate) fn trace_event(events: &mut Vec<FailureDiagnostic>, event: FailureDiagnostic) {
    if events.len() < 12 {
        events.push(event);
    }
}

/// A skip caused by a configured media limit.
///
/// The chat stays silent by design: the operator finds the reason in the log
/// and in `download_failures`. Delivery rejections and unsupported formats
/// are not limit skips.
pub(crate) fn is_limit_skip(diagnostic: &FailureDiagnostic) -> bool {
    diagnostic.stage != "delivery"
        && matches!(
            diagnostic.detail,
            "Video filtered" | "Size limit" | "Media limit" | "Temporary storage limit"
        )
}

/// Journals a limit skip without telling the chat.
pub(crate) fn log_limit_skip(url: &Url, diagnostic: &FailureDiagnostic) {
    tracing::info!(
        stage = diagnostic.stage,
        detail = diagnostic.detail,
        host = url.host_str(),
        path = url.path(),
        "media skipped silently by limit"
    );
}

/// Every skipped item was dropped by a limit, so the cause can stay in the journal.
pub(crate) const fn only_limit_skips(selection: &Selection) -> bool {
    match selection.size_skipped.checked_add(selection.limit_skipped) {
        Some(total) => total == selection.skipped,
        None => false,
    }
}

/// A limit detail is safe only when every skipped item was dropped by a limit;
/// one unsupported or empty file must keep the selection reportable.
pub(crate) const fn limit_selection_detail(selection: &Selection) -> Option<&'static str> {
    if selection.skipped != 0 && only_limit_skips(selection) {
        if selection.size_skipped != 0 {
            Some("Size limit")
        } else {
            Some("Media limit")
        }
    } else {
        None
    }
}

/// Chooses the diagnostic worth showing for a video or authentication
/// failure, falling back to the original one.
pub(crate) fn source_user_diagnostic(
    diagnostic: FailureDiagnostic,
    events: &[FailureDiagnostic],
) -> FailureDiagnostic {
    // Keep the video/authentication origin in the journal, but display the actionable failure.
    if diagnostic.stage != "yt-dlp"
        || !matches!(
            diagnostic.detail,
            "Authentication required" | "Cookies expired" | "Download failed"
        )
    {
        return diagnostic;
    }
    events
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event.stage,
                "yt-dlp" | "metadata" | "photo-page" | "photo-cdn"
            ) || (event.stage == "selection" && event.detail == "Size limit")
                || (event.stage == "retry"
                    && matches!(
                        event.detail,
                        "Launch failed" | "Attempt failed" | "Preparation failed"
                    ))
        })
        .copied()
        .unwrap_or(diagnostic)
}
/// `[источник: host]` only: the failure chain belongs in the journal and the
/// logs, not in a chat message read by every group member.
pub(crate) fn format_failure_context(url: &Url) -> String {
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .trim_start_matches("m.");
    if host.is_empty() {
        String::new()
    } else {
        format!(" [источник: {host}]")
    }
}

/// Records a failure with no event chain.
pub(crate) async fn record_failure(pool: &SqlitePool, url: &Url, failure: FailureDiagnostic) {
    record_failure_with_events(pool, url, failure, &[]).await;
}

/// Records a failure and its event chain, keeping only the newest 200 rows.
pub(crate) async fn record_failure_with_events(
    pool: &SqlitePool,
    url: &Url,
    failure: FailureDiagnostic,
    events: &[FailureDiagnostic],
) {
    let result = async {
        let mut transaction = pool.begin().await?;
        let rowid = sqlx::query("INSERT INTO download_failures (url_host, url_path, stage, detail, exit_code) VALUES (?, ?, ?, ?, ?)")
            .bind(url.host_str().unwrap_or(""))
            .bind(url.path())
            .bind(failure.stage)
            .bind(failure.detail)
            .bind(failure.exit_code)
            .execute(&mut *transaction).await?.last_insert_rowid();
        for (index, event) in events.iter().take(12).enumerate() {
            let _: SqliteQueryResult =
                sqlx::query("INSERT INTO download_failure_events (failure_rowid, event_index, stage, detail, exit_code) VALUES (?, ?, ?, ?, ?)")
                    .bind(rowid).bind(i64::try_from(index).map_or(i64::MAX, |position| position.saturating_add(1))).bind(event.stage).bind(event.detail)
                    .bind(event.exit_code).execute(&mut *transaction).await?;
        }
        if events.is_empty() {
            let _: SqliteQueryResult =
                sqlx::query("INSERT INTO download_failure_events (failure_rowid, event_index, stage, detail, exit_code) VALUES (?, 1, ?, ?, ?)")
                    .bind(rowid).bind(failure.stage).bind(failure.detail).bind(failure.exit_code)
                    .execute(&mut *transaction).await?;
        }
        let _: SqliteQueryResult =
            sqlx::query("DELETE FROM download_failure_events WHERE failure_rowid NOT IN (SELECT rowid FROM download_failures ORDER BY rowid DESC LIMIT 200)")
                .execute(&mut *transaction).await?;
        let _: SqliteQueryResult =
            sqlx::query("DELETE FROM download_failures WHERE rowid NOT IN (SELECT rowid FROM download_failures ORDER BY rowid DESC LIMIT 200)")
                .execute(&mut *transaction).await?;
        transaction.commit().await
    }.await;
    if result.is_ok() {
        tracing::info!(
            stage = failure.stage,
            detail = failure.detail,
            host = url.host_str(),
            path = url.path(),
            events = events.len(),
            "download failure recorded"
        );
    } else {
        tracing::error!(
            stage = failure.stage,
            detail = failure.detail,
            host = url.host_str(),
            path = url.path(),
            "unable to record download failure"
        );
    }
}

/// Journals an incomplete delivery and, unless every skip was a limit skip,
/// tells the chat why.
pub(crate) async fn report_incomplete_delivery(
    bot: &Bot,
    chat_id: ChatId,
    cfg: &crate::Settings,
    url: &Url,
    result: crate::DownloadResult,
    report: crate::DeliveryReport,
) {
    let skipped = result.selection.skipped;
    let selection_detail = limit_selection_detail(&result.selection).unwrap_or("Media skipped");
    let diagnostic = if let Some(error) = &report.error {
        error.diagnostic
    } else if let Some(failure) = result.diagnostic {
        failure
    } else if result.twitter_photos_failed {
        FailureDiagnostic::new("metadata", "Photo metadata failed")
    } else {
        FailureDiagnostic::new("selection", selection_detail)
    };
    let user_diagnostic = source_user_diagnostic(diagnostic, &result.events);
    let mut events = result.events;
    if skipped != 0 && diagnostic.stage != "selection" {
        trace_event(
            &mut events,
            FailureDiagnostic::new("selection", selection_detail),
        );
    }
    if report.error.is_some() || events.is_empty() {
        trace_event(&mut events, diagnostic);
    }
    record_failure_with_events(&cfg.database, url, diagnostic, &events).await;
    if report.error.is_none()
        && !result.twitter_photos_failed
        && only_limit_skips(&result.selection)
        && is_limit_skip(&diagnostic)
    {
        log_limit_skip(url, &diagnostic);
        return;
    }
    let mut warning = format!(
        "Не все медиа доставлены (отправлено {} из {}); исходная ссылка сохранена.",
        report.delivered,
        result.selection.files.len().saturating_add(skipped)
    );
    if result.limited || !result.process_ok {
        warning.push_str(if result.limited {
            " Достигнут лимит места во временной папке."
        } else {
            " Загрузка завершилась с ошибкой."
        });
    }
    if result.twitter_photos_failed {
        warning.push_str(" Фото X не удалось извлечь.");
    }
    if result.selection.size_skipped != 0 || skipped != 0 {
        _ = if result.selection.size_skipped != 0 {
            write!(
                warning,
                " Пропущено из-за лимита размера: {}.",
                result.selection.size_skipped
            )
        } else {
            write!(warning, " Некоторые файлы пропущены ({skipped} шт.).")
        };
    }
    warning.push(' ');
    if let Some(error) = report.error {
        warning.push_str(&error.reason);
    } else {
        warning.push_str(&diagnostic_message(user_diagnostic, cfg.max_media_bytes));
    }
    warning.push_str(&format_failure_context(url));
    let _: bool = send_quiet_message(bot, chat_id, warning).await;
}
