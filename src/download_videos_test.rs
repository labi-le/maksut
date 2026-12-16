use crate::retry::run_with_extension;
use crate::test_support::*;
use crate::*;
use core::sync::atomic::AtomicU64;

#[cfg(unix)]
/// # Panics
///
/// When the invocation is malformed or the user agent is wrong.
#[tokio::test]
async fn tiktok_requests_carry_firefox_user_agent_only_for_tiktok_hosts() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' download >> '{0}/calls'
printf '%s\n' "$@" > '{0}/args'
exit 1
"#,
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let tiktok = allowed_url("https://www.tiktok.com/@name/video/111").unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_with_timeout(&tiktok, &cfg, work.path(), Duration::from_secs(3))
        .await
        .unwrap();
    assert!(!result.process_ok);
    let args = fs::read_to_string(root.path().join("args")).unwrap();
    assert!(args.contains(&format!("--add-header\nUser-Agent: {TIKTOK_USER_AGENT}\n")));
    assert!(args.contains("-S\nvcodec:h264,res\n"));
    assert!(!args.lines().any(|arg| arg == "--cookies"));
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let youtube = allowed_url("https://youtu.be/abc").unwrap();
    let youtube_work = tempfile::tempdir_in(root.path()).unwrap();
    let youtube_result =
        download_with_timeout(&youtube, &cfg, youtube_work.path(), Duration::from_secs(3))
            .await
            .unwrap();
    assert!(!youtube_result.process_ok);
    let youtube_args = fs::read_to_string(root.path().join("args")).unwrap();
    assert!(
        !youtube_args
            .lines()
            .any(|arg| arg == "--add-header" || arg.starts_with("User-Agent:"))
    );
    assert!(!youtube_args.lines().any(|arg| arg == "-S"));
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[cfg(unix)]
/// # Panics
///
/// When the size-bounded retry is not attempted.
#[tokio::test]
async fn oversized_video_pair_retries_with_a_size_bounded_format() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
all="$*"
out=""
manifest=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; out=$1 ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
dir=${{out%/*}}
case "$all" in
  *"filesize<="*)
    printf '%s\n' bounded >> '{0}/calls'
    printf '%s\n' "$all" > '{0}/bounded-args'
    if [ -e "$dir/result.mp3" ] || [ -e "$dir/result.mp3.part" ]; then printf present > '{0}/bounded-saw-previous'; fi
    printf mp4 > "$dir/result.mp4"
    printf '%s\n' "$dir/result.mp4" > "$manifest"
    ;;
  *)
    printf '%s\n' first >> '{0}/calls'
    printf audio > "$dir/result.mp3"
    printf fragment > "$dir/result.mp3.part"
    ;;
esac
exit 0
"#,
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let url = allowed_url("https://www.tiktok.com/@name/video/111").unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(&url, &cfg, work.path(), Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(result.selection.files.len(), 1);
    assert_eq!(result.selection.files[0].kind, MediaKind::Video);
    let args = fs::read_to_string(root.path().join("bounded-args")).unwrap();
    assert!(
        args.contains(&format!("filesize<={}", cfg.max_media_bytes)),
        "{args}"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert!(
        !root.path().join("bounded-saw-previous").exists(),
        "the size fallback must start from an empty directory"
    );
}

#[cfg(unix)]
/// # Panics
///
/// When a probe-less link does not use the default chain.
#[tokio::test]
async fn a_link_without_a_probe_downloads_with_the_default_chain() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  printf '%s\n' "$arg" >> '{0}/args'
done
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
printf video > "$dir/link.mp4"
printf '%s\n' "$dir/link.mp4" > "$manifest"
"#,
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let url = allowed_url("https://www.instagram.com/p/example/").unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(&url, &cfg, work.path(), Duration::from_secs(3))
        .await
        .unwrap();
    assert!(result.process_ok);
    assert_eq!(result.selection.files.len(), 1);
    assert_eq!(result.selection.files[0].kind, MediaKind::Video);
    let args = fs::read_to_string(root.path().join("args")).unwrap();
    assert!(args.contains("-f\nbv+ba/b[acodec!=none]/ba\n"), "{args}");
    assert!(!args.contains("-f\n\n"), "{args}");
}

#[cfg(unix)]
/// # Panics
///
/// When an auth failure retries the selected format.
#[tokio::test]
async fn an_auth_failure_does_not_retry_the_selected_format() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("mounted-cookies.txt");
    fs::write(&source, cookie_refresh_jar(false)).unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf '%s\n' '{{"live_status":"not_live","duration":20,"formats":[{{"format_id":"18","ext":"mp4","vcodec":"avc1.42001e","acodec":"mp4a.40.2","width":640,"height":360,"filesize":20}}]}}'
    exit 0
  fi
done
printf 'attempt\n' >> '{0}/attempts'
printf '%s\n' 'ERROR: [youtube] abc: The provided YouTube cookies are no longer valid.' >&2
exit 1
"#,
        root.path().display()
    );
    let mut cfg = fake_settings(root.path(), &script).await;
    cfg.cookies_file = Some(source);
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(
        &allowed_url("https://youtu.be/abc").unwrap(),
        &cfg,
        work.path(),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(!result.process_ok);
    assert!(result.selection.files.is_empty());
    assert_eq!(
        result.diagnostic.map(|diagnostic| diagnostic.detail),
        Some("Cookies expired")
    );
    assert_eq!(
        fs::read_to_string(root.path().join("attempts")).unwrap(),
        "attempt\n",
        "an auth failure must reach the refresh branch instead of another attempt"
    );
}

#[cfg(target_os = "linux")]
/// # Panics
///
/// When the partial file is not resumed.
#[tokio::test]
async fn an_interrupted_selected_attempt_resumes_the_partial_file() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
count=$(cat '{0}/attempts' 2>/dev/null || printf 0)
count=$((count + 1))
printf '%s\n' "$count" > '{0}/attempts'
if [ "$count" = 1 ]; then
  printf fragment > "$dir/link.mp4.part"
  sleep 30 &
  printf '%s\n' "$!" > '{0}/descendant.pid'
  wait
  exit 1
fi
[ -e "$dir/link.mp4.part" ] || exit 7
printf video > "$dir/link.mp4"
printf '%s\n' "$dir/link.mp4" > "$manifest"
"#,
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let url = allowed_url("https://www.instagram.com/p/resume/").unwrap();
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let policy = RetryPolicy {
        attempts: 2,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        retry_statuses: Vec::new(),
        retry_transport: false,
        attempt_window_ms: Some(200),
    };
    let cfg_ref = &cfg;
    let url_ref = &url;
    let dir = work.path();
    let extension = AtomicU64::new(0);
    let result = run_with_extension(
        &policy,
        Category::AtLeastOnce,
        time::Instant::now() + Duration::from_secs(5),
        &extension,
        async move |ctx| {
            download_selected_attempt(ctx.deadline, url_ref, cfg_ref, dir, Some("18"), true).await
        },
    )
    .await
    .unwrap();
    assert!(result.process_ok);
    assert_eq!(result.selection.files.len(), 1);
    assert_eq!(result.selection.files[0].kind, MediaKind::Video);
    assert_eq!(fs::read(&result.selection.files[0].path).unwrap(), b"video");
    assert_eq!(
        fs::read_to_string(root.path().join("attempts")).unwrap(),
        "2\n",
        "the interrupted attempt must be replayed"
    );
    assert!(
        work.path().join("link.mp4.part").exists(),
        "the interrupted attempt must keep the partial file"
    );
    let pid: i32 = fs::read_to_string(root.path().join("descendant.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_descendant_stopped(pid).await;
}

/// # Panics
///
/// When the plan window caps more than the selected format.
#[test]
fn the_plan_window_only_caps_the_selected_format() {
    let plan = time::Instant::now() + Duration::from_secs(45);
    let overall = time::Instant::now() + Duration::from_secs(300);
    assert_eq!(attempt_deadline(true, plan, overall), plan);
    assert_eq!(attempt_deadline(false, plan, overall), overall);
}

/// # Panics
///
/// When resume is attempted without a transport retry in the plan.
#[test]
fn an_interrupted_attempt_resumes_only_when_the_plan_allows_transport_retry() {
    let interrupted = || DownloadResult {
        selection: Selection {
            files: Vec::new(),
            skipped: 0,
            size_skipped: 0,
            limit_skipped: 0,
        },
        description: None,
        file_descriptions: Vec::new(),
        process_ok: false,
        limited: false,
        twitter_photos_failed: false,
        diagnostic: Some(FailureDiagnostic::new("yt-dlp", "Timeout")),
        events: Vec::new(),
    };
    let failure = attempt_outcome(Ok((interrupted(), true)), true)
        .err()
        .expect("an interrupted attempt must request the resume");
    assert_eq!(failure.decision, RetryDecision::KeepState);
    let result = attempt_outcome(Ok((interrupted(), true)), false)
        .expect("a disabled resume must surface the failed result");
    assert!(!result.process_ok);
    assert!(result.selection.files.is_empty());
}

#[cfg(unix)]
/// # Panics
///
/// When a full disk still starts the fallback.
#[tokio::test]
async fn a_full_disk_stops_the_ladder_without_starting_the_fallback() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r"#!/bin/sh
printf '%s\n' call >> '{0}/calls'
sleep 5
",
        root.path().display()
    );
    let cfg = fake_settings(root.path(), &script).await;
    let work = tempfile::tempdir_in(root.path()).unwrap();
    fs::write(work.path().join("filler"), vec![0_u8; 10_000]).unwrap();
    let url = allowed_url("https://www.instagram.com/p/example/").unwrap();
    let result = download_videos(&url, &cfg, work.path(), Duration::from_secs(3))
        .await
        .unwrap();
    assert!(result.limited);
    assert!(result.selection.files.is_empty());
    assert_eq!(
        result.diagnostic.map(|diagnostic| diagnostic.detail),
        Some("Temporary storage limit")
    );
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        1,
        "a storage limit must not launch the size fallback"
    );
}

#[cfg(unix)]
/// # Panics
///
/// When a failed format does not fall back to the default chain.
#[tokio::test]
async fn a_failed_selected_format_falls_back_to_the_default_chain() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf '%s\n' '{{"live_status":"not_live","duration":20,"formats":[{{"format_id":"18","ext":"mp4","vcodec":"avc1.42001e","acodec":"mp4a.40.2","width":640,"height":360,"filesize":20}}]}}'
    exit 0
  fi
done
printf '%s\n' "$*" >> '{0}/attempts'
all="$*"
dir=
manifest=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
case "$all" in
  *"-f 18"*)
    printf junk > "$dir/first-junk"
    exit 1 ;;
  *)
    printf video > "$dir/fallback.mp4"
    printf '%s\n' "$dir/fallback.mp4" > "$manifest"
    printf '%s\t%s\t%s\n' "$dir/fallback.mp4" "" ""
    exit 0 ;;
esac
"#,
        root.path().display()
    );
    let mut cfg = fake_settings(root.path(), &script).await;
    cfg.max_media_bytes = 200_000;
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(
        &allowed_url("https://youtu.be/abc").unwrap(),
        &cfg,
        work.path(),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(result.process_ok);
    assert_eq!(result.selection.files.len(), 1);
    let attempts = fs::read_to_string(root.path().join("attempts")).unwrap();
    let lines: Vec<&str> = attempts.lines().collect();
    assert_eq!(lines.len(), 2, "{attempts}");
    assert!(lines[0].contains("-f 18"), "{attempts}");
    assert!(lines[1].contains("-f bv"), "{attempts}");
    assert!(!lines[1].contains("filesize<="), "{attempts}");
}

#[cfg(unix)]
/// # Panics
///
/// When a failed size-bounded fallback skips the default chain.
#[tokio::test]
async fn a_failed_size_bounded_fallback_still_tries_the_default_chain() {
    let root = tempfile::tempdir().unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
    printf '%s\n' '{{"live_status":"not_live","duration":20,"formats":[{{"format_id":"18","ext":"mp4","vcodec":"avc1.42001e","acodec":"mp4a.40.2","width":640,"height":360,"filesize":20}}]}}'
    exit 0
  fi
done
printf '%s\n' "$*" >> '{0}/attempts'
all="$*"
dir=
manifest=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) shift; dir=${{1%/*}} ;;
    --print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
case "$all" in
  *"-f 18"*)
    printf junk > "$dir/first-junk"
    exit 0 ;;
  *"filesize<="*)
    printf junk > "$dir/bounded-junk"
    exit 0 ;;
  *)
    printf video > "$dir/default.mp4"
    printf '%s\n' "$dir/default.mp4" > "$manifest"
    printf '%s\t%s\t%s\n' "$dir/default.mp4" "" ""
    exit 0 ;;
esac
"#,
        root.path().display()
    );
    let mut cfg = fake_settings(root.path(), &script).await;
    cfg.max_media_bytes = 200_000;
    let work = tempfile::tempdir_in(root.path()).unwrap();
    let result = download_videos(
        &allowed_url("https://youtu.be/abc").unwrap(),
        &cfg,
        work.path(),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(result.process_ok);
    assert_eq!(result.selection.files.len(), 1);
    let attempts = fs::read_to_string(root.path().join("attempts")).unwrap();
    let lines: Vec<&str> = attempts.lines().collect();
    assert_eq!(lines.len(), 3, "{attempts}");
    assert!(lines[0].contains("-f 18"), "{attempts}");
    assert!(lines[1].contains("filesize<="), "{attempts}");
    assert!(lines[2].contains("-f bv"), "{attempts}");
}
