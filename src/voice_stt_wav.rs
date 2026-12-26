use crate::*;
use std::io::Result as IoResult;
use std::process::Command as StdCommand;
use tokio::fs::{metadata, read, read_dir, write};
use tokio::task::spawn_blocking;

/// Sample rate and channel layout expected by the server `GigaAM` model.
const WAV_RATE_HZ: &str = "16000";
/// Bytes per second of 16 kHz mono signed 16-bit PCM WAV.
const WAV_PCM_BYTES_PER_SEC: u64 = 32_000;
/// Standard RIFF/WAVE header bytes in the converted file.
const WAV_HEADER_BYTES: u64 = 44;
/// Headroom kept below `voice.max_bytes` so one codec packet crossing the
/// segment boundary cannot push a converted WAV file over the upload cap.
const WAV_SEGMENT_MARGIN_BYTES: u64 = 4096;
/// Tolerance below the converted duration cap for packet rounding when
/// detecting output cut at the cap.
const WAV_LIMIT_TOLERANCE_BYTES: u64 = 1024;
/// Interval for checking converting WAV segments against the total conversion
/// cap.
const CONVERSION_SIZE_POLL: Duration = Duration::from_millis(300);

/// Estimated size of a 16 kHz mono signed 16-bit PCM WAV of `duration_secs`.
pub(crate) fn estimated_wav_bytes(duration_secs: u32) -> u64 {
    u64::from(duration_secs)
        .saturating_mul(WAV_PCM_BYTES_PER_SEC)
        .saturating_add(WAV_HEADER_BYTES)
}

/// Temporary directory holding converted WAV segments; dropping it removes
/// the files.
pub(crate) struct WavSegments {
    /// Temporary directory holding the segment files; dropped with the value.
    _dir: tempfile::TempDir,
    /// Ordered segment file paths inside `_dir`.
    paths: Vec<PathBuf>,
}

impl WavSegments {
    /// Ordered segment files inside the temporary directory.
    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
}

/// Converts audio bytes to 16 kHz mono signed 16-bit PCM WAV segments.
///
/// Each segment fits within `max_bytes`, and the total conversion is bounded by
/// `max_total_bytes`; output that reaches the duration cap is rejected instead
/// of returning a partial clip.
pub(crate) async fn convert_to_wav_segments(
    bytes: &[u8],
    format: &str,
    max_bytes: u64,
    max_total_bytes: u64,
) -> Option<WavSegments> {
    let segment_secs = wav_segment_secs(max_bytes)?;
    let duration_limit_secs = max_total_bytes
        .checked_div(WAV_PCM_BYTES_PER_SEC)?
        .saturating_sub(1);
    if duration_limit_secs == 0 {
        return None;
    }
    let (input_path, output_dir) = wav_temp_paths(format.to_owned()).await?;
    write(&input_path, bytes).await.ok()?;
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(config().voice.timeout_secs))
        .unwrap_or_else(time::Instant::now);
    let mut process = spawn_wav_ffmpeg(
        &input_path,
        output_dir.path(),
        segment_secs,
        duration_limit_secs,
    )?;
    if !wait_for_conversion(&mut process, output_dir.path(), max_total_bytes, deadline).await {
        process.stop();
        drop(process.wait().await);
        tracing::debug!(upload_format = format, "voice WAV conversion aborted");
        return None;
    }
    let paths = collect_wav_paths(output_dir.path(), max_bytes, duration_limit_secs).await?;
    Some(WavSegments {
        _dir: output_dir,
        paths,
    })
}

/// Seconds of 16 kHz mono PCM that fit one upload after its WAV header and the
/// boundary-packet safety margin.
fn wav_segment_secs(max_bytes: u64) -> Option<u64> {
    let payload = max_bytes
        .checked_sub(WAV_HEADER_BYTES)?
        .checked_sub(WAV_SEGMENT_MARGIN_BYTES)?;
    let secs = payload.checked_div(WAV_PCM_BYTES_PER_SEC)?;
    (secs > 0).then_some(secs)
}

/// Creates the input path and output directory for one conversion.
async fn wav_temp_paths(suffix: String) -> Option<(tempfile::TempPath, tempfile::TempDir)> {
    spawn_blocking(
        move || -> IoResult<(tempfile::TempPath, tempfile::TempDir)> {
            let input = tempfile::Builder::new()
                .prefix("voice-in-")
                .suffix(&suffix)
                .tempfile()?
                .into_temp_path();
            let output = tempfile::Builder::new().prefix("voice-out-").tempdir()?;
            Ok((input, output))
        },
    )
    .await
    .ok()?
    .ok()
}

