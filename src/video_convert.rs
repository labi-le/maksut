use crate::user_errors::internal_reason;
use crate::*;
use core::str::from_utf8;
use std::io::Result as IoResult;
use std::process::Command as StdCommand;
use std::process::ExitStatus;
use tokio::fs::{metadata, remove_file};
use tokio::task::spawn_blocking;

/// Returns whether the file extension names a container this build converts.
pub(crate) fn convertible_video(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["webm", "mkv", "mov", "avi", "m4v", "3gp"]
                .iter()
                .any(|item| ext.eq_ignore_ascii_case(item))
        })
}

// Uppercase V excludes attached pictures, thumbnails and cover art.
/// Probes the selected video stream for its pixel dimensions.
///
/// # Errors
///
/// Returns an error when ffprobe cannot start, fails, times out, or reports malformed dimensions.
pub(crate) async fn video_dimensions(
    path: &Path,
    deadline: time::Instant,
    selector: &str,
) -> Result<Option<(u32, u32)>, String> {
    let mut cmd = Command::new("ffprobe");
    let _: &mut Command = cmd
        .arg("-v")
        .arg("error")
        .arg("-select_streams")
        .arg(selector)
        .arg("-show_entries")
        .arg("stream=width,height")
        .arg("-of")
        .arg("csv=p=0")
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut process = DownloadProcess::new(child).map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut stdout = process.take_stdout(128).map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut output = Vec::new();
    let result = time::timeout_at(deadline, async {
        let _: usize = stdout.read_to_end(&mut output).await?;
        process.wait().await
    })
    .await;
    match result {
        Ok(Ok(status)) if status.success() => {
            if output.is_empty() {
                return Ok(None);
            }
            let text = from_utf8(&output).map_err(|error| {
                internal_reason(
                    error,
                    "invalid video dimensions",
                    "Некорректные размеры видео",
                )
            })?;
            let (width, height) = text
                .trim()
                .split_once(',')
                .ok_or("Некорректные размеры видео")?;
            let parsed_width = width.parse::<u32>().map_err(|error| {
                internal_reason(
                    error,
                    "invalid video dimensions",
                    "Некорректные размеры видео",
                )
            })?;
            let parsed_height = height.parse::<u32>().map_err(|error| {
                internal_reason(
                    error,
                    "invalid video dimensions",
                    "Некорректные размеры видео",
                )
            })?;
            if parsed_width == 0 || parsed_height == 0 {
                return Err("Некорректные размеры видео".into());
            }
            Ok(Some((parsed_width, parsed_height)))
        }
        _ => Err("Не удалось проверить видеопоток".into()),
    }
}

/// Verifies the file has an audio stream.
///
/// # Errors
///
/// Returns an error when ffprobe cannot start, fails, times out, or reports no audio stream.
pub(crate) async fn require_video_audio(
    path: &Path,
    deadline: time::Instant,
) -> Result<(), String> {
    let mut cmd = Command::new("ffprobe");
    let _: &mut Command = cmd
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut process = DownloadProcess::new(child).map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut stdout = process.take_stdout(128).map_err(|error| {
        internal_reason(
            error,
            "ffprobe spawn failed",
            "Не удалось запустить ffprobe",
        )
    })?;
    let mut output = Vec::new();
    let result = time::timeout_at(deadline, async {
        let _: usize = stdout.read_to_end(&mut output).await?;
        process.wait().await
    })
    .await;
    audio_probe_result(&result, &output)
}

/// Returns `Ok(())` only when ffprobe completed successfully and reported an audio stream.
///
/// # Errors
///
/// Returns an error when the probe timed out or its output could not be read, ffprobe exited
/// unsuccessfully, or the output names no audio stream.
fn audio_probe_result(
    result: &Result<IoResult<ExitStatus>, time::error::Elapsed>,
    output: &[u8],
) -> Result<(), String> {
    let Ok(Ok(status)) = result else {
        tracing::debug!("video audio probe failed");
        return Err("Не удалось проверить аудиодорожку видео".into());
    };
    if !status.success() {
        tracing::debug!("video audio probe failed");
        return Err("Не удалось проверить аудиодорожку видео".into());
    }
    check_audio_streams(output)
}

/// Rejects a video whose probed audio stream list is empty.
///
/// # Errors
///
/// Returns the user-facing error when ffprobe reports no audio stream.
fn check_audio_streams(output: &[u8]) -> Result<(), String> {
    let audio_streams = from_utf8(output)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok());
    tracing::debug!(
        audio_streams = u8::from(audio_streams.is_some()),
        "video audio probed"
    );
    if audio_streams.is_some() {
        Ok(())
    } else {
        tracing::warn!("video has no audio stream");
        Err("Видео без аудиодорожки не отправляется: в выбранном файле нет звука.".into())
    }
}

/// Rejects a video whose dimensions or pixel count exceed the configured limit.
///
/// # Errors
///
/// Returns an error when either side or the pixel count exceeds the limit.
pub(crate) fn check_video_dimensions((width, height): (u32, u32)) -> Result<(), String> {
    if width > config().media.max_video_dimension
        || height > config().media.max_video_dimension
        || width.saturating_mul(height) > config().media.max_video_pixels
    {
        return Err("Разрешение видео превышает допустимый предел".into());
    }
    Ok(())
}

