use crate::attachment_image::{
    AttachmentError, AttachmentOrigin, prepare, validate_attachment_url,
};
use crate::attachment_vision::describe;
use crate::chat_incidents;
use crate::chat_tools::{ToolContext, ToolState, ack_lookup};
use crate::media::MediaKind;
use crate::prelude::*;
use crate::research_attachments::{QueueRejection, ResearchAttachment, queue_rejection};
use crate::tool_progress::{self, ProgressDelay};

/// Keeps queued file answers from claiming delivery, reading, or file contents.
const FILE_DELIVERY_WARNING: &str = "; содержимое файла не читалось, известны только имя файла и статус очереди. Доставка в Telegram ещё не подтверждена. Не говори, что файл уже отправлен или прочитан.";

/// Keeps photo queue answers from claiming Telegram delivery already happened.
const IMAGE_DELIVERY_WARNING: &str =
    ". Доставка в Telegram ещё не подтверждена. Не говори, что картинка уже отправлена.";

/// Resolves one `read_url` attachment for the reply.
///
/// A photo is downloaded, sniffed and described inside the turn so the answer
/// can say what is on it and whether it will actually arrive; every other kind
/// stays a promise the send step keeps or reports, because only an image gives
/// the model a reason it can act on right away.
pub(crate) async fn queue(
    ctx: &ToolContext<'_>,
    state: &mut ToolState,
    mut attachment: ResearchAttachment,
    limit: usize,
) -> String {
    state.read_url_calls = state.read_url_calls.saturating_add(1);
    ack_lookup(ctx, state);
    let Ok(url) = Url::parse(&attachment.url) else {
        return "не отправлено: ссылка невалидна; попробуй другую ссылку из поиска".to_owned();
    };
    if attachment.kind() != MediaKind::Photo {
        return queue_file_attachment(state, attachment, limit);
    }
    // A second call for the same image would download it again and queue a
    // second copy, so the URL is matched before the fetch.
    if let Some(queued) = state
        .research
        .attachments
        .iter()
        .find(|queued| queued.url == attachment.url)
    {
        let prepared = queued
            .prepared
            .as_ref()
            .map(|prepared| prepared.display_name(&attachment.filename));
        let name = prepared.as_deref().unwrap_or(attachment.filename.as_str());
        return format!("картинка {name} уже в очереди на отправку{IMAGE_DELIVERY_WARNING}");
    }
    let settings = config();
    // A full queue can never accept the download, so check it before spending
    // bandwidth on the fetch.
    if state.research.attachments.len() >= limit {
        return "лимит вложений на ответ".to_owned();
    }
    // Beyond either cap the file can never be delivered, so the fetch must not
    // spend bandwidth on it.
    let max_bytes = settings
        .research
        .attachment_max_bytes
        .min(settings.telegram.file_limit_bytes);
    let cap = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let dir = PathBuf::from(&settings.paths.download_dir);
    // Every attachment step inside this call spends the turn budget; a slow LLM
    // round between two `read_url` calls must not expire the second attempt.
    let allowed = *state
        .attachment_budget
        .get_or_insert_with(|| Duration::from_secs(settings.read_url.total_timeout_secs));
    if let Some(rejection) = attachment_rejection(ctx, state, &url, allowed).await {
        return rejection;
    }
    if let Some(writer) = ctx.progress {
        writer
            .begin(&format!(
                "🖼 Скачиваю изображение с {}",
                tool_progress::host_label(&url)
            ))
            .await;
    }
    let progress_delay = ProgressDelay::default();
    let started = time::Instant::now();
    let base_deadline = started.checked_add(allowed).unwrap_or(started);
    let result = prepare(
        ctx.chat.attachment_fetcher.as_ref(),
        url,
        cap,
        &dir,
        base_deadline,
        ctx.progress,
        Some(&progress_delay),
    )
    .await;
    match result {
        Ok(prepared) => {
            let origin = prepared.origin;
            let filename = prepared.display_name(&attachment.filename);
            let description = describe(
                ctx,
                &prepared,
                progress_delay.extend(base_deadline),
                ctx.progress,
                Some(&progress_delay),
            )
            .await;
            // Description time counts too: the turn budget bounds every
            // attachment step that holds the chat turn, not only the download.
            state.attachment_budget = Some(
                allowed.saturating_sub(started.elapsed().saturating_sub(progress_delay.spent())),
            );
            attachment.prepared = Some(prepared);
            state.research.attachments.push(attachment);
            let mut message = match origin {
                AttachmentOrigin::Direct => {
                    format!("картинка {filename} готова к отправке{IMAGE_DELIVERY_WARNING}")
                }
                AttachmentOrigin::Page => format!(
                    "картинка {filename} готова к отправке, но это превью страницы, а не сам файл по ссылке{IMAGE_DELIVERY_WARNING}"
                ),
            };
            if let Some(vision_text) = description {
                message.push_str("\nна картинке: ");
                message.push_str(&vision_text);
            }
            message
        }
        Err(error) => {
            failed_attachment(ctx, state, &error, allowed, started, &progress_delay).await
        }
    }
}