/// Starts ffmpeg extracting the first audio stream into segment-sized 16 kHz
/// mono signed 16-bit PCM WAV files.
///
/// Output duration is limited to `duration_limit_secs`; output that reaches
/// the limit is rejected by [`collect_wav_paths`] rather than returned as a
/// partial clip.
fn spawn_wav_ffmpeg(
    input_path: &Path,
    output_dir: &Path,
    segment_secs: u64,
    duration_limit_secs: u64,
) -> Option<DownloadProcess> {
    let output_pattern = output_dir.join("segment-%06d.wav");
    let mut cmd = Command::new("ffmpeg");
    let _: &mut Command = cmd
        .arg("-nostdin")
        .arg("-v")
        .arg("error")
        .arg("-y")
        .arg("-threads")
        .arg("1")
        .arg("-i")
        .arg(input_path)
        .arg("-map")
        .arg("0:a:0")
        .arg("-vn")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg(WAV_RATE_HZ)
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg("-t")
        .arg(duration_limit_secs.to_string())
        .arg("-f")
        .arg("segment")
        .arg("-segment_time")
        .arg(segment_secs.to_string())
        .arg("-segment_format")
        .arg("wav")
        .arg("-reset_timestamps")
        .arg("1")
        .arg(&output_pattern)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    let child = cmd.spawn().ok()?;
    DownloadProcess::new(child).ok()
}

/// Lists finished WAV segments in order after confirming each is non-empty,
/// within the fragment cap, and the total did not reach the duration cap
/// (which means ffmpeg truncated an underreported clip).
async fn collect_wav_paths(
    dir: &Path,
    max_bytes: u64,
    duration_limit_secs: u64,
) -> Option<Vec<PathBuf>> {
    let mut entries = read_dir(dir).await.ok()?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.ok()? {
        paths.push(entry.path());
    }
    paths.sort();
    if paths.is_empty() {
        return None;
    }
    let limit_pcm_bytes = duration_limit_secs.saturating_mul(WAV_PCM_BYTES_PER_SEC);
    let mut total_pcm = 0_u64;
    for path in &paths {
        let meta = metadata(path).await.ok()?;
        if meta.len() == 0 || meta.len() > max_bytes {
            tracing::debug!(
                bytes = meta.len(),
                max_bytes,
                "voice WAV segment size rejected"
            );
            return None;
        }
        total_pcm = total_pcm.saturating_add(meta.len().saturating_sub(WAV_HEADER_BYTES));
    }
    if total_pcm.saturating_add(WAV_LIMIT_TOLERANCE_BYTES) >= limit_pcm_bytes {
        tracing::debug!(
            total_pcm,
            limit_pcm_bytes,
            duration_limit_secs,
            "voice WAV conversion reached duration limit"
        );
        return None;
    }
    Some(paths)
}

/// Reads one finished WAV segment after rechecking its bounds.
pub(crate) async fn read_wav_segment(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let meta = metadata(path).await.ok()?;
    if meta.len() == 0 || meta.len() > max_bytes {
        tracing::debug!(
            bytes = meta.len(),
            max_bytes,
            "voice WAV segment size rejected"
        );
        return None;
    }
    let segment = read(path).await.ok()?;
    (!segment.is_empty()).then_some(segment)
}

/// Total bytes of every file currently in `dir`.
async fn directory_bytes(dir: &Path) -> Option<u64> {
    let mut entries = read_dir(dir).await.ok()?;
    let mut total = 0_u64;
    while let Some(entry) = entries.next_entry().await.ok()? {
        let meta = entry.metadata().await.ok()?;
        total = total.saturating_add(meta.len());
    }
    Some(total)
}

/// Waits for ffmpeg while enforcing the deadline and total output size cap.
#[expect(
    clippy::integer_division_remainder_used,
    reason = "tokio::select! expansion uses modulo on an internal counter"
)]
async fn wait_for_conversion(
    process: &mut DownloadProcess,
    output_dir: &Path,
    max_total_bytes: u64,
    deadline: time::Instant,
) -> bool {
    let started = time::Instant::now();
    let first_tick = started.checked_add(CONVERSION_SIZE_POLL).unwrap_or(started);
    let mut interval = time::interval_at(first_tick, CONVERSION_SIZE_POLL);
    loop {
        tokio::select! {
            result = process.wait() => {
                return result.is_ok_and(|status| status.success())
                    && directory_bytes(output_dir)
                        .await
                        .is_some_and(|total| total <= max_total_bytes);
            }
            () = time::sleep_until(deadline) => {
                tracing::debug!("voice WAV conversion timed out");
                return false;
            }
            _ = interval.tick() => {
                if directory_bytes(output_dir)
                    .await
                    .is_some_and(|total| total > max_total_bytes)
                {
                    tracing::debug!(
                        max_total_bytes,
                        "voice WAV conversion exceeded convert cap"
                    );
                    return false;
                }
            }
        }
    }
}
