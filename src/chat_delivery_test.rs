use crate::feature_support::{FeatureRequest, feature_read_request};
use crate::test_support::*;
use crate::*;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

struct ReceiptApiState {
    next_message_id: i32,
    drop_reply_metadata: bool,
    missing_reply_id: Option<i32>,
    reject_rich: bool,
    send_message_success_limit: Option<usize>,
    send_message_calls: usize,
}

impl Default for ReceiptApiState {
    fn default() -> Self {
        Self {
            next_message_id: 100,
            drop_reply_metadata: false,
            missing_reply_id: None,
            reject_rich: false,
            send_message_success_limit: None,
            send_message_calls: 0,
        }
    }
}

struct ReceiptApi {
    bot: Bot,
    requests: Arc<Mutex<Vec<FeatureRequest>>>,
    state: Arc<Mutex<ReceiptApiState>>,
    server: JoinHandle<()>,
}

impl Drop for ReceiptApi {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl ReceiptApi {
    async fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(Mutex::new(ReceiptApiState::default()));
        let records = Arc::clone(&requests);
        let replies = Arc::clone(&state);
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = feature_read_request(&mut stream).await;
                records.lock().await.push(request.clone());
                let body = receipt_response(&request, &replies).await.to_string();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        Self {
            bot: Bot::new("123:receipt-token").set_api_url(url),
            requests,
            state,
            server,
        }
    }

    async fn snapshot(&self) -> Vec<FeatureRequest> {
        self.requests.lock().await.clone()
    }

    async fn clear(&self) {
        self.requests.lock().await.clear();
    }

    async fn drop_reply_metadata(&self) {
        self.state.lock().await.drop_reply_metadata = true;
    }

    async fn reject_missing_target(&self, message_id: i32) {
        self.state.lock().await.missing_reply_id = Some(message_id);
    }

    async fn reject_rich(&self) {
        self.state.lock().await.reject_rich = true;
    }

    async fn fail_send_message_after(&self, successes: usize) {
        self.state.lock().await.send_message_success_limit = Some(successes);
    }
}

fn reject(description: &str) -> Value {
    json!({"ok": false, "error_code": 400, "description": description})
}

fn returned_message(chat: i64, id: i32, reply_to: Option<i32>) -> Value {
    let chat_type = if chat < 0 { "supergroup" } else { "private" };
    let mut message = json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": chat_type},
        "text": "ответ",
    });
    if let Some(parent) = reply_to {
        message["reply_to_message"] = json!({
            "message_id": parent,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": chat_type},
            "from": {"id": 2_i64, "is_bot": false, "first_name": "Участник"},
            "text": "оригинал",
        });
    }
    message
}

async fn receipt_response(request: &FeatureRequest, state: &Mutex<ReceiptApiState>) -> Value {
    let method = request.method.as_str();
    let chat = request.fields["chat_id"]
        .as_i64()
        .or_else(|| request.fields["chat_id"].as_str()?.parse().ok())
        .unwrap_or(1);
    let reply_target = request
        .fields
        .pointer("/reply_parameters/message_id")
        .and_then(Value::as_i64);
    let allow_missing = request
        .fields
        .pointer("/reply_parameters/allow_sending_without_reply")
        .and_then(Value::as_bool)
        == Some(true);
    if method == "deletemessage" {
        return json!({"ok": true, "result": true});
    }
    if method == "editmessagetext" {
        let id = request.fields["message_id"]
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
            .unwrap_or(100);
        return json!({"ok": true, "result": returned_message(chat, id, None)});
    }
    let is_send = matches!(method, "sendmessage" | "sendrichmessage" | "sendsticker");
    if !is_send {
        return json!({"ok": true, "result": returned_message(chat, 100, None)});
    }
    let mut api_state = state.lock().await;
    let call = if method == "sendmessage" {
        let call = api_state.send_message_calls;
        api_state.send_message_calls = api_state.send_message_calls.saturating_add(1);
        Some(call)
    } else {
        None
    };
    let target = reply_target.and_then(|id| i32::try_from(id).ok());
    if target.is_some() && api_state.missing_reply_id == target && !allow_missing {
        return reject("Bad Request: message to be replied not found");
    }
    if method == "sendrichmessage" && api_state.reject_rich {
        return reject("Bad Request: rich message rejected");
    }
    if let Some(limit) = api_state.send_message_success_limit
        && method == "sendmessage"
        && call.is_some_and(|index| index >= limit)
    {
        return reject("Bad Request: message text is empty");
    }
    let id = api_state.next_message_id;
    api_state.next_message_id = api_state.next_message_id.saturating_add(1);
    let parent = if api_state.drop_reply_metadata {
        None
    } else {
        target
    };
    json!({"ok": true, "result": returned_message(chat, id, parent)})
}

