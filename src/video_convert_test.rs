use crate::feature_support::*;
use crate::test_support::*;
use crate::video_convert::check_video_dimensions;
use crate::*;
use std::process::Command;

/// Whether both ffmpeg and ffprobe are on `PATH`.
fn tools_available() -> bool {
    let present = |binary: &str| {
        Command::new(binary)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    };
    present("ffmpeg") && present("ffprobe")
}

/// Runs ffprobe on `path` with `args` and parses the JSON stdout.
///
/// # Panics
///
/// Panics when ffprobe fails to spawn, exits unsuccessfully or prints non-JSON.
fn ffprobe_json(path: &Path, args: &[&str]) -> Value {
    let output = Command::new("ffprobe")
        .args(args)
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Whether `streams` lists a 32x32 attached cover picture.
///
/// # Panics
///
/// Panics when the `streams` field is not an array.
fn has_attached_cover(streams: &Value) -> bool {
    streams["streams"].as_array().unwrap().iter().any(|stream| {
        stream["width"] == 32_u32
            && stream["height"] == 32_u32
            && stream["disposition"]["attached_pic"] == 1_u32
    })
}

/// Creates a one second `VPx`/`Opus` `WebM` with a 33x31 test pattern.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
fn write_webm_fixture(path: &Path) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=33x31:rate=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-t",
                "1",
                "-c:v",
                "libvpx",
                "-c:a",
                "libopus",
                "-y"
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Creates an Opus-only `WebM`.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
fn write_audio_fixture(path: &Path) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.2",
                "-c:a",
                "libopus",
                "-y"
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Creates an M4V with a motion stream, an attached cover and audio.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
fn write_mixed_fixture(path: &Path) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x48:rate=1",
                "-f",
                "lavfi",
                "-i",
                "color=red:size=32x32:rate=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-map",
                "0:v",
                "-map",
                "1:v",
                "-map",
                "2:a",
                "-t",
                "1",
                "-frames:v:0",
                "1",
                "-frames:v:1",
                "1",
                "-c:a",
                "aac",
                "-c:v:0",
                "mpeg4",
                "-c:v:1",
                "mjpeg",
                "-disposition:v:1",
                "attached_pic",
                "-f",
                "mp4",
                "-y"
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Creates an M4V with only audio and an attached cover.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
fn write_cover_fixture(path: &Path) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.2",
                "-f",
                "lavfi",
                "-i",
                "color=red:size=32x32:rate=1",
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-frames:v",
                "1",
                "-c:a",
                "aac",
                "-c:v",
                "mjpeg",
                "-disposition:v:0",
                "attached_pic",
                "-f",
                "mp4",
                "-y"
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Creates a 32x32 moving `WebM` for the album conversion case.
///
/// # Panics
///
/// Panics when ffmpeg is missing or fails to write the file.
fn write_moving_fixture(path: &Path) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=32x32:rate=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-t",
                "1",
                "-c:v",
                "libvpx",
                "-c:a",
                "libopus",
                "-y",
            ])
            .arg(path)
            .status()
            .expect("project ffmpeg fixture prerequisite")
            .success()
    );
}

/// Sends both documents and checks that only the video is converted inline.
///
/// # Panics
///
/// Panics when delivery fails or the recorded API calls do not match.
#[cfg(unix)]
async fn assert_webm_delivery(video: &Path, audio: &Path) {
    let (bot, records, server) = recording_bot(true, true).await;
    let caption = "video caption";
    let send_deadline = time::Instant::now()
        .checked_add(Duration::from_secs(20))
        .expect("twenty seconds must fit in the clock range");
    let target = DeliveryTarget {
        bot: &bot,
        chat_id: ChatId(1),
        thread_id: None,
        reply_to: None,
        allow_missing: false,
    };
    drop(
        send_media_to(
            target,
            &MediaFile {
                path: video.to_path_buf(),
                kind: MediaKind::Document,
            },
            caption,
            1_000_000,
            send_deadline,
        )
        .await
        .unwrap(),
    );
    drop(
        send_media_to(
            target,
            &MediaFile {
                path: audio.to_path_buf(),
                kind: MediaKind::Document,
            },
            caption,
            1_000_000,
            send_deadline,
        )
        .await
        .unwrap(),
    );
    let calls = records.lock().await;
    assert!(
        api_method_is(&calls[0].0, "sendVideo"),
        "WebM video must be inline"
    );
    assert!(
        calls[0].1.contains(".mp4"),
        "converted upload must have MP4 filename"
    );
    assert!(
        api_method_is(&calls[1].0, "sendDocument"),
        "audio-only WebM is not video"
    );
    drop(calls);
    server.abort();
}

