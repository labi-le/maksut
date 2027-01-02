use crate::*;
#[cfg(unix)]
use std::process::Command as StdCommand;
use tokio::io::Take;
use tokio::process::ChildStdout;

/// yt-dlp duration filter for the configured video length limit.
pub(crate) fn youtube_duration_filter() -> String {
    duration_filter(config().max_video_duration_secs())
}

/// `!is_live` always stays: a live/upcoming stream has no finite length to
/// download. The duration clause appears only while a limit is configured.
pub(crate) fn duration_filter(limit: Option<u64>) -> String {
    limit.map_or_else(
        || "!is_live".to_owned(),
        |seconds| format!("!is_live & duration <= {seconds}"),
    )
}

/// Rejection reason for metadata under the configured duration limit.
pub(crate) fn youtube_reject_reason(info: &Value) -> Option<&'static str> {
    reject_reason(info, config().max_video_duration_secs())
}

/// Rejection reason for live or over-long metadata.
pub(crate) fn reject_reason(info: &Value, duration_limit: Option<u64>) -> Option<&'static str> {
    let live_status = info.get("live_status").and_then(Value::as_str);
    if matches!(live_status, Some("is_live" | "is_upcoming" | "post_live"))
        || info.get("is_live").and_then(Value::as_bool) == Some(true)
    {
        return Some("Video filtered");
    }
    if duration_limit.is_some_and(|limit| {
        let limit_secs = Value::from(limit).as_f64().unwrap_or(f64::INFINITY);
        info.get("duration")
            .and_then(Value::as_f64)
            .is_some_and(|duration| duration.is_finite() && duration > limit_secs)
    }) {
        return Some("Video filtered");
    }
    None
}

/// True when the URL addresses one `YouTube` video rather than a playlist.
pub(crate) fn youtube_single_video(url: &Url) -> bool {
    if url.query_pairs().any(|(key, _)| key == "list") {
        return false;
    }
    match url.host_str() {
        Some("youtu.be") => true,
        Some("youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com") => {
            matches!(url.path(), "/watch")
                || ["/shorts/", "/live/", "/embed/"]
                    .iter()
                    .any(|prefix| url.path().starts_with(prefix))
        }
        _ => false,
    }
}

