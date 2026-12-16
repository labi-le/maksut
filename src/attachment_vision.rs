use crate::attachment_image::PreparedAttachment;
use crate::chat_stub::TurnProgress;
use crate::chat_tools::ToolContext;
use crate::media::MediaKind;
use crate::prelude::*;
use crate::tool_progress::ProgressDelay;
use crate::usage::{KIND_MEDIA_DESCRIBE, KIND_SCHEDULED_TASK, UsageSite};
use crate::{image_downscale, media_describe, media_vision, memory, memory_guard};
use tokio::fs as tokio_fs;

/// Reads at most `cap + 1` bytes, so an oversized file is rejected without
/// loading it whole into memory.
async fn read_capped(path: &Path, cap: usize) -> Option<Vec<u8>> {
    let mut file = tokio_fs::File::open(path).await.ok()?;
    let limit = u64::try_from(cap).ok()?.saturating_add(1);
    let mut bytes = Vec::new();
    let _: usize = (&mut file).take(limit).read_to_end(&mut bytes).await.ok()?;
    Some(bytes)
}

/// One bounded VLM pass over a prepared image.
///
/// A missing key, a broken gateway, or a flagged description must never turn a
/// queued attachment into a failed delivery.
pub(crate) async fn describe(
    ctx: &ToolContext<'_>,
    prepared: &PreparedAttachment,
    deadline: time::Instant,
    progress: Option<&TurnProgress>,
    progress_delay: Option<&ProgressDelay>,
) -> Option<String> {
    if prepared.kind != MediaKind::Photo || !media_vision::enabled() {
        return None;
    }
    if time::Instant::now() >= deadline {
        unavailable(prepared, "deadline");
        return None;
    }
    let cap = usize::try_from(config().chat.image_max_bytes).unwrap_or(usize::MAX);
    let (bytes, mime) = if prepared.bytes <= u64::try_from(cap).unwrap_or(u64::MAX) {
        let Some(bytes) = read_capped(&prepared.path, cap).await else {
            unavailable(prepared, "read");
            return None;
        };
        let Some(mime) = image_mime(&prepared.filename) else {
            unavailable(prepared, "mime");
            return None;
        };
        (bytes, mime)
    } else {
        let max_bytes = u64::try_from(cap).unwrap_or(u64::MAX);
        let Some(preview) =
            image_downscale::jpeg_preview(&prepared.path, max_bytes, deadline).await
        else {
            unavailable(prepared, "downscale");
            return None;
        };
        let preview_path: &Path = preview.as_ref();
        let Some(bytes) = read_capped(preview_path, cap).await else {
            unavailable(prepared, "read");
            return None;
        };
        // ffmpeg always emits JPEG, so the declared type must not follow the
        // source file for a downscaled preview.
        (bytes, "image/jpeg")
    };
    if bytes.is_empty() || bytes.len() > cap {
        unavailable(prepared, "bytes");
        return None;
    }
    // `describe_bytes` base64-encodes the image and builds the request body
    // before its first await, so an expired deadline must stop it here.
    if time::Instant::now() >= deadline {
        unavailable(prepared, "deadline");
        return None;
    }
    let vlm_deadline = if let Some(writer) = progress {
        let progress_started = time::Instant::now();
        writer.show("👁 Описываю изображение").await;
        let elapsed = progress_started.elapsed();
        if let Some(delay) = progress_delay {
            delay.add(elapsed);
        }
        deadline.checked_add(elapsed).unwrap_or(deadline)
    } else {
        deadline
    };
    let described = time::timeout_at(
        vlm_deadline,
        media_describe::describe_bytes(&bytes, mime, &ctx.chat.api_key, &ctx.chat.base_url),
    )
    .await
    .ok()
    .flatten();
    let Some((description, usage)) = described else {
        unavailable(prepared, "vlm");
        return None;
    };
    let site = UsageSite {
        chat_id: ctx.chat_id,
        user_id: ctx.user_id,
        author_name: ctx.sender_name.to_owned(),
    };
    let kind = if ctx.scheduled_run {
        KIND_SCHEDULED_TASK
    } else {
        KIND_MEDIA_DESCRIBE
    };
    site.record(ctx.pool, config().garage.describe_model.trim(), kind, usage)
        .await;
    let flags = memory_guard::detect_flags(&description);
    if flags & (memory::FLAG_SECRET | memory::FLAG_INJECTION) != 0 {
        tracing::warn!(
            host = prepared.host.as_deref(),
            path = prepared.url_path.as_deref(),
            "attachment description withheld"
        );
        return None;
    }
    Some(description)
}

/// A description is a best-effort add-on, so failures are debug-level and never
/// carry bytes or the description itself.
fn unavailable(prepared: &PreparedAttachment, stage: &'static str) {
    tracing::debug!(
        host = prepared.host.as_deref(),
        path = prepared.url_path.as_deref(),
        stage,
        "attachment description unavailable"
    );
}

/// MIME type inferred from the filename extension.
fn image_mime(filename: &str) -> Option<&'static str> {
    match filename.rsplit('.').next()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}
