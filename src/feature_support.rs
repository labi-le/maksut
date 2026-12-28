use crate::test_support::*;
use crate::*;

extern crate alloc;

use alloc::collections::VecDeque;
use core::fmt::Write as _;
use core::str;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use url::form_urlencoded;

pub(crate) const LINK: &str = "https://www.youtube.com/playlist?list=features&variant=one";
pub(crate) const SECRET: &str = "synthetic-secret-marker";

#[derive(Clone, Debug)]
pub(crate) struct FeatureRequest {
    /// Bot API method name, lowercased.
    pub method: String,
    /// Parsed request fields.
    pub fields: Value,
    /// Multipart uploads keyed by field name.
    pub uploads: Vec<(String, Vec<u8>)>,
}

impl FeatureRequest {
    pub(crate) fn is_media(&self) -> bool {
        matches!(
            self.method.as_str(),
            "sendmediagroup" | "sendphoto" | "sendvideo" | "sendaudio" | "senddocument"
        )
    }

    pub(crate) fn is_text_reply(&self) -> bool {
        matches!(self.method.as_str(), "sendmessage" | "sendrichmessage")
    }

    /// Reply body as delivered: `text` for `sendMessage`, the HTML flavour of
    /// `rich_message` for `sendRichMessage`.
    pub(crate) fn reply_text(&self) -> &str {
        if self.method == "sendrichmessage" {
            self.fields["rich_message"]["html"].as_str().unwrap_or("")
        } else {
            self.fields["text"].as_str().unwrap_or("")
        }
    }

    /// Media descriptors carried by the request.
    ///
    /// # Panics
    ///
    /// Panics when a media-group request has no `media` array.
    pub(crate) fn media(&self) -> Vec<Value> {
        if self.method == "sendmediagroup" {
            return self.fields["media"]
                .as_array()
                .expect("album media array")
                .clone();
        }
        let kind = match self.method.as_str() {
            "sendphoto" => "photo",
            "sendvideo" => "video",
            "sendaudio" => "audio",
            "senddocument" => "document",
            _ => return Vec::new(),
        };
        vec![serde_json::json!({
            "type": kind, "media": self.fields[kind], "caption": self.fields["caption"],
            "parse_mode": self.fields["parse_mode"],
            "supports_streaming": self.fields["supports_streaming"],
        })]
    }

    pub(crate) fn upload(&self, media: &Value) -> Option<&[u8]> {
        let name = media["media"].as_str()?.strip_prefix("attach://")?;
        self.uploads
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, bytes)| bytes.as_slice())
    }
}

pub(crate) enum FeatureReply {
    Reject {
        code: u16,
        description: String,
        retry_after: Option<u32>,
    },
    Disconnect,
    InvalidResponse,
    MissingIds,
}

impl FeatureReply {
    pub(crate) fn reject(description: &str) -> Self {
        Self::Reject {
            code: 400,
            description: description.into(),
            retry_after: None,
        }
    }

    pub(crate) fn rate_limit() -> Self {
        Self::Reject {
            code: 429,
            description: "Too Many Requests: retry after 17".into(),
            retry_after: Some(17),
        }
    }
}

#[derive(Default)]
pub(crate) struct FeatureApiState {
    /// Queued canned replies for media requests.
    pub replies: VecDeque<FeatureReply>,
    /// Queued canned replies for sticker requests.
    pub sticker_replies: VecDeque<FeatureReply>,
    /// Whether `deleteMessage` should fail.
    pub delete_fails: bool,
    /// Whether `sendMessage` should fail with a non-permanent error.
    pub send_message_fails: bool,
    /// Number of successful `sendMessage` calls before failures start.
    pub send_message_success_limit: Option<usize>,
    /// Whether a limited `sendMessage` failure is a permanent chat rejection.
    pub send_message_failure_permanent: bool,
    /// `sendMessage` calls observed while the limit is active.
    pub send_message_calls: usize,
    /// Reply target id that Telegram rejects as missing for strict replies.
    pub missing_reply_id: Option<i64>,
    /// Reply target id whose strict send fails ambiguously.
    pub ambiguous_reply_id: Option<i64>,
    /// Whether successful sends echo a requested reply target in `reply_to_message`.
    pub reply_parent_echo: bool,
}

