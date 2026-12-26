use crate::scheduled_tasks::ScheduledTask;
use crate::*;
extern crate alloc;
use core::str::from_utf8;
use core::sync::atomic::{AtomicUsize, Ordering};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::collections::HashSet;
use std::process::Command;
use std::sync::LazyLock;
pub(crate) use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as TokioMutex;

/// Executes a claimed scheduled run while holding a scheduled concurrency slot.
///
/// # Panics
///
/// Panics when the scheduled slot semaphore is closed.
pub(crate) async fn execute_scheduled_run(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    run_id: i64,
    trigger: &'static str,
) {
    let slots = Arc::new(Semaphore::new(1));
    scheduled_exec::execute_run_with_permit(
        cfg,
        bot,
        task,
        run_id,
        trigger,
        slots.acquire_owned().await.unwrap(),
    )
    .await;
}

pub(crate) fn av_fixture() -> &'static Path {
    static FILE: LazyLock<tempfile::NamedTempFile> = LazyLock::new(|| {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=32x32:rate=5",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=0.2",
                    "-t",
                    "0.2",
                    "-c:v",
                    "libx264",
                    "-threads:v",
                    "1",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-f",
                    "mp4",
                    "-y",
                ])
                .arg(file.path())
                .status()
                .expect("ffmpeg fixture prerequisite")
                .success()
        );
        file
    });
    FILE.path()
}