async fn fixture() -> (tempfile::TempDir, Arc<Settings>, ReceiptApi) {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    (root, Arc::new(settings), ReceiptApi::new().await)
}

async fn insert_message(
    pool: &SqlitePool,
    chat_id: i64,
    text: &str,
    message_id: i32,
    thread_id: Option<i32>,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, 2, 'Участник', 'user', ?, ?, 0, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind(text)
    .bind(i64::from(message_id))
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

fn incoming_message(chat: i64, id: i32, text: &str, topic: Option<i32>) -> Message {
    let mut payload = json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": if chat < 0 { "supergroup" } else { "private" }},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": text,
    });
    if let Some(topic) = topic {
        payload["chat"]["is_forum"] = json!(true);
        payload["is_topic_message"] = json!(true);
        payload["message_thread_id"] = json!(topic);
    }
    match serde_json::from_value(payload) {
        Ok(message) => message,
        Err(error) => panic!("invalid synthetic message: {error}"),
    }
}

type AssistantRow = (
    Option<i64>,
    String,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    i64,
    i64,
);

async fn assistant_rows(pool: &SqlitePool, chat_id: i64) -> Vec<AssistantRow> {
    sqlx::query_as(
        "SELECT message_id, text, reply_to_message_id, trigger_message_id, thread_id, flags, author_id \
         FROM chat_messages WHERE chat_id = ? AND role = 'assistant' ORDER BY id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn text_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.is_text_reply())
        .collect()
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_text_records_confirmed_parent_trigger_and_topic() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            "ответ".to_owned(),
            Some(501),
            Some(900),
            Some(55),
            0,
            1
        )]
    );
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        json!(501)
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_text_does_not_manufacture_parent_without_evidence() {
    let (_root, cfg, api) = fixture().await;
    api.drop_reply_metadata().await;
    let current = incoming_message(1, 900, "вопрос", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, 1).await,
        vec![(Some(100), "ответ".to_owned(), None, Some(900), None, 0, 1)]
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_strict_target_without_returned_parent_stores_null() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    api.drop_reply_metadata().await;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            "ответ".to_owned(),
            None,
            Some(900),
            Some(55),
            0,
            1
        )]
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_fallback_records_actual_current_parent() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    api.reject_missing_target(501).await;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let rows = assistant_rows(&cfg.database, chat).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (message_id, text, reply_to, trigger, thread, flags, author) = &rows[0];
    assert_eq!(
        (*message_id, *reply_to, *trigger, *thread, *flags, *author),
        (Some(100), Some(900), Some(900), Some(55), 0, 1)
    );
    assert!(text.contains("Не удалось привязать"), "{text}");
    assert!(text.contains("ответ"), "{text}");
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 2, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        json!(501)
    );
    assert_eq!(
        replies[1].fields["reply_parameters"]["message_id"],
        json!(900)
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_rich_text_records_confirmed_parent() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а".repeat(5000),
            proposed_feature: true,
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let rows = assistant_rows(&cfg.database, chat).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].0, rows[0].2, rows[0].3, rows[0].4),
        (Some(100), Some(501), Some(900), Some(55))
    );
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(replies[0].method, "sendrichmessage");
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_rich_fallback_records_plain_receipt() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    api.reject_rich().await;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а".repeat(5000),
            proposed_feature: true,
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let rows = assistant_rows(&cfg.database, chat).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].0, rows[0].2, rows[0].3, rows[0].4),
        (Some(100), Some(501), Some(900), Some(55))
    );
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies[0].method, "sendrichmessage");
    assert!(
        replies[1..]
            .iter()
            .all(|reply| reply.method == "sendmessage"),
        "{requests:?}"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_partial_multipart_records_first_receipt_and_prefix() {
    let (_root, cfg, api) = fixture().await;
    let chat = 1;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, None).await;
    api.fail_send_message_after(1).await;
    let text = "а".repeat(17_000);
    let chunks = split_message(&text);
    assert!(chunks.len() > 1, "long reply must split");
    let current = incoming_message(chat, 900, "вопрос", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text,
            proposed_feature: true,
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let rows = assistant_rows(&cfg.database, chat).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].0, rows[0].2, rows[0].3, rows[0].4),
        (Some(100), Some(501), Some(900), None)
    );
    assert_eq!(rows[0].1, chunks[0]);
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 2, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        json!(501)
    );
    assert!(
        replies[1].fields.pointer("/reply_parameters").is_none(),
        "only the first chunk may carry the reply anchor"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_sticker_records_confirmed_parent_trigger_and_topic() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let row = insert_message(&cfg.database, chat, "старая реплика", 501, Some(55)).await;
    let current = incoming_message(chat, 900, "ответь стикером", Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            sticker: Some(FileId("sticker-target".into())),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            "[стикер]".to_owned(),
            Some(501),
            Some(900),
            Some(55),
            FLAG_JUNK,
            1
        )]
    );
    let requests = api.snapshot().await;
    let stickers: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "sendsticker")
        .collect();
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        json!(501)
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_sticker_does_not_manufacture_parent_without_evidence() {
    let (_root, cfg, api) = fixture().await;
    api.drop_reply_metadata().await;
    let current = incoming_message(1, 900, "да", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            sticker: Some(FileId("sticker-current".into())),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, 1).await,
        vec![(
            Some(100),
            "[стикер]".to_owned(),
            None,
            Some(900),
            None,
            FLAG_JUNK,
            1
        )]
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_stub_edit_records_confirmed_stub_parent_and_trigger() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(chat), MessageId(900), Some(55));
    progress.show("🔎 Ищу: «x»").await;
    let receipt = progress.receipt().await.expect("stub receipt");
    assert_eq!(
        receipt,
        rich_message::MessageReceipt {
            message_id: 100,
            reply_to: Some(900)
        }
    );
    api.clear().await;
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            ..Default::default()
        },
        Some(receipt),
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            "ответ".to_owned(),
            Some(900),
            Some(900),
            Some(55),
            0,
            1
        )]
    );
    let requests = api.snapshot().await;
    let edits: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
        .collect();
    assert_eq!(edits.len(), 1, "{requests:?}");
    assert_eq!(edits[0].fields["message_id"], json!(100));
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_stub_edit_without_returned_stub_parent_stores_null() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    api.drop_reply_metadata().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(chat), MessageId(900), Some(55));
    progress.show("🔎 Ищу: «x»").await;
    let receipt = progress.receipt().await.expect("stub receipt");
    assert_eq!(receipt.reply_to, None);
    api.clear().await;
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            ..Default::default()
        },
        Some(receipt),
    )
    .await;
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            "ответ".to_owned(),
            None,
            Some(900),
            Some(55),
            0,
            1
        )]
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_stub_edit_partial_multipart_records_prefix_and_stops_on_failure() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let current = incoming_message(chat, 900, "вопрос", Some(55));
    let receipt = rich_message::MessageReceipt {
        message_id: 100,
        reply_to: Some(900),
    };
    api.fail_send_message_after(1).await;
    let text = "а".repeat(17_000);
    let chunks = split_message(&text);
    assert!(chunks.len() > 2, "long reply must split");
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text,
            ..Default::default()
        },
        Some(receipt),
    )
    .await;
    let expected_prefix = format!("{}{}", chunks[0], chunks[1]);
    assert_eq!(
        assistant_rows(&cfg.database, chat).await,
        vec![(
            Some(100),
            expected_prefix,
            Some(900),
            Some(900),
            Some(55),
            0,
            1
        )]
    );
    let requests = api.snapshot().await;
    let edits: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
        .collect();
    assert_eq!(edits.len(), 1, "{requests:?}");
    let sends = text_requests(&requests);
    assert_eq!(sends.len(), 2, "{requests:?}");
    assert_eq!(
        sends[0].fields["text"].as_str(),
        Some(chunks[1].as_str()),
        "{requests:?}"
    );
    assert_eq!(
        sends[1].fields["text"].as_str(),
        Some(chunks[2].as_str()),
        "{requests:?}"
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_question_evidence_tracks_confirmed_text() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    let current = incoming_message(chat, 900, "проверь что-то", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а что именно проверять?".into(),
            ..Default::default()
        },
        None,
    )
    .await;
    let config = cfg.chat.as_ref().unwrap();
    let scope = chat_attention::BranchScope::from_message(&current);
    assert_eq!(
        config.branch_relation(scope, Some(UserId(1)), None).await,
        chat_attention::BranchRelation::SameClarification
    );
    let next = incoming_message(chat, 902, "эту", None);
    deliver_chat_reply(
        &api.bot,
        &next,
        &cfg,
        config,
        false,
        ChatReply {
            text: "ответ".into(),
            ..Default::default()
        },
        None,
    )
    .await;
    assert_eq!(
        config.branch_relation(scope, Some(UserId(1)), None).await,
        chat_attention::BranchRelation::Same
    );
    let initiative_chat = -1_002;
    let initiative_msg = incoming_message(initiative_chat, 900, "вопрос", None);
    deliver_chat_reply(
        &api.bot,
        &initiative_msg,
        &cfg,
        config,
        false,
        ChatReply {
            text: "а что именно проверять?".into(),
            initiative: true,
            started_at: Some(time::Instant::now()),
            ..Default::default()
        },
        None,
    )
    .await;
    let initiative_scope = chat_attention::BranchScope::from_message(&initiative_msg);
    assert_eq!(
        config
            .branch_relation(initiative_scope, Some(UserId(1)), None)
            .await,
        chat_attention::BranchRelation::Inactive
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_question_evidence_requires_the_delivered_text() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    api.fail_send_message_after(1).await;
    let current = incoming_message(chat, 900, "проверь", None);
    let text = format!("{}что именно проверить?", "а".repeat(17_000));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text,
            proposed_feature: true,
            ..Default::default()
        },
        None,
    )
    .await;
    let config = cfg.chat.as_ref().unwrap();
    let scope = chat_attention::BranchScope::from_message(&current);
    assert_eq!(
        config.branch_relation(scope, Some(UserId(1)), None).await,
        chat_attention::BranchRelation::Same
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn chat_delivery_failed_question_does_not_open_a_branch() {
    let (_root, cfg, api) = fixture().await;
    let chat = -1_001;
    api.fail_send_message_after(0).await;
    let current = incoming_message(chat, 900, "проверь", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а что именно проверить?".into(),
            ..Default::default()
        },
        None,
    )
    .await;
    let config = cfg.chat.as_ref().unwrap();
    let scope = chat_attention::BranchScope::from_message(&current);
    assert!(!config.followup_active(scope).await);
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn asks_question_ignores_trailing_closers_and_emoji_but_not_a_sentence() {
    for text in [
        "что именно?",
        "что именно?   ",
        "что именно?)",
        "что именно?]",
        "что именно?}",
        "что именно?»",
        "что именно?\"",
        "что именно?'",
        "что именно?”",
        "что именно? :)",
        "что именно?;)",
        "что именно? 😊",
        "что именно?👍",
    ] {
        assert!(chat_delivery::asks_question(text), "{text}");
    }
    for text in [
        "что именно? не надо.",
        "что именно? не надо",
        "что именно? Да)",
        "просто текст",
        "что? 😊 не надо",
    ] {
        assert!(!chat_delivery::asks_question(text), "{text}");
    }
}