/// Queues a non-photo attachment and reports its actual queue state.
fn queue_file_attachment(
    state: &mut ToolState,
    attachment: ResearchAttachment,
    limit: usize,
) -> String {
    match queue_rejection(&state.research.attachments, &attachment, limit) {
        Some(QueueRejection::Duplicate(queued)) => {
            let filename = queued.filename.as_str();
            return format!("файл {filename} уже в очереди на отправку{FILE_DELIVERY_WARNING}");
        }
        Some(QueueRejection::Full) => return "лимит вложений на ответ".to_owned(),
        None => {}
    }
    let filename = attachment.filename.as_str();
    let message = format!("файл {filename} добавлен в очередь на отправку{FILE_DELIVERY_WARNING}");
    state.research.attachments.push(attachment);
    message
}

/// Checks the turn budget and URL guards before any progress or download starts.
async fn attachment_rejection(
    ctx: &ToolContext<'_>,
    state: &mut ToolState,
    url: &Url,
    allowed: Duration,
) -> Option<String> {
    if allowed.is_zero() {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            "attachment budget exhausted"
        );
        return Some(
            "не отправлено: лимит времени на вложения; попробуй другую ссылку из поиска".to_owned(),
        );
    }
    let error = validate_attachment_url(url).err()?;
    let started = time::Instant::now();
    let progress_delay = ProgressDelay::default();
    Some(failed_attachment(ctx, state, &error, allowed, started, &progress_delay).await)
}

/// Accounts one failed attachment download and returns the model-facing reason.
async fn failed_attachment(
    ctx: &ToolContext<'_>,
    state: &mut ToolState,
    error: &AttachmentError,
    allowed: Duration,
    started: time::Instant,
    progress_delay: &ProgressDelay,
) -> String {
    state.attachment_budget =
        Some(allowed.saturating_sub(started.elapsed().saturating_sub(progress_delay.spent())));
    record_attachment_failure(ctx, error).await;
    tracing::warn!(
        category = error.category(),
        reason = %error.user_reason(),
        host = error.host.as_deref(),
        path = error.path.as_deref(),
        status = error.status,
        content_kind = error.content_kind,
        retry_after = ?error.retry_after,
        "attachment rejected"
    );
    format!(
        "не отправлено: {}; попробуй другую ссылку из поиска",
        error.user_reason()
    )
}

/// Records one rejected attachment without the URL or its path.
async fn record_attachment_failure(ctx: &ToolContext<'_>, error: &AttachmentError) {
    chat_incidents::record(
        ctx.pool,
        chat_incidents::Incident {
            chat_id: ctx.chat_id.0,
            message_id: ctx.message_id,
            kind: "attachment_fetch_failed",
            detail: error.category(),
            value: i64::from(error.status.unwrap_or(0)),
        },
    )
    .await;
}