pub(crate) struct FeatureApi {
    /// Bot pointed at the stub server.
    pub bot: Bot,
    /// Stub server base URL.
    pub url: Url,
    /// Requests received by the stub.
    pub requests: Arc<Mutex<Vec<FeatureRequest>>>,
    /// Canned replies and failure switches.
    pub state: Arc<Mutex<FeatureApiState>>,
    /// Aborted when the fixture is dropped.
    pub server: JoinHandle<()>,
}

impl Drop for FeatureApi {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Parses one Bot API field as JSON, falling back to plain UTF-8 text.
///
/// # Panics
///
/// Panics when the value is neither JSON nor valid UTF-8.
pub(crate) fn feature_field(value: &[u8]) -> Value {
    serde_json::from_slice(value).unwrap_or_else(|_| {
        Value::String(String::from_utf8(value.to_vec()).expect("UTF-8 Bot API field"))
    })
}

/// Reads one Bot API request into method, fields, and uploads.
///
/// # Panics
///
/// Panics when the request line, multipart framing, or JSON body is malformed.
pub(crate) async fn feature_read_request(stream: &mut TcpStream) -> FeatureRequest {
    let (headers, body) = read_bot_api_request(stream).await;
    let path = headers
        .split_whitespace()
        .nth(1)
        .expect("Bot API method path");
    let header = |name: &str| {
        headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    };
    let content_type = header("content-type").unwrap_or("");
    let mut fields = serde_json::json!({});
    let mut uploads = Vec::new();
    let multipart = content_type.starts_with("multipart/form-data");
    let form = content_type.starts_with("application/x-www-form-urlencoded");
    if multipart {
        let boundary = content_type
            .split(';')
            .find_map(|part| part.trim().strip_prefix("boundary="))
            .expect("multipart boundary")
            .trim_matches('"');
        let delimiter = format!("--{boundary}");
        let next_delimiter = format!("\r\n{delimiter}");
        let mut cursor = test_find(&body, delimiter.as_bytes())
            .unwrap()
            .saturating_add(delimiter.len());
        loop {
            if body[cursor..].starts_with(b"--") {
                break;
            }
            assert!(body[cursor..].starts_with(b"\r\n"));
            cursor = cursor.saturating_add(2);
            let header_end = test_find(&body[cursor..], b"\r\n\r\n").unwrap();
            let end = cursor.saturating_add(header_end);
            let part_headers = str::from_utf8(&body[cursor..end]).unwrap();
            let disposition = part_headers
                .lines()
                .find(|line| {
                    line.to_ascii_lowercase()
                        .starts_with("content-disposition:")
                })
                .expect("multipart disposition");
            let attribute = |name: &str| {
                disposition.split(';').find_map(|part| {
                    let (key, value) = part.trim().split_once('=')?;
                    (key == name).then(|| value.trim_matches('"'))
                })
            };
            let name = attribute("name").expect("multipart field name");
            cursor = end.saturating_add(4);
            let delimiter_offset = test_find(&body[cursor..], next_delimiter.as_bytes()).unwrap();
            let part_end = cursor.saturating_add(delimiter_offset);
            let value = &body[cursor..part_end];
            if attribute("filename").is_some() {
                uploads.push((name.to_owned(), value.to_vec()));
                fields[name] = Value::String(format!("attach://{name}"));
            } else if matches!(name, "caption" | "text") {
                fields[name] = Value::String(String::from_utf8(value.to_vec()).unwrap());
            } else {
                fields[name] = feature_field(value);
            }
            cursor = part_end.saturating_add(2).saturating_add(delimiter.len());
        }
    }
    if form {
        for (name, value) in form_urlencoded::parse(&body) {
            fields[name.as_ref()] = feature_field(value.as_bytes());
        }
    }
    if !multipart && !form && !body.is_empty() {
        fields = serde_json::from_slice(&body).expect("JSON Bot API body");
    }
    FeatureRequest {
        method: path.rsplit('/').next().unwrap().to_ascii_lowercase(),
        fields,
        uploads,
    }
}

pub(crate) fn feature_message(
    chat: i64,
    ordinal: usize,
    kind: Option<&str>,
    file_id: &str,
) -> Value {
    let mut message = serde_json::json!({
        "message_id": 100_usize.saturating_add(ordinal), "date": 1_700_000_000_i64,
        "chat": { "id": chat, "type": if chat < 0 { "supergroup" } else { "private" } },
    });
    let file = serde_json::json!({
        "file_id": file_id, "file_unique_id": format!("unique-{file_id}"), "file_size": 20_i64,
        "width": 32_i64, "height": 32_i64, "duration": 1_i64, "file_name": "delivered.bin",
        "mime_type": match kind {
            Some("video") => "video/mp4",
            Some("audio") => "audio/mpeg",
            Some("document") => "application/octet-stream",
            _ => "image/jpeg",
        },
    });
    if let Some(media_kind) = kind {
        message[media_kind] = if media_kind == "photo" {
            serde_json::json!([file])
        } else {
            file
        };
    } else {
        message["text"] = serde_json::json!("delivered");
    }
    message
}

impl FeatureApi {
    /// Starts the stub server on an ephemeral loopback port.
    ///
    /// # Panics
    ///
    /// Panics when the listener cannot bind or its address cannot be parsed.
    pub(crate) async fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(Mutex::new(FeatureApiState::default()));
        let records = Arc::clone(&requests);
        let replies = Arc::clone(&state);
        let server = tokio::spawn(feature_server(listener, records, replies));
        Self {
            bot: Bot::new("123:features-token-one").set_api_url(url.clone()),
            url,
            requests,
            state,
            server,
        }
    }

