use core::sync::atomic::Ordering;

use crate::test_support::*;
use crate::*;

/// Checks exact format sizes and codec compatibility.
///
/// # Panics
///
/// Panics when a selection assertion fails.
#[test]
fn youtube_format_selection_uses_exact_combined_sizes_and_compatible_codecs() {
    let mut info = serde_json::json!({
        "live_status": "not_live", "duration": 130_u64, "formats": [
            {"format_id":"399","ext":"mp4","vcodec":"av01.0","acodec":"none","width":1920_u64,"height":1080_u64,"fps":30_u64,"filesize":15_787_421_u64},
            {"format_id":"251","ext":"webm","vcodec":"none","acodec":"opus","filesize":2_136_775_u64},
            {"format_id":"137","ext":"mp4","vcodec":"avc1.640028","acodec":"none","width":1920_u64,"height":1080_u64,"fps":30_u64,"filesize":48_819_050_u64},
            {"format_id":"136","ext":"mp4","vcodec":"avc1.4d401f","acodec":"none","width":1280_u64,"height":720_u64,"fps":30_u64,"filesize":26_711_969_u64},
            {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":128_u64,"filesize":2_108_456_u64}
        ]
    });
    assert_eq!(
        choose_youtube_mp4(&info, config().max_media_bytes()).as_deref(),
        Some("136+140")
    );
    assert_eq!(
        choose_youtube_mp4(&info, 52_000_000).as_deref(),
        Some("137+140")
    );
    assert_eq!(choose_youtube_mp4(&info, 28_820_425), None); // mux headroom, not just stream sum
    info["formats"][3]["filesize"] = Value::Null;
    assert_eq!(choose_youtube_mp4(&info, config().max_media_bytes()), None);
    info["formats"][3]["filesize"] = serde_json::json!(u64::MAX);
    info["formats"][2]["filesize"] = serde_json::json!(u64::MAX);
    assert_eq!(choose_youtube_mp4(&info, u64::MAX), None); // checked sum
    info["formats"][2]["filesize"] = serde_json::json!(48_819_050_u64);
    info["formats"][3]["format_id"] = serde_json::json!("136/b");
    assert_eq!(choose_youtube_mp4(&info, config().max_media_bytes()), None);
    info["formats"][3]["format_id"] = serde_json::json!("136");
    info["formats"][3]["filesize"] = serde_json::json!(26_711_969_u64);
    info["live_status"] = serde_json::json!("is_live");
    assert_eq!(choose_youtube_mp4(&info, config().max_media_bytes()), None);
    info["live_status"] = Value::Null;
    assert_eq!(choose_youtube_mp4(&info, config().max_media_bytes()), None);
    info["live_status"] = serde_json::json!("was_live");
    info["entries"] = serde_json::json!([]);
    assert_eq!(choose_youtube_mp4(&info, config().max_media_bytes()), None);
    drop(info.as_object_mut().unwrap().remove("entries"));
    info["formats"] = serde_json::json!([
        {"format_id":"18","ext":"mp4","vcodec":"avc1.42001E","acodec":"mp4a.40.2",
         "width":640_u64,"height":360_u64,"fps":30_u64,"filesize":1_000_000_u64}
    ]);
    assert_eq!(
        choose_youtube_mp4(&info, config().max_media_bytes()).as_deref(),
        Some("18")
    );
    info["formats"] = serde_json::json!([
        {"format_id":"135","ext":"mp4","vcodec":"avc1.4D401F","acodec":"none",
         "width":854_u64,"height":480_u64,"fps":30_u64,"filesize_approx":19_098_836_u64},
        {"format_id":"140-drc","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2",
         "abr":128_u64,"filesize_approx":12_402_534_u64},
        {"format_id":"140-0","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2",
         "abr":130_u64,"filesize":12_404_076_u64}
    ]);
    assert_eq!(
        choose_youtube_mp4(&info, config().max_media_bytes()).as_deref(),
        Some("135+140-0"),
        "suffixed YouTube audio track IDs and filesize_approx must be accepted"
    );
    info["formats"][0]["format_id"] = serde_json::json!("-135");
    assert_eq!(
        choose_youtube_mp4(&info, config().max_media_bytes()),
        None,
        "leading hyphen in format_id must be rejected"
    );
}

/// Checks the live and duration filters.
///
/// # Panics
///
/// Panics when a filter assertion fails.
#[test]
fn youtube_duration_filter_rejects_live_and_long_videos() {
    assert_eq!(youtube_duration_filter(), "!is_live & duration <= 1020");
    assert_eq!(duration_filter(None), "!is_live");
    assert_eq!(
        youtube_reject_reason(&serde_json::json!({"live_status":"is_live"})),
        Some("Video filtered")
    );
    assert_eq!(
        youtube_reject_reason(&serde_json::json!({"live_status":"not_live","duration":1021_u64})),
        Some("Video filtered")
    );
    assert_eq!(
        youtube_reject_reason(&serde_json::json!({"live_status":"not_live","duration":1020_u64})),
        None
    );
    assert_eq!(
        youtube_reject_reason(&serde_json::json!({"live_status":"not_live","duration":130_u64})),
        None
    );
    // `-1`/`0` drop the duration ceiling but never admit a live stream.
    assert_eq!(
        reject_reason(
            &serde_json::json!({"live_status":"not_live","duration":300_000_u64}),
            None
        ),
        None
    );
    assert_eq!(
        reject_reason(&serde_json::json!({"live_status":"is_live"}), None),
        Some("Video filtered")
    );
}

/// Checks which `YouTube` URLs qualify for a single-video probe.
///
/// # Panics
///
/// Panics when the URL classification assertion fails.
#[test]
fn youtube_probe_is_only_for_single_video_urls_without_playlist_query() {
    for url in [
        "https://youtu.be/abc",
        "https://youtube.com/watch?v=abc",
        "https://youtube.com/shorts/abc",
        "https://youtube.com/live/abc",
    ] {
        assert!(youtube_single_video(&allowed_url(url).unwrap()), "{url}");
    }
    for url in [
        "https://youtube.com/playlist?list=PL123",
        "https://youtu.be/abc?list=PL123",
        "https://youtube.com/watch?v=abc&list=PL123",
        "https://youtube.com/clip/abc",
        "https://instagram.com/p/abc",
    ] {
        assert!(!youtube_single_video(&allowed_url(url).unwrap()), "{url}");
    }
}

/// Checks that a compatible MP4 probe drives the download and send.
///
/// # Panics
///
/// Panics when a fixture step or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn youtube_compatible_mp4_probe_drives_download_and_video_delivery() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("mounted-cookies.txt");
    let original = b"# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1900000000\tfixture\tsynthetic\n";
    fs::write(&source, original).unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
case "$*" in
  *--dump-single-json*)
    printf '%s\n' "$@" > '{0}/probe-args'
    printf '%s\n' probe >> '{0}/probes'
    case "$*" in
      *filtered*) printf '%s\n' '{{"live_status":"is_live","duration":null,"formats":[]}}' ;;
      *unknown*) printf '%s\n' '{{"live_status":"not_live","duration":130,"formats":[]}}' ;;
      *failed*) exit 7 ;;
      *) printf '%s\n' '{{"live_status":"not_live","duration":130,"formats":[
        {{"format_id":"137","ext":"mp4","vcodec":"avc1.640028","acodec":"none","width":1920,"height":1080,"fps":30,"filesize":48819050}},
        {{"format_id":"136","ext":"mp4","vcodec":"avc1.4d401f","acodec":"none","width":1280,"height":720,"fps":30,"filesize":26711969}},
        {{"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","filesize":2108456}}]}}' ;;
    esac
    exit 0 ;;