/// Sends a motion video and a cover-only one, checking the cover is rejected.
///
/// # Panics
///
/// Panics when delivery or the recorded API calls do not match expectations.
#[cfg(unix)]
async fn assert_cover_delivery(mixed: &Path, cover_only: &Path, deadline: time::Instant) {
    let (bot, records, server) = recording_bot(true, true).await;
    let caption = "video caption";
    let target = DeliveryTarget {
        bot: &bot,
        chat_id: ChatId(1),
        thread_id: None,
        reply_to: None,
        allow_missing: false,
    };
    drop(
        send_media_to(
            target,
            &MediaFile {
                path: mixed.to_path_buf(),
                kind: MediaKind::Document,
            },
            caption,
            1_000_000,
            deadline,
        )
        .await
        .unwrap(),
    );
    assert!(
        send_media_to(
            target,
            &MediaFile {
                path: cover_only.to_path_buf(),
                kind: MediaKind::Document
            },
            caption,
            1_000_000,
            deadline
        )
        .await
        .is_err()
    );
    let calls = records.lock().await;
    assert_eq!(
        calls
            .iter()
            .filter(|(path, _)| api_method_is(path, "sendVideo"))
            .count(),
        1
    );
    assert!(
        !calls
            .iter()
            .any(|(path, _)| api_method_is(path, "sendDocument"))
    );
    drop(calls);
    server.abort();
}

/// Builds a fixture whose downloader produces one silent or corrupt video.
///
/// # Panics
///
/// Panics when the ffmpeg fixture or the script cannot be written.
async fn build_silent_case(extension: &str) -> FeatureFixture {
    let file_extension = if extension == "corrupt" {
        "mp4"
    } else {
        extension
    };
    let fixture = FeatureFixture::new(&[file_extension], "exit 0").await;
    let input = fixture.root.path().join(format!("silent.{file_extension}"));
    if extension == "corrupt" {
        fs::write(&input, b"not a media file").unwrap();
    } else {
        let codec = if extension == "webm" {
            "libvpx"
        } else {
            "libx264"
        };
        assert!(
            Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-i",])
                .arg(av_fixture())
                .args([
                    "-map",
                    "0:v:0",
                    "-an",
                    "-c:v",
                    codec,
                    "-threads:v",
                    "1",
                    "-y",
                ])
                .arg(&input)
                .status()
                .unwrap()
                .success()
        );
    }
    let create = if file_extension == "mp4" {
        format!("cp '{}' \"$dir/asset-01.mp4\"", av_fixture().display())
    } else {
        format!("printf '%s' 'asset-00' > \"$dir/asset-01.{file_extension}\"")
    };
    let script = feature_script(fixture.root.path(), &[file_extension], "exit 0").replace(
        &create,
        &format!(
            "cp '{}' \"$dir/asset-01.{file_extension}\"",
            input.display()
        ),
    );
    fs::write(&fixture.cfg.ytdlp_bin, script).unwrap();
    fixture
}