    pub(crate) async fn snapshot(&self) -> Vec<FeatureRequest> {
        self.requests.lock().await.clone()
    }
    pub(crate) async fn clear(&self) {
        self.requests.lock().await.clear();
    }
    pub(crate) async fn reject_next(&self, reply: FeatureReply) {
        self.state.lock().await.replies.push_back(reply);
    }
    /// Queues one failure for the next `sendSticker` request.
    pub(crate) async fn fail_sticker_next(&self, reply: FeatureReply) {
        self.state.lock().await.sticker_replies.push_back(reply);
    }
    /// Makes successful sends echo the requested reply target as `reply_to_message`.
    pub(crate) async fn echo_reply_parents(&self) {
        self.state.lock().await.reply_parent_echo = true;
    }
    /// Makes every subsequent `sendMessage` fail non-permanently.
    pub(crate) async fn reject_send_message(&self) {
        self.state.lock().await.send_message_fails = true;
    }
    /// Makes strict replies to `id` fail as if the old message were deleted.
    pub(crate) async fn reject_reply_target(&self, id: i64) {
        self.state.lock().await.missing_reply_id = Some(id);
    }
    /// Makes strict replies to `id` fail ambiguously as a server error.
    pub(crate) async fn fail_reply_target_ambiguously(&self, id: i64) {
        self.state.lock().await.ambiguous_reply_id = Some(id);
    }
    /// Lets `successes` `sendMessage` calls succeed, then fails non-permanently.
    pub(crate) async fn fail_send_message_after(&self, successes: usize) {
        let mut state = self.state.lock().await;
        state.send_message_success_limit = Some(successes);
        state.send_message_failure_permanent = false;
        state.send_message_calls = 0;
    }
    /// Lets `successes` `sendMessage` calls succeed, then fails permanently.
    pub(crate) async fn fail_send_message_after_permanent(&self, successes: usize) {
        let mut state = self.state.lock().await;
        state.send_message_success_limit = Some(successes);
        state.send_message_failure_permanent = true;
        state.send_message_calls = 0;
    }
}

/// Accepts Bot API requests until the fixture is dropped.
///
/// # Panics
///
/// Panics when accepting a connection, reading a request, or writing a response
/// fails.
async fn feature_server(
    listener: TcpListener,
    records: Arc<Mutex<Vec<FeatureRequest>>>,
    replies: Arc<Mutex<FeatureApiState>>,
) {
    let mut ordinal = 0_usize;
    #[expect(
        clippy::infinite_loop,
        reason = "the fixture server serves requests until its task is aborted"
    )]
    loop {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = feature_read_request(&mut stream).await;
        let Some(response) =
            serve_request(&mut stream, request, &records, &replies, &mut ordinal).await
        else {
            continue;
        };
        let body = match response {
            Value::String(raw) => raw,
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Array(_)
            | Value::Object(_) => response.to_string(),
        };
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
    }
}