/// Returns the format id when it is a safe yt-dlp format expression token.
pub(crate) fn youtube_format_id(format: &Value) -> Option<&str> {
    format
        .get("format_id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 16
                && id.bytes().next().is_some_and(|byte| byte.is_ascii_digit())
                && id
                    .bytes()
                    .last()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// Best yt-dlp format choice, the video stream index, and the audio stream
/// index when audio is muxed separately.
type Choice = ((u64, f64, f64), usize, Option<usize>);

/// Declared or approximated byte size of a yt-dlp format, when positive.
fn known_size(format: &Value) -> Option<u64> {
    format
        .get("filesize")
        .and_then(Value::as_u64)
        .or_else(|| format.get("filesize_approx").and_then(Value::as_u64))
        .filter(|size| *size > 0)
}

/// True when a video stream plus optional audio stream fits `max_bytes` with
/// the muxing headroom.
fn mp4_fits(video: u64, audio: u64, max_bytes: u64) -> bool {
    let Some(total) = video.checked_add(audio) else {
        return false;
    };
    let Some(hundredth) = total.checked_div(100) else {
        return false;
    };
    let Some(total_with_audio) = total.checked_add(hundredth) else {
        return false;
    };
    let Some(total_with_headroom) = total_with_audio.checked_add(config().media.mp4_mux_headroom)
    else {
        return false;
    };
    total_with_headroom <= max_bytes
}

/// Best fitting `m4a` audio stream as `(format index, size, bitrate)`.
fn best_mp4a_audio(
    formats: &[Value],
    video_size: u64,
    max_bytes: u64,
) -> Option<(usize, u64, f64)> {
    let mut best: Option<(usize, u64, f64)> = None;
    for (index, audio) in formats.iter().enumerate() {
        if audio.get("ext").and_then(Value::as_str) != Some("m4a")
            || audio.get("vcodec").and_then(Value::as_str) != Some("none")
            || !audio
                .get("acodec")
                .and_then(Value::as_str)
                .is_some_and(|codec| codec.starts_with("mp4a"))
            || audio.get("has_drm").and_then(Value::as_bool) == Some(true)
            || youtube_format_id(audio).is_none()
        {
            continue;
        }
        let Some(audio_size) = known_size(audio) else {
            continue;
        };
        if !mp4_fits(video_size, audio_size, max_bytes) {
            continue;
        }
        let abr = audio.get("abr").and_then(Value::as_f64).unwrap_or(0.0_f64);
        if best.is_none_or(|(_, _, old_abr)| abr > old_abr) {
            best = Some((index, audio_size, abr));
        }
    }
    best
}

/// Format IDs are passed to yt-dlp's `-f` expression, never a shell, so only
/// safe `YouTube` IDs (e.g. `136`, `140-0`, `140-drc`) are accepted.
pub(crate) fn choose_youtube_mp4(info: &Value, max_bytes: u64) -> Option<String> {
    if info.get("entries").is_some()
        || info
            .get("_type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "video")
        || !matches!(
            info.get("live_status").and_then(Value::as_str),
            Some("not_live" | "was_live")
        )
        || info
            .get("duration")
            .and_then(Value::as_f64)
            .is_none_or(|duration| !duration.is_finite() || duration <= 0.0_f64)
    {
        return None;
    }
    let formats = info.get("formats")?.as_array()?;
    let mut best: Option<Choice> = None;
    for (video_index, video) in formats.iter().enumerate() {
        if video.get("ext").and_then(Value::as_str) != Some("mp4")
            || !video
                .get("vcodec")
                .and_then(Value::as_str)
                .is_some_and(|codec| codec.starts_with("avc1"))
            || video.get("has_drm").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let (Some(_), Some(video_size), Some(width), Some(height)) = (
            youtube_format_id(video),
            known_size(video),
            video.get("width").and_then(Value::as_u64),
            video.get("height").and_then(Value::as_u64),
        ) else {
            continue;
        };
        let Some(pixels) = width.checked_mul(height).filter(|pixels| *pixels > 0) else {
            continue;
        };
        let fps = video
            .get("fps")
            .and_then(Value::as_f64)
            .filter(|fps| fps.is_finite() && *fps > 0.0_f64)
            .unwrap_or(0.0_f64);
        let mut consider = |audio_index: Option<usize>, audio_size: u64, abr: f64| {
            if !mp4_fits(video_size, audio_size, max_bytes) {
                return;
            }
            let score = (pixels, fps, abr);
            if best.as_ref().is_none_or(|(old, _, _)| score > *old) {
                best = Some((score, video_index, audio_index));
            }
        };
        let acodec = video.get("acodec").and_then(Value::as_str);
        if acodec.is_some_and(|codec| codec.starts_with("mp4a")) {
            consider(
                None,
                0,
                video.get("abr").and_then(Value::as_f64).unwrap_or(0.0_f64),
            );
        }
        if acodec == Some("none")
            && let Some((audio_index, audio_size, abr)) =
                best_mp4a_audio(formats, video_size, max_bytes)
        {
            consider(Some(audio_index), audio_size, abr);
        }
    }
    let (_, video_index, audio_index) = best?;
    let video = youtube_format_id(formats.get(video_index)?)?;
    Some(match audio_index {
        Some(index) => format!("{video}+{}", youtube_format_id(formats.get(index)?)?),
        None => video.to_owned(),
    })
}

/// Probes yt-dlp metadata and picks the best mp4 format that fits the media
/// limit.
///
/// # Errors
///
/// Returns `"Video filtered"` when the probe reports a live or over-long video.
pub(crate) async fn probe_youtube_mp4(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
    deadline: time::Instant,
) -> Result<Option<String>, &'static str> {
    let Ok(cookie) = process_cookies_async(cfg.cookies_file.as_deref(), dir).await else {
        tracing::debug!(
            host = url.host_str(),
            "youtube probe skipped: cookies unavailable"
        );
        return Ok(None);
    };
    let mut cmd = probe_command(cfg, url, cookie.as_ref().map(|(_, path)| path.as_path()));
    let Some(bytes) = run_probe(&mut cmd, url, deadline).await else {
        return Ok(None);
    };
    classify_probe(url, &bytes, cfg.max_media_bytes)
}

/// Builds the yt-dlp command that dumps one video's metadata as JSON.
fn probe_command(cfg: &Settings, url: &Url, cookie_path: Option<&Path>) -> Command {
    let mut cmd = Command::new(&cfg.ytdlp_bin);
    let _: &mut Command = cmd
        .arg("--quiet")
        .arg("--no-warnings")
        .arg("--skip-download")
        .arg("--no-playlist")
        .arg("--dump-single-json")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = cookie_path {
        let _: &mut Command = cmd.arg("--cookies").arg(path);
    }
    let _: &mut Command = cmd.arg("--").arg(url.as_str());
    #[cfg(unix)]
    let _: &mut StdCommand = cmd.as_std_mut().process_group(0);
    cmd
}

/// Runs the probe process and returns its stdout, logging every failure.
async fn run_probe(cmd: &mut Command, url: &Url, deadline: time::Instant) -> Option<Vec<u8>> {
    let mut process = spawn_probe(cmd, url)?;
    let mut stdout = probe_stdout(&mut process, url)?;
    capture_probe(&mut process, &mut stdout, url, probe_deadline(deadline)).await
}

/// Spawns the probe process and wraps it for output capture.
fn spawn_probe(cmd: &mut Command, url: &Url) -> Option<DownloadProcess> {
    let Ok(child) = cmd.spawn() else {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            "youtube probe spawn failed"
        );
        return None;
    };
    let Ok(process) = DownloadProcess::new(child) else {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            "youtube probe process init failed"
        );
        return None;
    };
    Some(process)
}

