use crate::prelude::*;
use crate::process::DownloadProcess;
use std::process::Command as StdCommand;
use tokio::fs::metadata;
use tokio::task::spawn_blocking;

/// The VLM gets a bounded copy, never the original: a 22 MiB wallpaper is
/// downscaled for the description while the delivered file stays untouched.
const PREVIEW_SIDE: u32 = 2048;
/// JPEG quality scale passed to ffmpeg's `-q:v`.
const PREVIEW_QUALITY: &str = "4";
/// Decoder bound for a compressed image bomb; a 33-megapixel 8K frame and a
/// 4697×3120 wallpaper both pass.
const MAX_PREVIEW_PIXELS: u64 = 40_000_000;
/// How often the growing preview file is checked against `max_bytes`.
const PREVIEW_SIZE_POLL: Duration = Duration::from_millis(300);

/// Waits for ffmpeg while polling the output size, so a preview that grows past
/// `max_bytes` is stopped mid-write instead of after it fills the directory.
#[expect(
    clippy::integer_division_remainder_used,
    reason = "tokio::select! expansion uses modulo on an internal counter"
)]
pub(crate) async fn wait_for_preview(
    process: &mut DownloadProcess,
    output_path: &Path,
    max_bytes: u64,
    deadline: time::Instant,
) -> bool {
    let interval_start = time::Instant::now()
        .checked_add(PREVIEW_SIZE_POLL)
        .unwrap_or_else(time::Instant::now);
    let mut interval = time::interval_at(interval_start, PREVIEW_SIZE_POLL);
    loop {
        tokio::select! {
            result = process.wait() => return result.is_ok_and(|status| status.success()),
            () = time::sleep_until(deadline) => return false,
            _ = interval.tick() => {
                // A missing file only means ffmpeg has not created it yet.
                if let Ok(meta) = metadata(output_path).await
                    && meta.len() > max_bytes
                {
                    return false;
                }
            }
        }
    }
}

/// Produces one ffmpeg pass into a temp JPEG next to the source file.
///
/// The deadline covers decode and encode; the decoder pixel bound and the
/// output byte check keep one image from spending unbounded CPU or RAM. The
/// caller owns the returned temp file and drops it to unlink.
pub(crate) async fn jpeg_preview(
    source: &Path,
    max_bytes: u64,
    deadline: time::Instant,
) -> Option<tempfile::TempPath> {
    if time::Instant::now() >= deadline {
        return None;
    }
    let parent = source.parent()?.to_owned();
    let output = spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix("preview-")
            .suffix(".jpg")
            .tempfile_in(&parent)
            .map(tempfile::NamedTempFile::into_temp_path)
    })
    .await
    .ok()?
    .ok()?;
    let output_path: &Path = output.as_ref();
    let mut cmd = Command::new("ffmpeg");
    let _: &mut Command = cmd
        .arg("-nostdin")
        .arg("-v")
        .arg("error")
        .arg("-y")
        .arg("-max_pixels")
        .arg(MAX_PREVIEW_PIXELS.to_string())
        .arg("-filter_threads")
        .arg("2")
        .arg("-threads:v")
        .arg("2")
        .arg("-i")
        .arg(source)
        .arg("-frames:v")
        .arg("1")
        .arg("-map_metadata")
        .arg("-1")
        .arg("-vf")
        .arg(format!(
            "scale=w='min({PREVIEW_SIDE},iw)':h='min({PREVIEW_SIDE},ih)':force_original_aspect_ratio=decrease"
        ))
        .arg("-q:v")
        .arg(PREVIEW_QUALITY)
        .arg("-f")
        .arg("mjpeg")
        .arg(output_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().ok()?;
    let mut process = DownloadProcess::new(child).ok()?;
    if !wait_for_preview(&mut process, output_path, max_bytes, deadline).await {
        process.stop();
        drop(process.wait().await);
        return None;
    }
    let bytes = metadata(output_path).await.ok()?.len();
    if bytes == 0 || bytes > max_bytes {
        return None;
    }
    tracing::debug!(bytes, "image downscaled to jpeg");
    Some(output)
}