/// Builds the response for one request, or writes a binary body and returns `None`.
///
/// # Panics
///
/// Panics when a media reply lacks a `type` field or a fixture file write fails.
async fn serve_request(
    stream: &mut TcpStream,
    request: FeatureRequest,
    records: &Mutex<Vec<FeatureRequest>>,
    replies: &Mutex<FeatureApiState>,
    ordinal: &mut usize,
) -> Option<Value> {
    let method = request.method.clone();
    let chat = request.fields["chat_id"]
        .as_i64()
        .or_else(|| {
            let value = request.fields["chat_id"].as_str()?;
            value.parse().ok()
        })
        .unwrap_or(1);
    let mut api_state = replies.lock().await;
    let reply = if request.is_media() {
        api_state.replies.pop_front()
    } else if method == "sendsticker" {
        api_state.sticker_replies.pop_front()
    } else {
        None
    };
    let delete_fails = api_state.delete_fails;
    let send_message_failure_permanent = api_state.send_message_failure_permanent;
    let missing_reply_id = api_state.missing_reply_id;
    let ambiguous_reply_id = api_state.ambiguous_reply_id;
    let reply_parent_echo = api_state.reply_parent_echo;
    let send_message_fails = if method == "sendmessage" {
        let limited = api_state
            .send_message_success_limit
            .is_some_and(|limit| api_state.send_message_calls >= limit);
        if api_state.send_message_success_limit.is_some() {
            api_state.send_message_calls = api_state.send_message_calls.saturating_add(1);
        }
        api_state.send_message_fails || limited
    } else {
        false
    };
    drop(api_state);
    let media = request.media();
    let inline_edit = request.fields.get("inline_message_id").is_some();
    let file_id = request.fields["file_id"]
        .as_str()
        .unwrap_or("file-1")
        .to_owned();
    let reply_target = request
        .fields
        .pointer("/reply_parameters/message_id")
        .and_then(Value::as_i64);
    let reply_allow_missing = request
        .fields
        .pointer("/reply_parameters/allow_sending_without_reply")
        .and_then(Value::as_bool)
        == Some(true);
    let is_text_send = matches!(method.as_str(), "sendmessage" | "sendrichmessage");
    records.lock().await.push(request);
    if let Some(ambiguous) = ambiguous_reply_id
        && is_text_send
        && reply_target == Some(ambiguous)
        && !reply_allow_missing
    {
        return Some(reject_response(500, "Internal Server Error 500", None));
    }
    if let Some(missing) = missing_reply_id
        && is_text_send
        && reply_target == Some(missing)
        && !reply_allow_missing
    {
        return Some(reject_response(
            400,
            "Bad Request: message to be replied not found",
            None,
        ));
    }
    if send_message_fails {
        let description = if send_message_failure_permanent {
            "Bad Request: not enough rights to send messages"
        } else {
            "Bad Request: message text is empty"
        };
        return Some(reject_response(400, description, None));
    }
    match reply {
        Some(FeatureReply::Disconnect) => None,
        Some(FeatureReply::InvalidResponse) => Some(Value::String(format!(
            "invalid JSON https://evil.invalid/?token={SECRET} Cookie: {SECRET} BOT_TOKEN={SECRET}"
        ))),
        Some(FeatureReply::Reject {
            code,
            description,
            retry_after,
        }) => Some(reject_response(code, &description, retry_after)),
        Some(FeatureReply::MissingIds) => {
            let messages = missing_id_messages(chat, &media, ordinal);
            Some(messages_response(&method, messages))
        }
        None if method == "deletemessage" => Some(delete_response(delete_fails)),
        // Telegram answers an inline `editMessageText` with `True`, not with a
        // message object; a chat edit answers with the edited message.
        None if method == "editmessagetext" && inline_edit => {
            Some(serde_json::json!({"ok": true, "result": true}))
        }
        None if method == "getfile" => Some(getfile_response(&file_id)),
        None if method == "test.jpg" || method == "test.png" => {
            write_fixture_file(stream, &method).await;
            None
        }
        None => {
            let messages = fallback_messages(chat, &media, ordinal);
            let mut result = if method == "sendmediagroup" {
                Value::Array(messages)
            } else {
                messages
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| feature_message(chat, *ordinal, None, ""))
            };
            if reply_parent_echo && let Some(target) = reply_target {
                if let Value::Array(items) = &mut result {
                    for message in items {
                        attach_reply_parent(message, chat, target);
                    }
                } else {
                    attach_reply_parent(&mut result, chat, target);
                }
            }
            Some(serde_json::json!({"ok": true, "result": result}))
        }
    }
}

