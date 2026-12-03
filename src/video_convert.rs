use crate::*;
use core::str::from_utf8;
use std::io::Result as IoResult;
use std::process::ExitStatus;
use tokio::fs::{metadata, remove_file};
use tokio::task::spawn_blocking;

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
pub(crate) async fn video_dimensions(
    path: &Path,
    deadline: time::Instant,
    selector: &str,
) -> Result<Option<(u32, u32)>, String> {
    let mut cmd = Command::new("ffprobe");
    cmd.arg("-v")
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
    cmd.as_std_mut().process_group(0);
    let child = cmd
        .spawn()
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut process = DownloadProcess::new(child)
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut stdout = process
        .take_stdout(128)
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut output = Vec::new();
    let result = time::timeout_at(deadline, async {
        stdout.read_to_end(&mut output).await?;
        process.wait().await
    })
    .await;
    match result {
        Ok(Ok(status)) if status.success() => {
            if output.is_empty() {
                return Ok(None);
            }
            let text = from_utf8(&output)
                .map_err(|error| format!("Некорректные размеры видео: {error}"))?;
            let (width, height) = text
                .trim()
                .split_once(',')
                .ok_or("Некорректные размеры видео")?;
            let parsed_width = width
                .parse::<u32>()
                .map_err(|error| format!("Некорректные размеры видео: {error}"))?;
            let parsed_height = height
                .parse::<u32>()
                .map_err(|error| format!("Некорректные размеры видео: {error}"))?;
            if parsed_width == 0 || parsed_height == 0 {
                return Err("Некорректные размеры видео".into());
            }
            Ok(Some((parsed_width, parsed_height)))
        }
        _ => Err("Не удалось проверить видеопоток".into()),
    }
}

pub(crate) async fn require_video_audio(
    path: &Path,
    deadline: time::Instant,
) -> Result<(), String> {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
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
    cmd.as_std_mut().process_group(0);
    let child = cmd
        .spawn()
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut process = DownloadProcess::new(child)
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut stdout = process
        .take_stdout(128)
        .map_err(|error| format!("Не удалось запустить ffprobe: {error}"))?;
    let mut output = Vec::new();
    let result = time::timeout_at(deadline, async {
        stdout.read_to_end(&mut output).await?;
        process.wait().await
    })
    .await;
    match result {
        Ok(Ok(status)) if status.success() => {
            let audio_streams = from_utf8(&output)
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
        _ => {
            tracing::debug!("video audio probe failed");
            Err("Не удалось проверить аудиодорожку видео".into())
        }
    }
}

pub(crate) fn check_video_dimensions((width, height): (u32, u32)) -> Result<(), String> {
    if width > config().media.max_video_dimension
        || height > config().media.max_video_dimension
        || width.saturating_mul(height) > config().media.max_video_pixels
    {
        return Err("Разрешение видео превышает допустимый предел".into());
    }
    Ok(())
}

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
    let output = spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix("inline-")
            .suffix(".mp4")
            .tempfile_in(&parent)
            .map(|file| file.into_temp_path())
    })
    .await
    .map_err(|error| format!("Не удалось подготовить конвертацию: {error}"))?
    .map_err(|error| format!("Не удалось подготовить конвертацию: {error}"))?;
    let output_path: &Path = output.as_ref();
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-nostdin").arg("-v").arg("error").arg("-y")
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
    cmd.as_std_mut().process_group(0);
    let child = cmd
        .spawn()
        .map_err(|error| format!("Не удалось запустить ffmpeg: {error}"))?;
    let mut process = DownloadProcess::new(child)
        .map_err(|error| format!("Не удалось запустить ffmpeg: {error}"))?;
    let mut interval = time::interval_at(
        time::Instant::now() + Duration::from_millis(300),
        Duration::from_millis(300),
    );
    let failure = loop {
        tokio::select! {
            result = process.wait() => {
                if !result.is_ok_and(|status| status.success()) {
                    tracing::error!("ffmpeg conversion failed");
                    return Err("Не удалось конвертировать видео".into());
                }
                break None;
            }
            _ = time::sleep_until(deadline) => break Some("Превышено время конвертации видео"),
            _ = interval.tick() => {
                match metadata(&output).await {
                    Ok(meta) if meta.len() > max_bytes => {
                        break Some("Видео после конвертации превышает лимит размера");
                    }
                    Ok(_) => {}
                    Err(_) => break Some("Ошибка проверки размера видео"),
                }
            }
        }
    };
    if let Some(reason) = failure {
        tracing::error!(reason, "video conversion aborted");
        // ffmpeg still holds the output open, so it must be reaped before unlinking.
        process.stop();
        let _: IoResult<ExitStatus> = process.wait().await;
        let _: IoResult<()> = remove_file(output_path).await;
        return Err(reason.to_owned());
    }
    let size = metadata(&output)
        .await
        .map_err(|error| format!("Ошибка проверки размера видео: {error}"))?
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
