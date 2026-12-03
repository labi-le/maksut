use crate::attachment_image::{AttachmentOrigin, prepare};
use crate::attachment_vision::describe;
use crate::chat_tools::{ToolContext, ToolState, ack_lookup};
use crate::media::MediaKind;
use crate::prelude::*;
use crate::research_attachments::{ResearchAttachment, push_bounded};
use tokio::fs::remove_file;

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
        let filename = attachment.filename.clone();
        let _: bool = push_bounded(&mut state.research.attachments, attachment, limit);
        return format!("файл {filename} будет отправлен в чат вместе с ответом");
    }
    // A second call for the same image would download it again and then be
    // dropped by `push_bounded`, leaving the saved file behind.
    if let Some(queued) = state
        .research
        .attachments
        .iter()
        .find(|queued| queued.url == attachment.url)
    {
        let name = queued.prepared.as_ref().map_or_else(
            || attachment.filename.clone(),
            |prepared| prepared.display_name(&attachment.filename),
        );
        return format!("картинка {name} уже в очереди на отправку");
    }
    let settings = config();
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
    if allowed.is_zero() {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            "attachment budget exhausted"
        );
        return "не отправлено: лимит времени на вложения; попробуй другую ссылку из поиска"
            .to_owned();
    }
    let started = time::Instant::now();
    let deadline = started.checked_add(allowed).unwrap_or(started);
    let result = prepare(
        ctx.chat.attachment_fetcher.as_ref(),
        url,
        cap,
        &dir,
        deadline,
    )
    .await;
    match result {
        Ok(prepared) => {
            let origin = prepared.origin;
            let filename = prepared.display_name(&attachment.filename);
            // The limit is checked before any paid vision call: a full queue must
            // not spend tokens or turn budget describing a file it will drop.
            if state.research.attachments.len() >= limit
                || state
                    .research
                    .attachments
                    .iter()
                    .any(|existing| existing.url == attachment.url)
            {
                // The download already ran, so its cost counts even when the
                // file is dropped.
                state.attachment_budget = Some(allowed.saturating_sub(started.elapsed()));
                drop(remove_file(&prepared.path).await);
                return "лимит вложений на ответ".to_owned();
            }
            let description = describe(ctx, &prepared, deadline).await;
            // Description time counts too: the turn budget bounds every
            // attachment step that holds the chat turn, not only the download.
            state.attachment_budget = Some(allowed.saturating_sub(started.elapsed()));
            let path = prepared.path.clone();
            attachment.prepared = Some(prepared);
            if !push_bounded(&mut state.research.attachments, attachment, limit) {
                drop(remove_file(&path).await);
                return "лимит вложений на ответ".to_owned();
            }
            let mut message = match origin {
                AttachmentOrigin::Direct => format!("картинка {filename} готова к отправке"),
                AttachmentOrigin::Page => format!(
                    "картинка {filename} готова к отправке, но это превью страницы, а не сам файл по ссылке"
                ),
            };
            if let Some(vision_text) = description {
                message.push_str("\nна картинке: ");
                message.push_str(&vision_text);
            }
            message
        }
        Err(error) => {
            state.attachment_budget = Some(allowed.saturating_sub(started.elapsed()));
            tracing::warn!(
                category = error.category(),
                reason = %error.user_reason(),
                host = error.host.as_deref(),
                path = error.path.as_deref(),
                status = error.status,
                content_kind = error.content_kind,
                "attachment rejected"
            );
            format!(
                "не отправлено: {}; попробуй другую ссылку из поиска",
                error.user_reason()
            )
        }
    }
}