/// Copies the echoed reply parent into one successful response message.
fn attach_reply_parent(message: &mut Value, chat: i64, target: i64) {
    message["reply_to_message"] = serde_json::json!({
        "message_id": target,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": if chat < 0 { "supergroup" } else { "private" }},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": "echoed parent",
    });
}

/// Messages for a media reply that omitted file ids.
///
/// # Panics
///
/// Panics when a media descriptor lacks a `type` field.
fn missing_id_messages(chat: i64, media: &[Value], ordinal: &mut usize) -> Vec<Value> {
    media
        .iter()
        .enumerate()
        .map(|(index, item)| {
            *ordinal = ordinal.saturating_add(1);
            let kind = item["type"].as_str().unwrap();
            feature_message(
                chat,
                *ordinal,
                (index != 0).then_some(kind),
                &format!("features-{kind}-{}", *ordinal),
            )
        })
        .collect()
}

/// Messages that reuse the request's file ids unless they are uploads.
///
/// # Panics
///
/// Panics when a media descriptor lacks a `type` field.
fn fallback_messages(chat: i64, media: &[Value], ordinal: &mut usize) -> Vec<Value> {
    media
        .iter()
        .map(|item| {
            *ordinal = ordinal.saturating_add(1);
            let kind = item["type"].as_str().unwrap();
            let id = item["media"]
                .as_str()
                .filter(|id| !id.starts_with("attach://"))
                .map_or_else(|| format!("features-{kind}-{}", *ordinal), str::to_owned);
            feature_message(chat, *ordinal, Some(kind), &id)
        })
        .collect()
}

/// Result envelope for a media reply that supplied its own file ids.
///
/// # Panics
///
/// Panics when a non-group reply carries no messages.
fn messages_response(method: &str, messages: Vec<Value>) -> Value {
    let result = if method == "sendmediagroup" {
        serde_json::json!(messages)
    } else {
        messages.into_iter().next().unwrap()
    };
    serde_json::json!({"ok": true, "result": result})
}

/// Error envelope for a canned rejection.
fn reject_response(code: u16, description: &str, retry_after: Option<u32>) -> Value {
    let mut response = serde_json::json!({"ok": false,
        "error_code": code, "description": description});
    if let Some(seconds) = retry_after {
        response["parameters"] = serde_json::json!({"retry_after": seconds});
    }
    response
}

/// Response for `deleteMessage`, honouring the failure switch.
fn delete_response(delete_fails: bool) -> Value {
    if delete_fails {
        serde_json::json!({"ok": false, "error_code": 400_i64,
            "description": "Bad Request: not enough rights to delete messages"})
    } else {
        serde_json::json!({"ok": true, "result": true})
    }
}

/// Response for `getFile`, including the fixture path.
fn getfile_response(file_id: &str) -> Value {
    if file_id.contains("missing") {
        serde_json::json!({"ok": false, "error_code": 400_i64, "description": "Bad Request: invalid file_id"})
    } else {
        let file_path = if file_id.contains("doc") {
            "photos/test.png"
        } else {
            "photos/test.jpg"
        };
        serde_json::json!({
            "ok": true,
            "result": {
                "file_id": file_id,
                "file_unique_id": format!("unique-{file_id}"),
                "file_size": 4_i64,
                "file_path": file_path
            }
        })
    }
}

/// Writes the fixture body for `test.jpg` or `test.png`.
///
/// # Panics
///
/// Panics when writing the response fails.
async fn write_fixture_file(stream: &mut TcpStream, method: &str) {
    let (content_type, bytes): (&str, &[u8]) = if method == "test.png" {
        ("image/png", b"\x89PNG\r\n\x1a\n")
    } else {
        ("image/jpeg", b"\xff\xd8\xff\xd9")
    };
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(bytes).await.unwrap();
}