/// Takes the probe's stdout, bounded by the metadata size cap.
fn probe_stdout(process: &mut DownloadProcess, url: &Url) -> Option<Take<ChildStdout>> {
    let Ok(stdout) = process.take_stdout(config().media.max_metadata_bytes.saturating_add(1))
    else {
        tracing::error!(
            host = url.host_str(),
            path = url.path(),
            "youtube probe stdout unavailable"
        );
        return None;
    };
    Some(stdout)
}

/// Caps the probe by the call deadline and the configured probe timeout.
fn probe_deadline(deadline: time::Instant) -> time::Instant {
    deadline.min(
        time::Instant::now()
            .checked_add(Duration::from_secs(
                config().media.youtube_probe_timeout_secs,
            ))
            .unwrap_or(deadline),
    )
}

/// Reads the probe's stdout to completion and checks the exit status.
async fn capture_probe(
    process: &mut DownloadProcess,
    stdout: &mut Take<ChildStdout>,
    url: &Url,
    probe_deadline: time::Instant,
) -> Option<Vec<u8>> {
    let timed = time::timeout_at(probe_deadline, async {
        let mut bytes = Vec::new();
        let _: usize = stdout.read_to_end(&mut bytes).await.ok()?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > config().media.max_metadata_bytes {
            return None;
        }
        Some((bytes, process.wait().await.ok()?))
    })
    .await;
    let Ok(Some((bytes, status))) = timed else {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            "youtube probe timed out or returned nothing"
        );
        return None;
    };
    if !status.success() {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            exit_code = status.code(),
            "youtube probe failed"
        );
        return None;
    }
    Some(bytes)
}

/// Parses probe JSON into the chosen format, logging rejected metadata.
///
/// # Errors
///
/// Returns `"Video filtered"` when the probe reports a live or over-long video.
fn classify_probe(url: &Url, bytes: &[u8], max_bytes: u64) -> Result<Option<String>, &'static str> {
    let Ok(info) = serde_json::from_slice::<Value>(bytes) else {
        tracing::warn!(
            host = url.host_str(),
            path = url.path(),
            bytes = bytes.len(),
            "youtube probe returned invalid JSON"
        );
        return Ok(None);
    };
    if youtube_reject_reason(&info).is_some() {
        return Err("Video filtered");
    }
    let candidates = info
        .get("formats")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    tracing::debug!(host = url.host_str(), candidates, "youtube formats parsed");
    let chosen = choose_youtube_mp4(&info, max_bytes);
    tracing::debug!(
        host = url.host_str(),
        format = chosen.as_deref(),
        "youtube format chosen"
    );
    Ok(chosen)
}