/// Checks that a real `WebM` converts while audio-only `WebM` stays a document.
///
/// # Panics
///
/// Panics when ffmpeg/ffprobe are missing or an assertion fails.
#[tokio::test]
async fn real_webm_video_converts_but_audio_only_stays_document() {
    if !tools_available() {
        return; // ffmpeg/ffprobe are optional for local Rust-only builds.
    }
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("sample.webm");
    write_webm_fixture(&video);
    let deadline = time::Instant::now() + Duration::from_secs(20);
    let dimensions = video_dimensions(&video, deadline, "V:0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dimensions, (33, 31));
    let mp4 = convert_video(&video, dimensions, 1_000_000, deadline)
        .await
        .unwrap();
    let mp4_path: &Path = mp4.as_ref();
    let streams = ffprobe_json(
        mp4_path,
        &[
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,pix_fmt,width,height",
            "-of",
            "json",
        ],
    );
    assert_eq!(streams["streams"][0]["codec_name"], "h264");
    assert_eq!(streams["streams"][0]["pix_fmt"], "yuv420p");
    assert_eq!(streams["streams"][0]["width"], 34_u32);
    assert_eq!(streams["streams"][0]["height"], 32_u32);
    assert!(video.exists());
    drop(mp4);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    let tiny = convert_video(
        &video,
        dimensions,
        1,
        time::Instant::now() + Duration::from_secs(20),
    )
    .await;
    assert!(tiny.err().is_some());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

    let audio = dir.path().join("audio.webm");
    write_audio_fixture(&audio);
    assert_eq!(media_kind(&audio), Some(MediaKind::Document));
    assert!(
        video_dimensions(&audio, time::Instant::now() + Duration::from_secs(5), "V:0")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(check_video_dimensions((1080, 1920)), Ok(()));
    assert!(check_video_dimensions((3841, 100)).is_err());
    assert!(check_video_dimensions((3840, 2161)).is_err());
    #[cfg(unix)]
    {
        assert_webm_delivery(&video, &audio).await;
    }
}

/// Checks that an attached cover is never treated as the motion stream.
///
/// # Panics
///
/// Panics when ffmpeg/ffprobe are missing or an assertion fails.
#[tokio::test]
async fn attached_cover_is_never_converted_as_motion_video() {
    if !tools_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mixed = dir.path().join("mixed.m4v");
    write_mixed_fixture(&mixed);
    let deadline = time::Instant::now() + Duration::from_secs(20);
    let streams = ffprobe_json(
        &mixed,
        &[
            "-v",
            "error",
            "-show_entries",
            "stream=width,height:stream_disposition=attached_pic",
            "-of",
            "json",
        ],
    );
    assert!(has_attached_cover(&streams));
    assert_eq!(
        video_dimensions(&mixed, deadline, "V:0").await.unwrap(),
        Some((64, 48))
    );
    let mp4 = convert_video(&mixed, (64, 48), 1_000_000, deadline)
        .await
        .unwrap();
    let mp4_path: &Path = mp4.as_ref();
    let converted_streams = ffprobe_json(
        mp4_path,
        &[
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "json",
        ],
    );
    assert_eq!(converted_streams["streams"][0]["width"], 64_u32);
    assert_eq!(converted_streams["streams"][0]["height"], 48_u32);

    let cover_only = dir.path().join("cover-only.m4v");
    write_cover_fixture(&cover_only);
    let cover_streams = ffprobe_json(
        &cover_only,
        &[
            "-v",
            "error",
            "-show_entries",
            "stream=width,height:stream_disposition=attached_pic",
            "-of",
            "json",
        ],
    );
    assert!(has_attached_cover(&cover_streams));
    assert_eq!(
        video_dimensions(&cover_only, deadline, "V:0")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        video_dimensions(&cover_only, deadline, "v:0")
            .await
            .unwrap(),
        Some((32, 32))
    );
    #[cfg(unix)]
    {
        assert_cover_delivery(&mixed, &cover_only, deadline).await;
    }
}

/// Silent or unreadable videos must never upload, cache or delete their source.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn features_silent_or_unreadable_video_never_uploads_caches_or_deletes_source() {
    for extension in ["mp4", "webm", "mkv", "mov", "avi", "m4v", "3gp", "corrupt"] {
        let fixture = build_silent_case(extension).await;
        Box::pin(fixture.send(1, 1, "Owner", LINK)).await;
        let requests = fixture.api.snapshot().await;
        assert!(
            !requests.iter().any(FeatureRequest::is_media),
            "{extension}: silent/corrupt video leaked"
        );
        feature_retained(&requests);
        drop(feature_reason(&requests, &["аудиодорожк"]));
        let cached: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_cache")
            .fetch_one(&fixture.cfg.database)
            .await
            .unwrap();
        assert_eq!(
            cached, 0,
            "{extension}: rejected video must not enter the file_id cache"
        );
    }
}

/// Converted video stays alive in the visual album and caches as video.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn features_converted_video_stays_alive_in_visual_album_and_caches_as_video() {
    let fixture = FeatureFixture::new(&["jpg", "webm", "png"], "exit 0").await;
    let input = fixture.root.path().join("moving.webm");
    write_moving_fixture(&input);
    let script = feature_script(fixture.root.path(), &["jpg", "webm", "png"], "exit 0").replace(
        "printf '%s' 'asset-01' > \"$dir/asset-02.webm\"",
        &format!("cp '{}' \"$dir/asset-02.webm\"", input.display()),
    );
    fs::write(&fixture.cfg.ytdlp_bin, script).unwrap();
    Box::pin(fixture.send(1, 1, "Original", LINK)).await;
    let requests = fixture.api.snapshot().await;
    let media: Vec<_> = requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(
        media.len(),
        1,
        "conversion must happen before visual compatibility grouping"
    );
    assert_eq!(media[0].method, "sendmediagroup");
    let items = media[0].media();
    assert_eq!(
        items
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["photo", "video", "photo"]
    );
    let video = media[0]
        .upload(&items[1])
        .expect("converted MP4 must remain readable during upload");
    assert!(
        video.windows(4).any(|bytes| bytes == b"ftyp"),
        "visual album must upload the converted MP4 container"
    );
    let delivered = fixture.root.path().join("delivered.mp4");
    fs::write(&delivered, video).unwrap();
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&delivered)
        .output()
        .unwrap();
    assert!(probe.status.success());
    assert_eq!(
        String::from_utf8(probe.stdout).unwrap().trim(),
        "aac",
        "actual uploaded conversion must retain the audio track"
    );
    assert_eq!(items[1]["supports_streaming"], true);
    assert_eq!(requests.last().unwrap().method, "deletemessage");
    feature_silent(&requests);
    let calls = fixture.calls();
    fixture.api.clear().await;
    Box::pin(fixture.send(1, 1, "Current", LINK)).await;
    assert_eq!(
        fixture.calls(),
        calls,
        "converted delivery should cache the actual video ID"
    );
    let cached_requests = fixture.api.snapshot().await;
    let cached_media: Vec<_> = cached_requests
        .iter()
        .filter(|request| request.is_media())
        .collect();
    assert_eq!(cached_media.len(), 1);
    assert_eq!(cached_media[0].method, "sendmediagroup");
    assert_eq!(cached_media[0].uploads, Vec::new());
    assert_eq!(cached_media[0].media()[1]["type"], "video");
    assert_eq!(
        cached_media[0].media()[1]["media"],
        "features-video-2",
        "conversion's original document classification must never corrupt the cached media kind"
    );
    feature_silent(&cached_requests);
}