/// Shell script that emulates the yt-dlp download contract.
///
/// # Panics
///
/// Panics when a fixture filename or description cannot be formatted.
pub(crate) fn feature_script(root: &Path, extensions: &[&str], tail: &str) -> String {
    let mut script = format!(
        r#"#!/bin/sh
# CUSTOM_METADATA
printf 'call\n' >> '{}/calls'
for arg in "$@"; do
  if [ "$arg" = --dump-single-json ]; then
printf '%s\n' '{{"formats":[]}}'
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
"#,
        root.display()
    );
    for (index, extension) in extensions.iter().enumerate() {
        // Reverse lexical filenames to expose any sorting of publication order.
        let name = format!(
            "asset-{:02}.{extension}",
            extensions.len().saturating_sub(index)
        );
        let description = serde_json::to_string(&format!("Post {index} & <source>")).unwrap();
        if *extension == "mp4" {
            writeln!(script, "cp '{}' \"$dir/{name}\"", av_fixture().display()).unwrap_or_default();
        } else {
            writeln!(script, "printf '%s' 'asset-{index:02}' > \"$dir/{name}\"")
                .unwrap_or_default();
        }
        write!(
            script,
            "printf '%s\\n' \"$dir/{name}\" >> \"$manifest\"\nprintf '\"%s\"\\t\"\"\\t%s\\n' \"$dir/{name}\" '{description}'\n"
        )
        .unwrap_or_default();
    }
    script.push_str(tail);
    script.push('\n');
    script
}

/// Files and stub server shared by one feature test.
pub(crate) struct FeatureFixture {
    /// Temporary directory holding downloaded media.
    pub root: tempfile::TempDir,
    /// Settings pointed at the temporary directory.
    pub cfg: Arc<Settings>,
    /// Stub Bot API server.
    pub api: FeatureApi,
}

impl FeatureFixture {
    /// Builds the fixture for the given yt-dlp extensions and script tail.
    ///
    /// # Panics
    ///
    /// Panics when the temporary directory or stub server cannot be created.
    pub(crate) async fn new(extensions: &[&str], tail: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut cfg =
            fake_settings(root.path(), &feature_script(root.path(), extensions, tail)).await;
        cfg.max_media_bytes = 1_000_000;
        Self {
            root,
            cfg: Arc::new(cfg),
            api: FeatureApi::new().await,
        }
    }

    pub(crate) fn calls(&self) -> usize {
        fs::read_to_string(self.root.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Sends one message carrying `url`.
    ///
    /// # Panics
    ///
    /// Panics when [`Self::send_text`] panics.
    pub(crate) async fn send(&self, chat: i64, sender: u64, name: &str, url: &str) {
        Box::pin(self.send_text(chat, sender, name, url)).await;
    }

    /// Runs the real handler over a synthetic text message.
    ///
    /// # Panics
    ///
    /// Panics when the message cannot be built, the handler stalls, or it fails.
    pub(crate) async fn send_text(&self, chat: i64, sender: u64, name: &str, text: &str) {
        let message = serde_json::from_value::<Message>(serde_json::json!({
            "message_id": 73_i64, "date": 1_700_000_000_i64,
            "chat": { "id": chat, "type": if chat < 0 { "supergroup" } else { "private" } },
            "from": { "id": sender, "is_bot": false, "first_name": name,
                "last_name": "Never use surname", "username": "never_mention_username" },
            "text": text,
        }))
        .unwrap();
        time::timeout(
            Duration::from_secs(5),
            Box::pin(handle_message(
                self.api.bot.clone(),
                message,
                Arc::clone(&self.cfg),
            )),
        )
        .await
        .expect("feature handler stalled")
        .unwrap();
    }

    /// Warms the chat's media cache and asserts the second publication bypasses
    /// yt-dlp.
    ///
    /// # Panics
    ///
    /// Panics when a publication fails or stops using cached file ids.
    pub(crate) async fn warm(&self) {
        Box::pin(self.send(1, 1, "First", LINK)).await;
        let before = self.calls();
        self.api.clear().await;
        Box::pin(self.send(1, 1, "Second", LINK)).await;
        assert_eq!(
            self.calls(),
            before,
            "a warm same-chat publication must bypass yt-dlp"
        );
        let requests = self.api.snapshot().await;
        let media: Vec<_> = requests
            .iter()
            .filter(|request| request.is_media())
            .collect();
        assert!(
            !media.is_empty(),
            "warm publication must still be delivered"
        );
        assert!(
            media.iter().all(|request| request.uploads.is_empty()),
            "warm publication must use Telegram file_ids, not binary uploads"
        );
    }
}

/// Asserts every media or text delivery is silent.
///
/// # Panics
///
/// Panics when a delivery enables notifications.
pub(crate) fn feature_silent(requests: &[FeatureRequest]) {
    for request in requests
        .iter()
        .filter(|request| request.is_media() || request.method == "sendmessage")
    {
        assert_eq!(
            request.fields["disable_notification"], true,
            "{} must remain silent",
            request.method
        );
    }
}

/// Asserts failed or incomplete delivery did not delete the source message.
///
/// # Panics
///
/// Panics when a `deleteMessage` request was made.
pub(crate) fn feature_retained(requests: &[FeatureRequest]) {
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "deletemessage"),
        "failed or incomplete delivery must retain the source message"
    );
}