/// Converts a video to an inline MP4 within the size limit.
///
/// # Errors
///
/// Returns an error when the dimensions are rejected, temp output cannot be created,
/// ffmpeg cannot run, the deadline expires, or the converted file is empty or too large.
pub(crate) async fn convert_video(
    path: &Path,
    dimensions: (u32, u32),
    max_bytes: u64,
    deadline: time::Instant,
) -> Result<tempfile::TempPath, String> {
    check_video_dimensions(dimensions)?;
    let started = time::Instant::now();
    tracing::info!(
        width = dimensions.0,
        height = dimensions.1,
        max_bytes,
        "video conversion started"
    );
    let parent = path
        .parent()
        .ok_or("Не удалось подготовить конвертацию")?
        .to_owned();
    let output = create_output(&parent).await?;
    let output_path: &Path = output.as_ref();
    let mut process = spawn_ffmpeg(path, output_path)?;
    let failure = wait_for_conversion(&mut process, output_path, max_bytes, deadline).await;
    if let Some(reason) = failure {
        abort_conversion(&mut process, output_path, reason).await;
        return Err(reason.to_owned());
    }
    let size = metadata(output_path)
        .await
        .map_err(|error| {
            internal_reason(
                error,
                "video size check failed",
                "Ошибка проверки размера видео",
            )
        })?
        .len();
    if size == 0 || size > max_bytes {
        return Err("Видео после конвертации пустое или превышает лимит размера".into());
    }
    tracing::info!(
        width = dimensions.0,
        height = dimensions.1,
        bytes = size,
        elapsed_ms = elapsed_ms(started),
        "video conversion finished"
    );
    Ok(output)
}

/// Creates the temporary MP4 file next to the source.
///
/// # Errors
///
/// Returns an error when the blocking task or temp-file creation fails.
async fn create_output(parent: &Path) -> Result<tempfile::TempPath, String> {
    let owned_parent = parent.to_owned();
    spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix("inline-")
            .suffix(".mp4")
            .tempfile_in(&owned_parent)
            .map(tempfile::NamedTempFile::into_temp_path)
    })
    .await
    .map_err(|error| {
        internal_reason(
            error,
            "conversion preparation failed",
            "Не удалось подготовить конвертацию",
        )
    })?
    .map_err(|error| {
        internal_reason(
            error,
            "conversion preparation failed",
            "Не удалось подготовить конвертацию",
        )
    })
}

/// Starts ffmpeg writing to `output_path`.
///
/// # Errors
///
/// Returns an error when ffmpeg cannot be spawned.
fn spawn_ffmpeg(path: &Path, output_path: &Path) -> Result<DownloadProcess, String> {
    let mut cmd = Command::new("ffmpeg");
    let _: &mut Command = cmd
        .arg("-nostdin").arg("-v").arg("error").arg("-y")
        .arg("-filter_threads").arg("2")
        .arg("-max_pixels").arg(config().media.max_video_pixels.to_string())
        .arg("-i").arg(path).arg("-map").arg("0:V:0").arg("-map").arg("0:a:0")
        .arg("-vf").arg("scale=w='min(1920,iw)':h='min(1920,ih)':force_original_aspect_ratio=decrease,pad=ceil(iw/2)*2:ceil(ih/2)*2")
        .arg("-c:v").arg("libx264").arg("-threads:v").arg("2")
        .arg("-pix_fmt").arg("yuv420p")
        .arg("-c:a").arg("aac").arg("-threads:a").arg("2")
        .arg("-movflags").arg("+faststart")
        .arg("-f").arg("mp4").arg(output_path)
        .stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().map_err(|error| {
        internal_reason(error, "ffmpeg spawn failed", "Не удалось запустить ffmpeg")
    })?;
    DownloadProcess::new(child).map_err(|error| {
        internal_reason(error, "ffmpeg spawn failed", "Не удалось запустить ffmpeg")
    })
}

/// Waits for ffmpeg, the deadline, or an oversized output.
#[expect(
    clippy::integer_division_remainder_used,
    reason = "tokio::select! expansion uses modulo on an internal counter"
)]
async fn wait_for_conversion(
    process: &mut DownloadProcess,
    output_path: &Path,
    max_bytes: u64,
    deadline: time::Instant,
) -> Option<&'static str> {
    let interval_start = time::Instant::now()
        .checked_add(Duration::from_millis(300))
        .unwrap_or_else(time::Instant::now);
    let mut interval = time::interval_at(interval_start, Duration::from_millis(300));
    loop {
        tokio::select! {
            result = process.wait() => {
                if result.is_ok_and(|status| status.success()) {
                    return None;
                }
                tracing::error!("ffmpeg conversion failed");
                return Some("Не удалось конвертировать видео");
            }
            () = time::sleep_until(deadline) => return Some("Превышено время конвертации видео"),
            _ = interval.tick() => {
                match metadata(output_path).await {
                    Ok(meta) if meta.len() > max_bytes => {
                        return Some("Видео после конвертации превышает лимит размера");
                    }
                    Ok(_) => {}
                    Err(_) => return Some("Ошибка проверки размера видео"),
                }
            }
        }
    }
}

/// Stops ffmpeg and removes the partial output.
async fn abort_conversion(process: &mut DownloadProcess, output_path: &Path, reason: &str) {
    tracing::error!(reason, "video conversion aborted");
    // ffmpeg still holds the output open, so it must be reaped before unlinking.
    process.stop();
    drop(process.wait().await);
    drop(remove_file(output_path).await);
}