esac
printf '%s\n' download >> '{0}/downloads'
printf '%s\n' "$@" > '{0}/download-args'
case "$*" in
  *filtered*) exit 0 ;;
esac
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
printf mp4 > "$dir/result.mp4"
printf '%s\n' "$dir/result.mp4" > "$manifest"
"#,
        root.path().display()
    );
    let mut cfg = fake_settings(root.path(), &script).await;
    cfg.cookies_file = Some(source.clone());
    cfg.max_media_bytes = config().max_media_bytes();
    let url = allowed_url("https://youtu.be/abc").unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let selected = download_videos(&url, &cfg, work.path(), Duration::from_secs(3))
        .await
        .unwrap();
    assert!(selected.process_ok);
    assert_eq!(selected.selection.files.len(), 1);
    assert_eq!(selected.selection.files[0].kind, MediaKind::Video);
    assert_eq!(
        fs::read_to_string(root.path().join("downloads"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let probe_args = fs::read_to_string(root.path().join("probe-args")).unwrap();
    assert!(probe_args.contains("--dump-single-json\n"));
    // A forced web_embedded client leaves Shorts with SABR-only formats.
    assert!(!probe_args.contains("player_client"));
    assert!(probe_args.contains("--cookies\n"));
    assert!(!probe_args.contains("-f\n"));
    let download_args = fs::read_to_string(root.path().join("download-args")).unwrap();
    assert!(download_args.contains("-f\n136+140\n--merge-output-format\nmp4\n"));
    assert!(!download_args.contains("player_client"));
    assert!(download_args.contains("--match-filter\n!is_live & duration <= 1020\n"));
    assert!(download_args.contains("--socket-timeout\n15\n--retries\n10\n"));
    let cookie_arg = |args: &str| {
        args.lines()
            .skip_while(|line| *line != "--cookies")
            .nth(1)
            .unwrap()
            .to_owned()
    };
    assert_ne!(cookie_arg(&probe_args), cookie_arg(&download_args));
    assert_ne!(
        cookie_arg(&download_args),
        source.to_string_lossy().as_ref()
    );
    let _: u64 = fs::copy(av_fixture(), &selected.selection.files[0].path).unwrap();
    let (bot, calls, server) = recording_bot(true, true).await;
    drop(
        send_media_to(
            DeliveryTarget {
                bot: &bot,
                chat_id: ChatId(1),
                thread_id: None,
                reply_to: None,
                allow_missing: false,
            },
            &selected.selection.files[0],
            "caption",
            cfg.max_media_bytes,
            time::Instant::now() + Duration::from_secs(3),
        )
        .await
        .unwrap(),
    );
    let locked_calls = calls.lock().await;
    assert_eq!(locked_calls.len(), 1);
    assert!(api_method_is(&locked_calls[0].0, "sendVideo"));
    drop(locked_calls);
    server.abort();
    assert_eq!(fs::read(&source).unwrap(), original);

    let fallback = tempfile::tempdir_in(root.path()).unwrap();
    drop(
        download_videos(
            &allowed_url("https://youtu.be/unknown").unwrap(),
            &cfg,
            fallback.path(),
            Duration::from_secs(3),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        fs::read_to_string(root.path().join("downloads"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let fallback_args = fs::read_to_string(root.path().join("download-args")).unwrap();
    assert!(
        fallback_args.contains("-f\nbv[vcodec^=avc1][ext=mp4]+ba[acodec^=mp4a][ext=m4a]/b[vcodec^=avc1][acodec^=mp4a][ext=mp4]/bv+ba/b[acodec!=none]/ba\n"),
        "{fallback_args}"
    );
    let metadata_error = tempfile::tempdir_in(root.path()).unwrap();
    let original_download = download_videos(
        &allowed_url("https://youtu.be/failed").unwrap(),
        &cfg,
        metadata_error.path(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(original_download.process_ok);
    let playlist = tempfile::tempdir_in(root.path()).unwrap();
    drop(
        download_videos(
            &allowed_url("https://youtube.com/playlist?list=PL123").unwrap(),
            &cfg,
            playlist.path(),
            Duration::from_secs(3),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        fs::read_to_string(root.path().join("probes"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

/// Checks that a failed selected format retries without losing progress.
///
/// # Panics
///
/// Panics when a fixture step or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn youtube_selected_format_failure_retries_once_without_losing_deadline_or_completed_media() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = failure_settings(root.path()).await;
    let missing = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(
        &allowed_url("https://youtu.be/missing").unwrap(),
        &cfg,
        missing.path(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(result.process_ok);
    assert_eq!(result.selection.files.len(), 1);
    assert_eq!(
        fs::read(&result.selection.files[0].path).unwrap(),
        b"default"
    );
    assert!(!missing.path().join("part.mp4.part").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("missing-attempts")).unwrap(),
        "yes\nno\n"
    );
    let _: u64 = fs::copy(av_fixture(), &result.selection.files[0].path).unwrap();
    let (bot, calls, server) = recording_bot(true, true).await;
    drop(
        send_media_to(
            DeliveryTarget {
                bot: &bot,
                chat_id: ChatId(1),
                thread_id: None,
                reply_to: None,
                allow_missing: false,
            },
            &result.selection.files[0],
            "caption",
            cfg.max_media_bytes,
            time::Instant::now() + Duration::from_secs(3),
        )
        .await
        .unwrap(),
    );
    let locked_calls = calls.lock().await;
    assert_eq!(locked_calls.len(), 1);
    assert!(api_method_is(&locked_calls[0].0, "sendVideo"));
    drop(locked_calls);
    server.abort();

    assert_retry_matrix(root.path(), &cfg).await;
    assert_auth_cookie_refresh(root.path(), &mut cfg).await;
}

/// Settings whose fake yt-dlp covers the retry cases.
///
/// # Panics
///
/// Panics when the temp path is not UTF-8.
#[cfg(unix)]
async fn failure_settings(root: &Path) -> Settings {
    let script = r#"#!/bin/sh
# CUSTOM_METADATA
case "$*" in
  *--dump-single-json*)
    printf '%s\n' probe >> 'ROOT_PATH/probes'
    case "$*" in
      *unselected*) printf '%s\n' '{"formats":[]}' ;;
      *) printf '%s\n' '{"live_status":"not_live","duration":20,"formats":[{"format_id":"18","ext":"mp4","vcodec":"avc1.42001e","acodec":"mp4a.40.2","width":640,"height":360,"filesize":20}]}' ;;
    esac
    exit 0 ;;
esac
ALL_ARGS="$*"
selected=no
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${1%/*} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
    -f) shift; if [ "$1" = 18 ]; then selected=yes; fi ;;
    --) shift; url=${1##*/}; break ;;
  esac
  shift
done
printf '%s\n' "$selected" >> "ROOT_PATH/$url-attempts"
if [ "$selected" = yes ]; then
  case "$url" in
    missing) printf part > "$dir/part.mp4.part"; : > "$manifest"; exit 9 ;;
    finished) printf done > "$dir/finished.mp4"; printf '%s\n' "$dir/finished.mp4" > "$manifest"; exit 9 ;;
    huge) printf '%0700001d' 0 > "$dir/huge.mp4.part"; exit 9 ;;
    slow) sleep 2; exit 9 ;;
    success) printf done > "$dir/finished.mp4"; printf '%s\n' "$dir/finished.mp4" > "$manifest"; exit 0 ;;
    authfallback) exit 9 ;;
  esac
fi
if [ "$url" = authfallback ]; then
  cookie=
  for arg in $ALL_ARGS; do
    if [ "$prev" = --cookies ]; then cookie=$arg; fi
    prev=$arg
  done
  case "$(cat "$cookie" 2>/dev/null)" in
    *fresh-synthetic-marker*)
      printf refreshed > "$dir/finished.mp4"
      printf '%s\n' "$dir/finished.mp4" > "$manifest"
      exit 0
      ;;
    *)
      printf '%s\n' 'ERROR: [youtube] authfallback: The provided YouTube cookies are no longer valid.' >&2
      exit 1
      ;;
  esac
fi
[ "$url" != unselected ] || exit 9
[ ! -e "$dir/part.mp4.part" ] || exit 8
[ ! -e "$manifest" ] || exit 8
printf default > "$dir/finished.mp4"
printf '%s\n' "$dir/finished.mp4" > "$manifest"
"#.replace("ROOT_PATH", root.to_str().unwrap());
    let mut cfg = fake_settings(root, &script).await;
    cfg.max_media_bytes = 70_000;
    cfg
}

/// Checks per-case retry outcomes and the unselected fallback.
///
/// # Panics
///
/// Panics when a fixture step or assertion fails.
#[cfg(unix)]
async fn assert_retry_matrix(root: &Path, cfg: &Settings) {
    for (name, timeout) in [
        ("success", Duration::from_secs(3)),
        ("finished", Duration::from_secs(3)),
        ("huge", Duration::from_secs(3)),
        ("slow", Duration::from_millis(300)),
    ] {
        let work = tempfile::tempdir_in(root).unwrap();
        let iteration_result = download_videos(
            &allowed_url(&format!("https://youtu.be/{name}")).unwrap(),
            cfg,
            work.path(),
            timeout,
        )
        .await
        .unwrap();
        assert_eq!(iteration_result.process_ok, name == "success", "{name}");
        assert_eq!(
            iteration_result.selection.files.len(),
            usize::from(name == "success" || name == "finished"),
            "{name}"
        );
        assert_eq!(
            fs::read_to_string(root.join(format!("{name}-attempts"))).unwrap(),
            "yes\n",
            "{name}"
        );
    }
    let work = tempfile::tempdir_in(root).unwrap();
    let unselected_result = download_videos(
        &allowed_url("https://youtu.be/unselected").unwrap(),
        cfg,
        work.path(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(!unselected_result.process_ok);
    assert!(unselected_result.selection.files.is_empty());
    assert_eq!(
        fs::read_to_string(root.join("unselected-attempts")).unwrap(),
        "no\n"
    );
}

/// Checks that an auth error triggers one cookie refresh.
///
/// # Panics
///
/// Panics when a fixture step or assertion fails.
#[cfg(unix)]
async fn assert_auth_cookie_refresh(root: &Path, cfg: &mut Settings) {
    let cookies = root.join("mounted-cookies.txt");
    fs::write(&cookies, cookie_refresh_jar(false)).unwrap();
    let (refresh_url, refresh_calls, _sources, refresh_server) =
        fake_cookie_service(cookies.clone(), 200).await;
    cfg.cookies_file = Some(cookies);
    cfg.cookie_refresh_url = Some(refresh_url);
    let auth_fb = tempfile::tempdir_in(root).unwrap();
    let refreshed = download_videos(
        &allowed_url("https://youtu.be/authfallback").unwrap(),
        cfg,
        auth_fb.path(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    refresh_server.abort();
    assert!(refreshed.process_ok);
    assert_eq!(refreshed.selection.files.len(), 1);
    assert_eq!(
        fs::read(&refreshed.selection.files[0].path).unwrap(),
        b"refreshed"
    );
    assert_eq!(
        refresh_calls.load(Ordering::SeqCst),
        1,
        "auth error on fallback must trigger a single cookie refresh"
    );
    assert_eq!(
        fs::read_to_string(root.join("authfallback-attempts")).unwrap(),
        "yes\nno\nno\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("probes"))
            .unwrap()
            .lines()
            .count(),
        7
    );
}