/// Returns the single user-facing failure reason and asserts it names the cause
/// without leaking untrusted diagnostics.
///
/// # Panics
///
/// Panics when there is not exactly one reason, it misses `keywords`, or it
/// contains a secret marker.
pub(crate) fn feature_reason(requests: &[FeatureRequest], keywords: &[&str]) -> String {
    let messages: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .map(|request| request.fields["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages.len(),
        1,
        "one actionable failure reason is expected"
    );
    let reason = messages[0].to_lowercase();
    assert!(
        keywords.iter().any(|keyword| reason.contains(keyword)),
        "specific cause {keywords:?} absent from user reason: {}",
        messages[0]
    );
    for secret in [
        SECRET,
        "https://evil.invalid",
        "cookie: ",
        "bot_token=",
        "features-token-one",
    ] {
        assert!(
            !reason.contains(secret),
            "untrusted diagnostics leaked to chat: {reason}"
        );
    }
    feature_silent(requests);
    reason
}

/// Asserts failure journals keep owner diagnostics but no secrets.
///
/// # Panics
///
/// Panics when the query fails, the journal is empty, or a secret leaks.
pub(crate) async fn feature_journal_is_safe(pool: &SqlitePool) {
    let rows: Vec<(String, String, String, String)> =
        sqlx::query_as("SELECT url_host, url_path, stage, detail FROM download_failures")
            .fetch_all(pool)
            .await
            .unwrap();
    assert!(
        !rows.is_empty(),
        "failure must remain available to owner diagnostics"
    );
    let events: Vec<(String, String)> =
        sqlx::query_as("SELECT stage, detail FROM download_failure_events")
            .fetch_all(pool)
            .await
            .unwrap();
    for field in rows
        .iter()
        .flat_map(|(host, path, stage, detail)| [host, path, stage, detail])
        .chain(events.iter().flat_map(|(stage, detail)| [stage, detail]))
    {
        for secret in [
            SECRET,
            "evil.invalid",
            "Cookie:",
            "BOT_TOKEN=",
            "?list=",
            "features-token-one",
        ] {
            assert!(
                !field.contains(secret),
                "untrusted diagnostic leaked to SQLite: {field}"
            );
        }
    }
}

/// Asserts the journal names one of `keywords` instead of a generic failure.
///
/// # Panics
///
/// Panics when the query fails or no keyword matches a recorded detail.
pub(crate) async fn feature_journal_cause(pool: &SqlitePool, keywords: &[&str]) {
    let details: Vec<String> = sqlx::query_scalar(
        "SELECT detail FROM download_failures UNION ALL SELECT detail FROM download_failure_events",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(
        details.iter().any(|detail| keywords
            .iter()
            .any(|keyword| detail.to_lowercase().contains(keyword))),
        "owner journal must keep the specific safe cause {keywords:?}, not a generic delivery failure: {details:?}"
    );
}