/// Whether `ffmpeg` is on `PATH`.
pub(crate) fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Writes an Ogg/Opus file of `duration_secs` seconds like a Telegram voice note.
///
/// # Panics
///
/// Panics when ffmpeg cannot be spawned or fails to write the file.
pub(crate) fn write_ogg_opus_fixture(path: &Path, duration_secs: u32) {
    assert!(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:duration={duration_secs}"),
                "-c:a",
                "libopus",
                "-f",
                "ogg",
                "-y",
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

/// Builds settings whose external tools are fake scripts.
///
/// # Panics
///
/// Panics when the fake executable or the SQLite database cannot be created.
#[cfg(unix)]
pub(crate) async fn fake_settings(root: &Path, script: &str) -> Settings {
    use std::os::unix::fs::PermissionsExt as _;
    let fake = root.join("fake-dlp");
    let metadata = "for arg in \"$@\"; do\n  if [ \"$arg\" = --dump-single-json ]; then\n    printf '%s\\n' '{\"formats\":[{\"url\":\"https://example.org/video.mp4\"}]}'\n    exit 0\n  fi\ndone\n";
    let script_contents = if script.contains("CUSTOM_METADATA") {
        script.to_owned()
    } else {
        script.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{metadata}"), 1)
    };
    fs::write(&fake, script_contents).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let db = open_database(&format!("sqlite://{}", root.join("state.db").display()))
        .await
        .unwrap();
    Settings {
        owner_id: UserId(1),
        bot_username: "MyBot".into(),
        bot: None,
        database: db,
        download_dir: root.into(),
        ytdlp_bin: fake,
        python_bin: PathBuf::from("/nonexistent/python"),
        twitter_helper: root.join("twitter-helper"),
        cookies_file: None,
        cookie_refresh_url: None,
        chat: None,
        voice_base_url: Url::parse("http://127.0.0.1:9/").unwrap(),
        garage: None,
        router: Router::default(),
        chat_locks: Arc::new(TokioMutex::new(HashMap::new())),
        scheduled_in_flight: Arc::new(TokioMutex::new(HashSet::new())),
        scheduled_chat_locks: Arc::new(TokioMutex::new(HashMap::new())),
        self_improve_dir: root.join("self-improve"),
        sticker_replies: StickerReplies::for_tests(),
        sticker_catalog: Arc::new(RwLock::new(StickerCatalog::default())),
        max_media_bytes: 100,
        downloads: Arc::new(Semaphore::new(2)),
        user_rate_limits: Arc::new(RwLock::new(HashMap::new())),
    }
}

#[cfg(unix)]
pub(crate) fn cookie_refresh_jar(fresh: bool) -> &'static str {
    if fresh {
        "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t4102444800\tfixture\tfresh-synthetic-marker\n"
    } else {
        "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t4102444800\tfixture\tstale-synthetic-marker\n"
    }
}

/// Builds a cookie-refresh fixture with a mounted jar and fake downloader.
///
/// # Panics
///
/// Panics when the fixture files or the database cannot be created.
#[cfg(unix)]
pub(crate) async fn cookie_refresh_fixture(root: &Path, always_fail: bool) -> (Settings, PathBuf) {
    let source = root.join("mounted-cookies.txt");
    fs::write(&source, cookie_refresh_jar(false)).unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
printf '%s\n' '{{"formats":[]}}'
exit 0
  fi
done
cookie=
while [ "$#" -gt 0 ]; do
  case "$1" in
--cookies) shift; cookie=$1 ;;
--output) shift; dir=${{1%/*}} ;;
--print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
printf 'attempt\n' >> '{0}/attempts'
[ -f "$cookie" ] || exit 22
fresh=no
case "$(cat "$cookie")" in
  *fresh-synthetic-marker*) fresh=yes ;;
esac
if [ '{1}' = true ] || [ "$fresh" != yes ]; then
  printf '%s\n' 'ERROR: [youtube] abc: Sign in to confirm you’re not a bot. Use --cookies.' >&2
  if [ '{1}' = true ] && [ "$fresh" = yes ]; then exit 9; fi
  exit 1
fi
printf video > "$dir/finished.mp4"
printf '%s\n' "$dir/finished.mp4" > "$manifest"
"#,
        root.display(),
        always_fail
    );
    let mut cfg = fake_settings(root, &script).await;
    cfg.cookies_file = Some(source.clone());
    (cfg, source)
}

/// Builds a fixture where the refreshed jar yields a partial download.
///
/// # Panics
///
/// Panics when the fixture files or the database cannot be created.
#[cfg(unix)]
pub(crate) async fn cookie_refresh_partial_fixture(
    root: &Path,
    completed_video: bool,
) -> (Settings, PathBuf) {
    let source = root.join("mounted-cookies.txt");
    fs::write(&source, cookie_refresh_jar(false)).unwrap();
    let retry = if completed_video {
        "printf video > \"$dir/finished.mp4\"\nprintf '%s\\n' \"$dir/finished.mp4\" > \"$manifest\"\nprintf '%s\\n' 'ERROR: [youtube] abc: Sign in to confirm you’re not a bot. Use --cookies.' >&2"
    } else {
        "printf '%s\\n' 'ERROR: [youtube] HTTP Error 403' >&2"
    };
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
printf '%s\n' '{{"formats":[]}}'
exit 0
  fi
done
cookie=
while [ "$#" -gt 0 ]; do
  case "$1" in
--cookies) shift; cookie=$1 ;;
--output) shift; dir=${{1%/*}} ;;
--print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
printf 'attempt\n' >> '{}/attempts'
[ -f "$cookie" ] || exit 22
case "$(cat "$cookie")" in
  *fresh-synthetic-marker*) {retry} ;;
  *) printf '%s\n' 'ERROR: [youtube] abc: Sign in to confirm you’re not a bot. Use --cookies.' >&2; exit 1 ;;
esac
exit 9
"#,
        root.display()
    );
    let mut cfg = fake_settings(root, &script).await;
    cfg.cookies_file = Some(source.clone());
    (cfg, source)
}

/// Counts how many times the fake downloader was invoked.
///
/// # Panics
///
/// Panics when the attempts file is missing or unreadable.
#[cfg(unix)]
pub(crate) fn cookie_refresh_attempts(root: &Path) -> usize {
    fs::read_to_string(root.join("attempts"))
        .unwrap()
        .lines()
        .count()
}

/// Starts a fake cookie-refresh HTTP service and returns its call record.
///
/// # Panics
///
/// Panics when the listener cannot bind or a connection handler fails.
#[cfg(unix)]
pub(crate) async fn fake_cookie_service(
    source: PathBuf,
    status: u16,
) -> (
    Url,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let sources = Arc::new(Mutex::new(Vec::new()));
    let calls_task = Arc::clone(&calls);
    let sources_task = Arc::clone(&sources);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let connection_source = source.clone();
            let connection_calls = Arc::clone(&calls_task);
            let connection_sources = Arc::clone(&sources_task);
            drop(tokio::spawn(async move {
                let mut buffer = vec![0_u8; 8192];
                let size = stream.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..size]);
                if !request.starts_with("POST /refresh") {
                    return;
                }
                let _: usize = connection_calls.fetch_add(1, Ordering::SeqCst);
                if let Some((_, body)) = request.split_once("\r\n\r\n")
                    && let Ok(value) = serde_json::from_str::<Value>(body.trim())
                    && let Some(source_text) = value.get("source").and_then(Value::as_str)
                {
                    connection_sources
                        .lock()
                        .unwrap()
                        .push(source_text.to_owned());
                }
                if status == 200 {
                    let replacement = connection_source.with_extension("new");
                    fs::write(&replacement, cookie_refresh_jar(true)).unwrap();
                    fs::rename(&replacement, &connection_source).unwrap();
                }
                let body = if status == 200 {
                    r#"{"ok":true,"host":"pc","cookies":1}"#
                } else {
                    r#"{"ok":false}"#
                };
                let response = format!(
                    "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    if status == 200 {
                        "OK"
                    } else {
                        "Service Unavailable"
                    },
                    body.len(),
                );
                drop(stream.write_all(response.as_bytes()).await);
            }));
        }
    });
    (
        Url::parse(&format!("http://{address}")).unwrap(),
        calls,
        sources,
        task,
    )
}

/// Builds a fixture for the invalid-cookie warning regression.
///
/// # Panics
///
/// Panics when the fixture files or the database cannot be created.
#[cfg(unix)]
pub(crate) async fn cookie_warning_regression_fixture(
    root: &Path,
    invalid_cookie_warning: bool,
    succeeds_with_stale_jar: bool,
) -> (Settings, PathBuf) {
    let source = root.join("mounted-cookies.txt");
    fs::write(&source, cookie_refresh_jar(false)).unwrap();
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
printf '%s\n' '{{"formats":[]}}'
exit 0
  fi
done
cookie=
warnings_suppressed=no
while [ "$#" -gt 0 ]; do
  case "$1" in
--cookies) shift; cookie=$1 ;;
--no-warnings) warnings_suppressed=yes ;;
--output) shift; dir=${{1%/*}} ;;
--print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
printf 'attempt\n' >> '{0}/attempts'
[ -f "$cookie" ] || exit 22
fresh=no
case "$(cat "$cookie")" in
  *fresh-synthetic-marker*) fresh=yes ;;
esac
if [ "$fresh" = no ] && [ '{1}' = true ] && [ "$warnings_suppressed" = no ]; then
  printf '%s\n' 'WARNING: [youtube] The provided YouTube account cookies are no longer valid. They have likely been rotated in the browser as a security measure.' >&2
fi
if [ "$fresh" = no ] && [ '{2}' = false ]; then
  printf '%s\n' 'ERROR: unable to download video data: HTTP Error 403: Forbidden' >&2
  exit 1
fi
printf video > "$dir/finished.mp4"
printf '%s\n' "$dir/finished.mp4" > "$manifest"
"#,
        root.display(),
        invalid_cookie_warning,
        succeeds_with_stale_jar
    );
    let mut cfg = fake_settings(root, &script).await;
    cfg.cookies_file = Some(source.clone());
    (cfg, source)
}

/// Serves one scripted HTTP photo response.
///
/// # Panics
///
/// Panics when the listener cannot bind or the response cannot be written.
pub(crate) async fn mock_photo_response(
    status: &'static str,
    body: &'static [u8],
    with_length: bool,
    content_type: &'static str,
) -> reqwest::Response {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 1024];
        let _: usize = stream.read(&mut request).await.unwrap();
        let length = if with_length {
            format!("Content-Length: {}\r\n", body.len())
        } else {
            String::new()
        };
        let headers = format!(
            "HTTP/1.1 {status}\r\n{length}Content-Type: {content_type}\r\nLocation: http://127.0.0.1/private\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        drop(stream.write_all(body).await);
    }));
    reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .unwrap()
        .get(format!("http://{address}/photo.jpg"))
        .send()
        .await
        .unwrap()
}

#[cfg(unix)]
pub(crate) async fn recording_bot(
    video_ok: bool,
    delete_ok: bool,
) -> (Bot, Arc<TokioMutex<Vec<(String, String)>>>, JoinHandle<()>) {
    recording_bot_with_rich(video_ok, delete_ok, true).await
}

#[cfg(unix)]
/// Starts a fake Bot API server with toggleable rich and delete replies.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request is malformed.
pub(crate) async fn recording_bot_with_rich(
    video_ok: bool,
    delete_ok: bool,
    rich_ok: bool,
) -> (Bot, Arc<TokioMutex<Vec<(String, String)>>>, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(TokioMutex::new(Vec::new()));
    let records = Arc::clone(&requests);
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, body) = read_bot_api_request(&mut stream).await;
            let path = head
                .split_whitespace()
                .nth(1)
                .expect("Bot API request path")
                .to_owned();
            let body_text = String::from_utf8_lossy(&body).into_owned();
            let response = if (api_method_is(&path, "sendVideo") && !video_ok)
                || (api_method_is(&path, "deleteMessage") && !delete_ok)
                || (api_method_is(&path, "sendRichMessage") && !rich_ok)
            {
                r#"{"ok":false,"error_code":400,"description":"Bad Request: not enough rights"}"#
            } else if api_method_is(&path, "deleteMessage")
                || api_method_is(&path, "setMessageReaction")
            {
                r#"{"ok":true,"result":true}"#
            } else if api_method_is(&path, "getChatMember") {
                if serde_json::from_str::<Value>(&body_text)
                    .ok()
                    .and_then(|request| request["user_id"].as_u64())
                    == Some(2)
                {
                    r#"{"ok":true,"result":{"status":"administrator","user":{"id":2,"is_bot":false,"first_name":"Admin"},"can_be_edited":false,"is_anonymous":false,"can_manage_chat":true,"can_delete_messages":true,"can_manage_video_chats":false,"can_restrict_members":false,"can_promote_members":false,"can_change_info":false,"can_invite_users":false}}"#
                } else {
                    r#"{"ok":true,"result":{"status":"member","user":{"id":3,"is_bot":false,"first_name":"Member"}}}"#
                }
            } else {
                r#"{"ok":true,"result":{"message_id":99,"date":1700000000,"chat":{"id":1,"type":"private"}}}"#
            };
            records.lock().await.push((path.clone(), body_text));
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (
        Bot::new("123:dummy").set_api_url(Url::parse(&format!("http://{address}/")).unwrap()),
        requests,
        server,
    )
}

const FIXTURE_REQUEST_LIMIT: usize = 8 * 1024 * 1024;

/// Teloxide streams multipart uploads chunked, so every Bot API fixture decodes the
/// head and body through this one bounded parser.
///
/// # Panics
///
/// Panics when the stream errors or the request framing is malformed.
pub(crate) async fn read_bot_api_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut bytes = Vec::new();
    let header_end = loop {
        if let Some(end) = test_find(&bytes, b"\r\n\r\n") {
            break end.saturating_add(4);
        }
        read_fixture_bytes(stream, &mut bytes, "Bot API request").await;
    };
    let head = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    let chunked = header("transfer-encoding")
        .is_some_and(|encoding| encoding.eq_ignore_ascii_case("chunked"));
    let body = if chunked {
        read_chunked_body(stream, &mut bytes, header_end).await
    } else {
        let length = header("content-length").map_or(0, |length| {
            length
                .parse::<usize>()
                .expect("numeric Bot API body length")
        });
        assert!(length <= FIXTURE_REQUEST_LIMIT, "bounded Bot API body");
        while bytes.len() < header_end.saturating_add(length) {
            read_fixture_bytes(stream, &mut bytes, "Bot API body").await;
        }
        bytes[header_end..header_end.saturating_add(length)].to_vec()
    };
    (head, body)
}

/// Reads more bytes into the buffer, failing on a short or oversized request.
///
/// # Panics
///
/// Panics when the stream errors, closes early, or exceeds the fixture limit.
async fn read_fixture_bytes(stream: &mut TcpStream, bytes: &mut Vec<u8>, stage: &str) {
    let mut chunk = [0_u8; 4096];
    let count = stream.read(&mut chunk).await.unwrap();
    assert_ne!(count, 0, "incomplete {stage}");
    bytes.extend_from_slice(&chunk[..count]);
    assert!(
        bytes.len() <= FIXTURE_REQUEST_LIMIT,
        "fixture request exceeded bounded body size"
    );
}

/// Decodes a chunked request body after the given cursor.
///
/// # Panics
///
/// Panics when the stream errors or the chunk framing is malformed.
async fn read_chunked_body(
    stream: &mut TcpStream,
    bytes: &mut Vec<u8>,
    mut cursor: usize,
) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let line_end = loop {
            if let Some(end) = test_find(&bytes[cursor..], b"\r\n") {
                break cursor.saturating_add(end);
            }
            read_fixture_bytes(stream, bytes, "HTTP chunk header").await;
        };
        let size = from_utf8(&bytes[cursor..line_end])
            .expect("ASCII HTTP chunk size")
            .split(';')
            .next()
            .expect("HTTP chunk size")
            .trim();
        let chunk_size = usize::from_str_radix(size, 16).expect("hexadecimal HTTP chunk size");
        assert!(
            chunk_size <= FIXTURE_REQUEST_LIMIT,
            "bounded HTTP chunk size"
        );
        cursor = line_end.saturating_add(2);
        if chunk_size == 0 {
            // Trailers, not a raw-body terminator, follow the last chunk.
            loop {
                let end = loop {
                    if let Some(end) = test_find(&bytes[cursor..], b"\r\n") {
                        break cursor.saturating_add(end);
                    }
                    read_fixture_bytes(stream, bytes, "HTTP chunk trailer").await;
                };
                if end == cursor {
                    return body;
                }
                cursor = end.saturating_add(2);
            }
        }
        let chunk_end = cursor.saturating_add(chunk_size);
        while bytes.len() < chunk_end.saturating_add(2) {
            read_fixture_bytes(stream, bytes, "HTTP chunk payload").await;
        }
        body.extend_from_slice(&bytes[cursor..chunk_end]);
        assert_eq!(&bytes[chunk_end..chunk_end.saturating_add(2)], b"\r\n");
        cursor = chunk_end.saturating_add(2);
    }
}

#[cfg(unix)]
pub(crate) fn api_method_is(path: &str, method: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(method))
}

/// Waits until the descendant pid is gone or a zombie, then panics otherwise.
///
/// # Panics
///
/// Panics when the process is still running after one second.
#[cfg(target_os = "linux")]
pub(crate) async fn assert_descendant_stopped(pid: i32) {
    // A reparented child can briefly remain as a zombie awaiting init; allow signal delivery.
    for _ in 0_usize..100_usize {
        let state = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        if state.is_empty() || state.split_whitespace().nth(2) == Some("Z") {
            return;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    panic!("descendant {pid} still running");
}

/// Inputs for one metadata-caption delivery fixture.
#[cfg(unix)]
pub(crate) struct CaptionDelivery<'src> {
    pub metadata: Value,
    pub downloaded: (Option<&'src str>, Option<&'src str>),
    pub message_text: Option<&'src str>,
    pub sender: Value,
    pub video_ok: bool,
}

/// Runs one metadata-caption delivery fixture and returns its Bot API calls.
///
/// # Panics
///
/// Panics when fixture setup fails or the delivery exceeds its deadline.
#[cfg(unix)]
pub(crate) async fn metadata_caption_recorded_delivery(
    root: &Path,
    url: &str,
    delivery: CaptionDelivery<'_>,
) -> (Vec<(String, String)>, usize) {
    let CaptionDelivery {
        metadata,
        downloaded: (downloaded_title, downloaded_description),
        message_text,
        sender,
        video_ok,
    } = delivery;
    let script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
printf 'probe\n' >> '{}/probes'
printf '%s\n' '{metadata}'
exit 0
  fi
done
while [ "$#" -gt 0 ]; do
  case "$1" in
--output) shift; dir=${{1%/*}} ;;
--print-to-file) shift; shift; manifest=$1 ;;
  esac
  shift
done
cp '{}' "$dir/finished.mp4"
printf '%s\n' "$dir/finished.mp4" > "$manifest"
printf '"%s"\t%s\t%s\n' "$dir/finished.mp4" '{}' '{}'
"#,
        root.display(),
        av_fixture().display(),
        serde_json::to_string(downloaded_title.unwrap_or("")).unwrap(),
        serde_json::to_string(&downloaded_description).unwrap()
    );
    let mut settings = fake_settings(root, &script).await;
    settings.max_media_bytes = 1_000_000;
    let (bot, records, server) = recording_bot(video_ok, true).await;
    let message = serde_json::from_value::<Message>(serde_json::json!({
        "message_id": 73_i64, "date": 1_700_000_000_i64,
        "chat": {"id": 1_i64, "type": "private"},
        "from": sender, "text": message_text.unwrap_or(url)
    }))
    .unwrap();
    Box::pin(time::timeout(
        Duration::from_secs(10),
        handle_message(bot, message, Arc::new(settings)),
    ))
    .await
    .expect("metadata caption delivery stalled")
    .unwrap();
    let captured = records.lock().await.clone();
    server.abort();
    let probes = fs::read_to_string(root.join("probes"))
        .unwrap_or_default()
        .lines()
        .count();
    (captured, probes)
}

/// Extracts the multipart caption from a Bot API upload body.
///
/// # Panics
///
/// Panics when the caption field is absent.
#[cfg(unix)]
pub(crate) fn metadata_caption_from_upload(body: &str) -> &str {
    body.split("name=\"caption\"")
        .nth(1)
        .expect("multipart caption field")
        .split_once("\r\n\r\n")
        .expect("multipart caption value")
        .1
        .split("\r\n")
        .next()
        .expect("caption text")
}

/// Extracts the caption from the recorded `sendVideo` upload.
///
/// # Panics
///
/// Panics when no `sendVideo` request was recorded.
#[cfg(unix)]
pub(crate) fn metadata_caption_from_video(calls: &[(String, String)]) -> &str {
    let body = &calls
        .iter()
        .find(|(path, _)| api_method_is(path, "sendVideo"))
        .expect("expected a video upload")
        .1;
    metadata_caption_from_upload(body)
}

pub(crate) fn test_find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A valid 1×1 PNG: image tests can feed real bytes to ffmpeg without a large
/// fixture.
pub(crate) const ONE_PIXEL_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, b'I', b'D', b'A', b'T', 0x78, 0xDA, 0x63, 0xFC, 0xCF, 0xC0, 0x50,
    0x0F, 0x00, 0x04, 0x85, 0x01, 0x80, 0x84, 0xA9, 0x8C, 0x21, 0x00, 0x00, 0x00, 0x00, b'I', b'E',
    b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
];

pub(crate) struct MockServer {
    pub url: Url,
    pub requests: Arc<Mutex<Vec<String>>>,
    pub task: JoinHandle<()>,
}

/// Minimal OpenAI-compatible endpoint: one queued response per request.
pub(crate) async fn mock_server(responses: Vec<String>) -> MockServer {
    let statuses = responses.into_iter().map(|body| (200, body)).collect();
    mock_server_with_statuses(statuses).await
}

/// Same endpoint with explicit status codes, for retry paths.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
pub(crate) async fn mock_server_with_statuses(responses: Vec<(u16, String)>) -> MockServer {
    let parts = responses
        .into_iter()
        .map(|(status, body)| (status, Vec::new(), body.into_bytes()))
        .collect();
    mock_server_with_headers(parts).await
}

/// Same endpoint returning raw object bytes, for fake S3 `GET` responses.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
pub(crate) async fn mock_byte_server(bodies: Vec<Vec<u8>>) -> MockServer {
    let parts = bodies
        .into_iter()
        .map(|body| (200, Vec::new(), body))
        .collect();
    mock_server_with_headers(parts).await
}

/// One canned mock response: status, extra headers, body.
type MockResponse = (u16, Vec<(&'static str, &'static str)>, Vec<u8>);

/// One timed mock response: delay before replying, status, headers, body.
type TimedMockResponse = (Duration, u16, Vec<(&'static str, &'static str)>, Vec<u8>);

/// Same endpoint with explicit status codes and response headers.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
pub(crate) async fn mock_server_with_headers(responses: Vec<MockResponse>) -> MockServer {
    let parts = responses
        .into_iter()
        .map(|(status, headers, body)| (Duration::ZERO, status, headers, body))
        .collect();
    mock_server_inner(parts).await
}

/// Same endpoint that waits `delay` before each queued response, so a test can
/// cross the progress throttle between real tool stages.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
pub(crate) async fn timed_mock_server(responses: Vec<(Duration, String)>) -> MockServer {
    let parts = responses
        .into_iter()
        .map(|(delay, body)| (delay, 200, Vec::new(), body.into_bytes()))
        .collect();
    mock_server_inner(parts).await
}

/// Shared HTTP mock server loop.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
async fn mock_server_inner(responses: Vec<TimedMockResponse>) -> MockServer {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let queue = Arc::new(Mutex::new(responses));
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let connection_captured = Arc::clone(&captured);
            let connection_queue = Arc::clone(&queue);
            drop(tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(head_end) = test_find(&buffer, b"\r\n\r\n") {
                        let head =
                            String::from_utf8_lossy(&buffer[..head_end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buffer.len() >= head_end.saturating_add(4).saturating_add(length) {
                            break;
                        }
                    }
                }
                connection_captured
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buffer).into_owned());
                let queued = {
                    let mut pending = connection_queue.lock().unwrap();
                    if pending.is_empty() {
                        None
                    } else {
                        Some(pending.remove(0))
                    }
                };
                let (delay, status, headers, body) = queued.unwrap_or_else(|| {
                    (
                        Duration::ZERO,
                        200,
                        Vec::new(),
                        br#"{"choices":[{"message":{"role":"assistant","content":""}}]}"#.to_vec(),
                    )
                });
                if !delay.is_zero() {
                    time::sleep(delay).await;
                }
                let mut response = format!(
                    "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
                    body.len(),
                );
                for (name, value) in &headers {
                    response.push_str(name);
                    response.push_str(": ");
                    response.push_str(value);
                    response.push_str("\r\n");
                }
                response.push_str("Connection: close\r\n\r\n");
                drop(stream.write_all(response.as_bytes()).await);
                drop(stream.write_all(&body).await);
            }));
        }
    });
    MockServer {
        url: Url::parse(&format!("http://{address}/")).unwrap(),
        requests,
        task,
    }
}

/// Chat config that never reaches the network, for tests that only exercise
/// SQLite-side storage.
///
/// # Panics
///
/// Panics when the loopback URL cannot be parsed.
pub(crate) fn offline_chat() -> ChatConfig {
    let url = Url::parse("http://127.0.0.1:9/").unwrap();
    ChatConfig::new(
        url.clone(),
        "key".into(),
        "test".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    )
}

pub(crate) fn body_of(request: &str) -> Value {
    let (_, body) = request.split_once("\r\n\r\n").unwrap_or(("", ""));
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Downloads through the configured policy and returns the failure reason.
///
/// # Errors
///
/// Returns the download failure reason when the fetch or conversion fails.
pub(crate) async fn download(
    url: &Url,
    cfg: &Settings,
    dir: &Path,
) -> Result<DownloadResult, String> {
    download_with_timeout(
        url,
        cfg,
        dir,
        Duration::from_secs(config().media.download_timeout_secs),
    )
    .await
    .map_err(|failure| failure.reason)
}

impl StickerReplies {
    pub(crate) fn for_tests() -> Self {
        Self(
            RULES
                .iter()
                .map(|rule| {
                    (
                        rule.unique_id,
                        FileId(format!("sticker-{}", rule.unique_id)),
                    )
                })
                .collect(),
        )
    }
}

impl StickerCatalog {
    pub(crate) fn for_tests(entries: &[(&str, &str, &str, &str, &str)]) -> Self {
        Self {
            entries: entries
                .iter()
                .enumerate()
                .map(
                    |(offset, (file_id, set_name, set_title, emoji, description))| StickerEntry {
                        file_id: FileId((*file_id).to_owned()),
                        set_name: (*set_name).to_owned(),
                        set_title: (*set_title).to_owned(),
                        emoji: (*emoji).to_owned(),
                        index: u32::try_from(offset.saturating_add(1)).unwrap_or(u32::MAX),
                        description: (*description).to_owned(),
                    },
                )
                .collect(),
            sets: 1,
        }
    }
}

impl ToolRegistry {
    /// Test-only injection: replaces a same-name spec in place, appends a new one.
    pub(crate) fn with(mut self, spec: ToolSpec) -> Self {
        match self
            .specs
            .iter()
            .position(|existing| existing.name == spec.name)
        {
            Some(index) => self.specs[index] = spec,
            None => self.specs.push(spec),
        }
        self
    }

    pub(crate) fn payload(&self, owner: bool) -> Option<Value> {
        self.payload_for(owner, true)
    }

    pub(crate) fn payload_for(&self, owner: bool, feature_tools: bool) -> Option<Value> {
        self.payload_for_mode(ToolMode {
            owner,
            feature_tools,
            ..ToolMode::default()
        })
    }
}

impl ChatConfig {
    pub(crate) fn with_tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    pub(crate) fn with_research_cooldown(mut self, cooldown: Duration) -> Self {
        self.research_cooldown = cooldown;
        self
    }
}

pub(crate) fn empty_parameters() -> Value {
    serde_json::json!({"type": "object", "properties": {}})
}

/// Ids that the improvement notifier would deliver from `dir`.
pub(crate) fn notifiable_ids(dir: &Path) -> Vec<String> {
    self_improve::collect_updates(dir)
        .into_iter()
        .filter_map(|update| {
            update
                .value
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// Creates a temporary SQLite database for a test.
///
/// # Panics
///
/// Panics when the temporary directory or the database cannot be created.
pub(crate) async fn test_pool() -> (tempfile::TempDir, SqlitePool) {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    (dir, pool)
}

pub(crate) fn write_outbox(root: &Path, name: &str, value: Value) {
    write_json(&root.join("outbox"), name, value);
}

pub(crate) fn write_inbox(root: &Path, name: &str, value: Value) {
    write_json(&root.join("inbox"), name, value);
}

/// Writes a JSON value under `dir`, creating the directory.
///
/// # Panics
///
/// Panics when the directory or the file cannot be written.
fn write_json(dir: &Path, name: &str, value: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), value.to_string()).unwrap();
    drop(value);
}

pub(crate) fn tool_response(name: &str, arguments: Value) -> String {
    let arguments_text = arguments.to_string();
    drop(arguments);
    serde_json::json!({"choices": [{"message": {
        "role": "assistant",
        "content": null,
        "tool_calls": [{"id": "call_1", "type": "function", "function": {
            "name": name,
            "arguments": arguments_text,
        }}],
    }}]})
    .to_string()
}

pub(crate) fn reply_response(text: &str) -> String {
    serde_json::json!({"choices": [{"message": {"role": "assistant", "content": text}}]})
        .to_string()
}

pub(crate) fn tool_contents(request: &str) -> Vec<String> {
    let body = body_of(request);
    let Some(messages) = body["messages"].as_array() else {
        return Vec::new();
    };
    messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect()
}

/// Production takes one `ChatTurn`; these let cases spell it out positionally
/// without pushing any function past the arity limit.
macro_rules! chat_reply {
    ($chat:expr, $pool:expr, $stickers:expr, $catalog:expr, $chat_id:expr, $user_id:expr, $name:expr, $message_id:expr, $owner:expr, $prompt:expr, $image:expr $(,)?) => {
        crate::chat_reply_with_proposal(
            $chat,
            $pool,
            $stickers,
            $catalog,
            &crate::ChatTurn {
                mode: crate::TurnMode::Chat,
                chat_id: $chat_id,
                user_id: $user_id,
                sender_name: $name,
                username: None,
                message_id: $message_id,
                reply_user_id: None,
                owner: $owner,
                prompt: $prompt,
                original_prompt_blank: $prompt.trim().is_empty(),
                image: $image,
                effort: None,
                followup: false,
                router_mode: crate::RouterMode::Off,
                reply_context: None,
                bot: None,
            },
            None,
            None,
        )
    };
}

macro_rules! chat_reply_with_proposal {
    ($chat:expr, $pool:expr, $stickers:expr, $catalog:expr, $chat_id:expr, $user_id:expr, $name:expr, $message_id:expr, $owner:expr, $prompt:expr, $image:expr, $proposal:expr $(,)?) => {
        crate::chat_reply_with_proposal(
            $chat,
            $pool,
            $stickers,
            $catalog,
            &crate::ChatTurn {
                mode: crate::TurnMode::Chat,
                chat_id: $chat_id,
                user_id: $user_id,
                sender_name: $name,
                username: None,
                message_id: $message_id,
                reply_user_id: None,
                owner: $owner,
                prompt: $prompt,
                original_prompt_blank: $prompt.trim().is_empty(),
                image: $image,
                effort: None,
                followup: false,
                router_mode: crate::RouterMode::Off,
                reply_context: None,
                bot: None,
            },
            $proposal,
            None,
        )
    };
}

pub(crate) use chat_reply;
pub(crate) use chat_reply_with_proposal;

/// One-shot `TypeSafe` System One stub shared by the router and reasoning tests:
/// records every request body and answers with a fixed status and body.
pub(crate) struct JevStub {
    pub url: Url,
    pub requests: Arc<AtomicUsize>,
    pub bodies: Arc<Mutex<Vec<String>>>,
    pub task: JoinHandle<()>,
}

impl Drop for JevStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts a System One stub that records request bodies.
///
/// # Panics
///
/// Panics when the listener cannot bind or a request cannot be read.
pub(crate) async fn jev_stub(status: &'static str, body: String, delay: Duration) -> JevStub {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind stub");
    let address = listener.local_addr().expect("stub address");
    let url = Url::parse(&format!("http://{address}/v1/systemone")).expect("stub url");
    let requests = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let captured_requests = Arc::clone(&requests);
    let captured_bodies = Arc::clone(&bodies);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let _: usize = captured_requests.fetch_add(1, Ordering::SeqCst);
            let response_body = body.clone();
            let connection_bodies = Arc::clone(&captured_bodies);
            drop(tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(head_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head =
                            String::from_utf8_lossy(&buffer[..head_end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buffer.len() >= head_end.saturating_add(4).saturating_add(length) {
                            let start = head_end.saturating_add(4);
                            let end = start.saturating_add(length).min(buffer.len());
                            connection_bodies
                                .lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&buffer[start..end]).to_string());
                            break;
                        }
                    }
                }
                if !delay.is_zero() {
                    time::sleep(delay).await;
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                drop(stream.write_all(response.as_bytes()).await);
                drop(stream.flush().await);
            }));
        }
    });
    JevStub {
        url,
        requests,
        bodies,
        task,
    }
}

use self::alloc::collections::VecDeque;
use crate::attachment_image::AttachmentFetcher;
use crate::bounded_fetch::Fetched;
use crate::fetch_error::{FetchCategory, FetchError};
use core::pin::Pin;
use std::sync::Mutex;

/// Replays a scripted response per `fetch` call.
///
/// An image-attachment test states the page, the redirect the detector had to
/// follow, and the failure in the exact order they occur; an exhausted queue
/// fails rather than hangs.
pub(crate) struct MockAttachmentFetcher {
    responses: Mutex<VecDeque<Result<Fetched, FetchError>>>,
    calls: AtomicUsize,
}

impl Default for MockAttachmentFetcher {
    fn default() -> Self {
        Self {
            responses: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
        }
    }
}

impl MockAttachmentFetcher {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&self, response: Result<Fetched, FetchError>) {
        if let Ok(mut queue) = self.responses.lock() {
            queue.push_back(response);
        }
    }

    /// How many times the seam was entered.
    ///
    /// A case that expects a scripted body
    /// also asserts the request count, so an accidental network path shows up as
    /// a skipped call rather than a silently passing assertion.
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl AttachmentFetcher for MockAttachmentFetcher {
    fn fetch<'borrow>(
        &'borrow self,
        _url: Url,
        _accept: &'static str,
        _cap: usize,
        _deadline: time::Instant,
    ) -> Pin<Box<dyn Future<Output = Result<Fetched, FetchError>> + Send + 'borrow>> {
        // Take the scripted response outside the future: the guard must not
        // live across the await inside it.
        let _: usize = self.calls.fetch_add(1, Ordering::Relaxed);
        let response = self
            .responses
            .lock()
            .ok()
            .and_then(|mut queue| queue.pop_front());
        Box::pin(async move {
            response.unwrap_or_else(|| {
                Err(FetchError {
                    category: FetchCategory::Transport,
                    status: None,
                    host: None,
                    path: None,
                    message: "mock attachment fetcher is exhausted".to_owned(),
                    retry_after: None,
                })
            })
        })
    }
}

/// Builds a ZIP archive from name/content pairs, storing every part.
///
/// # Panics
///
/// Panics when a fixture part exceeds the `u32`/`u16` ZIP field sizes.
pub(crate) fn zip_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    zip_archive_with(entries, false)
}

/// Builds a ZIP archive from name/content pairs, deflating every part.
///
/// # Panics
///
/// Panics when a fixture part exceeds the `u32`/`u16` ZIP field sizes.
pub(crate) fn zip_archive_deflated(entries: &[(&str, &[u8])]) -> Vec<u8> {
    zip_archive_with(entries, true)
}

/// Appends one little-endian `u16` to a byte buffer.
fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Appends one little-endian `u32` to a byte buffer.
fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Builds a ZIP archive whose parts are stored or raw-deflated.
///
/// # Panics
///
/// Panics when a fixture part exceeds the `u32`/`u16` ZIP field sizes.
fn zip_archive_with(entries: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
    let method = if deflate { 8_u16 } else { 0_u16 };
    let mut archive = Vec::new();
    let mut directory = Vec::new();
    for (name, content) in entries {
        let payload = if deflate {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(content).unwrap();
            encoder.finish().unwrap()
        } else {
            content.to_vec()
        };
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).unwrap();
        let offset = u32::try_from(archive.len()).unwrap();
        let compressed = u32::try_from(payload.len()).unwrap();
        let size = u32::try_from(content.len()).unwrap();
        // Local file header.
        push_u32(&mut archive, 0x0403_4b50);
        push_u16(&mut archive, 20);
        push_u16(&mut archive, 0);
        push_u16(&mut archive, method);
        push_u16(&mut archive, 0);
        push_u16(&mut archive, 0);
        push_u32(&mut archive, 0);
        push_u32(&mut archive, compressed);
        push_u32(&mut archive, size);
        push_u16(&mut archive, name_len);
        push_u16(&mut archive, 0);
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(&payload);
        // Central directory record.
        push_u32(&mut directory, 0x0201_4b50);
        push_u16(&mut directory, 20);
        push_u16(&mut directory, 20);
        push_u16(&mut directory, 0);
        push_u16(&mut directory, method);
        push_u16(&mut directory, 0);
        push_u16(&mut directory, 0);
        push_u32(&mut directory, 0);
        push_u32(&mut directory, compressed);
        push_u32(&mut directory, size);
        push_u16(&mut directory, name_len);
        push_u16(&mut directory, 0);
        push_u16(&mut directory, 0);
        push_u16(&mut directory, 0);
        push_u16(&mut directory, 0);
        push_u32(&mut directory, 0);
        push_u32(&mut directory, offset);
        directory.extend_from_slice(name_bytes);
    }
    let start = u32::try_from(archive.len()).unwrap();
    let count = u16::try_from(entries.len()).unwrap();
    let size = u32::try_from(directory.len()).unwrap();
    archive.extend_from_slice(&directory);
    // End of central directory.
    push_u32(&mut archive, 0x0605_4b50);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, 0);
    push_u16(&mut archive, count);
    push_u16(&mut archive, count);
    push_u32(&mut archive, size);
    push_u32(&mut archive, start);
    push_u16(&mut archive, 0);
    archive
}
