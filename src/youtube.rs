use crate::*;

pub(crate) fn youtube_duration_filter() -> String {
    duration_filter(config().max_video_duration_secs())
}

/// `!is_live` always stays: a live/upcoming stream has no finite length to
/// download. The duration clause appears only while a limit is configured.
pub(crate) fn duration_filter(limit: Option<u64>) -> String {
    match limit {
        Some(seconds) => format!("!is_live & duration <= {seconds}"),
        None => "!is_live".to_owned(),
    }
}

pub(crate) fn youtube_reject_reason(info: &Value) -> Option<&'static str> {
    reject_reason(info, config().max_video_duration_secs())
}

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

pub(crate) fn youtube_format_id(format: &Value) -> Option<&str> {
    format
        .get("format_id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 16
                && id.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && id.bytes().last().is_some_and(|b| b.is_ascii_alphanumeric())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

// Format IDs are passed to yt-dlp's -f expression, never a shell. Still restrict
// them to safe YouTube IDs (e.g. `136`, `140-0`, `140-drc`) so metadata cannot inject format syntax.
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
    let known_size = |format: &Value| {
        format
            .get("filesize")
            .and_then(Value::as_u64)
            .or_else(|| format.get("filesize_approx").and_then(Value::as_u64))
            .filter(|size| *size > 0)
    };
    let fits = |video: u64, audio: u64| {
        video
            .checked_add(audio)
            .and_then(|total| total.checked_add(total / 100))
            .and_then(|total| total.checked_add(config().media.mp4_mux_headroom))
            .is_some_and(|total| total <= max_bytes)
    };
    type Choice = ((u64, f64, f64), usize, Option<usize>);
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
            if !fits(video_size, audio_size) {
                return;
            }
            let score = (pixels, fps, abr);
            if best.as_ref().is_none_or(|(old, _, _)| score > *old) {
                best = Some((score, video_index, audio_index));
            }
        };
        if video
            .get("acodec")
            .and_then(Value::as_str)
            .is_some_and(|codec| codec.starts_with("mp4a"))
        {
            consider(
                None,
                0,
                video.get("abr").and_then(Value::as_f64).unwrap_or(0.0_f64),
            );
        } else if video.get("acodec").and_then(Value::as_str) == Some("none") {
            for (audio_index, audio) in formats.iter().enumerate() {
                if audio.get("ext").and_then(Value::as_str) != Some("m4a")
                    || audio.get("vcodec").and_then(Value::as_str) != Some("none")
                    || !audio
                        .get("acodec")
                        .and_then(Value::as_str)
                        .is_some_and(|codec| codec.starts_with("mp4a"))
                    || audio.get("has_drm").and_then(Value::as_bool) == Some(true)
                {
                    continue;
                }
                if let (Some(_), Some(audio_size)) = (youtube_format_id(audio), known_size(audio)) {
                    consider(
                        Some(audio_index),
                        audio_size,
                        audio.get("abr").and_then(Value::as_f64).unwrap_or(0.0_f64),
                    );
                }
            }
        }
    }
    let (_, video_index, audio_index) = best?;
    let video = youtube_format_id(formats.get(video_index)?)?;
    Some(match audio_index {
        Some(index) => format!("{video}+{}", youtube_format_id(formats.get(index)?)?),
        None => video.to_owned(),
    })
}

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
    let mut cmd = Command::new(&cfg.ytdlp_bin);
    cmd.arg("--quiet")
        .arg("--no-warnings")
        .arg("--skip-download")
        .arg("--no-playlist")
        .arg("--dump-single-json")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some((_, path)) = &cookie {
        cmd.arg("--cookies").arg(path);
    }
    cmd.arg("--").arg(url.as_str());
    #[cfg(unix)]
    cmd.as_std_mut().process_group(0);
    let Ok(child) = cmd.spawn() else {
        tracing::warn!(host = url.host_str(), "youtube probe spawn failed");
        return Ok(None);
    };
    let Ok(mut process) = DownloadProcess::new(child) else {
        tracing::warn!(host = url.host_str(), "youtube probe process init failed");
        return Ok(None);
    };
    let Ok(mut stdout) = process.take_stdout(config().media.max_metadata_bytes + 1) else {
        tracing::error!(host = url.host_str(), "youtube probe stdout unavailable");
        return Ok(None);
    };
    let probe_deadline = deadline
        .min(time::Instant::now() + Duration::from_secs(config().media.youtube_probe_timeout_secs));
    let Some((bytes, status)) = time::timeout_at(probe_deadline, async {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await.ok()?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > config().media.max_metadata_bytes {
            return None;
        }
        Some((bytes, process.wait().await.ok()?))
    })
    .await
    .ok()
    .flatten() else {
        tracing::warn!(
            host = url.host_str(),
            "youtube probe timed out or returned nothing"
        );
        return Ok(None);
    };
    if !status.success() {
        tracing::warn!(
            host = url.host_str(),
            exit_code = status.code(),
            "youtube probe failed"
        );
        return Ok(None);
    }
    let Ok(info) = serde_json::from_slice::<Value>(&bytes) else {
        tracing::warn!(
            host = url.host_str(),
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
    let chosen = choose_youtube_mp4(&info, cfg.max_media_bytes);
    tracing::debug!(
        host = url.host_str(),
        format = chosen.as_deref(),
        "youtube format chosen"
    );
    Ok(chosen)
}
