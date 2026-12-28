use crate::feature_support::{FeatureApi, FeatureReply};
use crate::test_support::*;
use crate::*;
use serde_json::json;
use tokio::io::AsyncWriteExt as _;

async fn fixture() -> (tempfile::TempDir, Arc<Settings>, FeatureApi) {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    (root, Arc::new(settings), FeatureApi::new().await)
}

async fn insert_user(
    pool: &SqlitePool,
    chat_id: i64,
    author_id: i64,
    message_id: i32,
    text: &str,
    thread_id: Option<i32>,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, ?, 'Участник', 'user', ?, ?, 0, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(text)
    .bind(i64::from(message_id))
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

async fn insert_media(pool: &SqlitePool, chat_id: i64, message_id: i64, key: &str) {
    media_store::insert_blob(
        pool,
        &media_store::BlobRecord {
            sha256: key,
            kind: "photo",
            bytes: 7,
            created_at: 20,
            mime: "image/jpeg",
        },
    )
    .await
    .unwrap();
    media_store::insert_binding(
        pool,
        &media_store::MediaBinding {
            chat_id,
            message_id,
            kind: "photo",
            file_unique_id: "u-42",
            file_id: "cached-file-42",
            storage_key: key,
        },
        20,
    )
    .await
    .unwrap();
}

fn incoming_message(chat: i64, id: i32, topic: Option<i32>) -> Message {
    let mut payload = json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": {
            "id": chat,
            "type": if chat < 0 { "supergroup" } else { "private" }
        },
        "from": {"id": 7_i64, "is_bot": false, "first_name": "Участник"},
        "text": "покажи",
    });
    if let Some(topic) = topic {
        payload["chat"]["is_forum"] = json!(true);
        payload["is_topic_message"] = json!(true);
        payload["message_thread_id"] = json!(topic);
    }
    serde_json::from_value(payload).unwrap()
}

async fn queue_media(state: &mut ToolState, ctx: &ToolContext<'_>) -> String {
    let call = json!({
        "function": {
            "name": "send_chat_media",
            "arguments": "{\"message_id\":42}"
        }
    });
    run_tool_call(&call, ctx, state).await
}

async fn select_target(state: &mut ToolState, ctx: &ToolContext<'_>, row_id: i64) -> String {
    let _: bool = state.shown_search_ids.insert(row_id);
    let arguments = format!("{{\"message_id\":{row_id}}}");
    let call = json!({
        "function": {
            "name": "select_reply_target",
            "arguments": arguments
        }
    });
    run_tool_call(&call, ctx, state).await
}

#[derive(Debug)]
struct AssistantRow {
    message_id: Option<i64>,
    text: String,
    reply_to: Option<i64>,
    trigger: Option<i64>,
    thread_id: Option<i64>,
    flags: i64,
}

async fn assistant_rows(pool: &SqlitePool, chat_id: i64) -> Vec<AssistantRow> {
    let rows: Vec<(
        Option<i64>,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
    )> = sqlx::query_as(
        "SELECT message_id, text, reply_to_message_id, trigger_message_id, thread_id, flags \
             FROM chat_messages WHERE chat_id = ? AND role = 'assistant' ORDER BY id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(
            |(message_id, text, reply_to, trigger, thread_id, flags)| AssistantRow {
                message_id,
                text,
                reply_to,
                trigger,
                thread_id,
                flags,
            },
        )
        .collect()
}

fn text_requests(
    requests: &[feature_support::FeatureRequest],
) -> Vec<&feature_support::FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.is_text_reply())
        .collect()
}

fn assert_media_queued(output: &str, archived_message_id: i32, key: &str) {
    assert!(output.contains("подготовлено"), "{output}");
    assert!(output.contains("медиа ещё не доставлено в чат"), "{output}");
    assert!(
        output.contains(&format!("message_id={archived_message_id}")),
        "{output}"
    );
    assert!(output.contains(key), "{output}");
    assert!(!output.contains("отправлено"), "{output}");
}

fn is_archive_delivery_row(row: &AssistantRow, archived_message_id: i32) -> bool {
    row.text.starts_with("[отправил ")
        && row
            .text
            .contains(&format!("из архива (message_id={archived_message_id}"))
}

fn assert_no_archive_delivery(rows: &[AssistantRow], archived_message_id: i32) {
    assert!(
        rows.iter()
            .all(|row| !is_archive_delivery_row(row, archived_message_id)),
        "blocked media must not create a delivery row: {rows:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn archived_media_queued_before_selection_uses_selected_target() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "11".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", Some(55)).await;
    insert_media(pool, chat, 42, &key).await;
    let target = insert_user(pool, chat, 2, 501, "старая реплика", Some(55)).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", Some(55)).await;
    api.echo_reply_parents().await;
    api.reject_next(FeatureReply::reject("unexpected media dispatch"))
        .await;

    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    let queued = queue_media(&mut state, &ctx).await;
    assert_media_queued(&queued, 42, &key);
    assert_eq!(state.pending_media.len(), 1);
    assert!(
        api.snapshot().await.is_empty(),
        "media must wait for the final reply anchor"
    );
    api.state.lock().await.replies.clear();
    assert!(
        assistant_rows(pool, chat).await.is_empty(),
        "queued media must not create a delivery row before the final send"
    );
    let selected = select_target(&mut state, &ctx, target).await;
    assert!(selected.contains("цель ответа выбрана"), "{selected}");
    assert_eq!(state.reply_target, Some(target));
    assert!(!state.reply_target_failed);

    let current = incoming_message(chat, 900, Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: state.reply_target,
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;

    let requests = api.snapshot().await;
    let media_index = requests
        .iter()
        .position(|request| request.method == "sendphoto")
        .unwrap_or_else(|| panic!("queued photo missing: {requests:?}"));
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    let media_pos = media_index;
    let text_pos = requests
        .iter()
        .position(|request| request.is_text_reply())
        .unwrap();
    assert!(media_pos < text_pos, "media keeps the old pre-text order");
    let photo = &requests[media_pos];
    assert_eq!(photo.fields["photo"], json!("cached-file-42"));
    assert_eq!(
        photo.fields.pointer("/reply_parameters/message_id"),
        Some(&json!(501_i64))
    );
    assert_ne!(
        photo
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true),
        "selected target must be strict"
    );
    assert_eq!(photo.fields["message_thread_id"], json!(55_i64));
    assert!(
        text[0].reply_text().contains("ответ"),
        "{}",
        text[0].reply_text()
    );
    assert_eq!(
        text[0].fields.pointer("/reply_parameters/message_id"),
        Some(&json!(501_i64))
    );

    let rows = assistant_rows(pool, chat).await;
    let media_row = rows
        .iter()
        .find(|row| is_archive_delivery_row(row, 42))
        .unwrap_or_else(|| panic!("missing media assistant row: {rows:?}"));
    assert!(media_row.message_id.is_some());
    assert_eq!(media_row.reply_to, Some(501));
    assert_eq!(media_row.trigger, Some(900));
    assert_eq!(media_row.thread_id, Some(55));
    assert_eq!(media_row.flags, 0);
    let text_row = rows
        .iter()
        .find(|row| row.text == "ответ")
        .unwrap_or_else(|| panic!("missing text assistant row: {rows:?}"));
    assert_eq!(text_row.reply_to, Some(501));
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, Some(55));

    assert!(
        media_store::lookup_binding(pool, chat, Some(42), None)
            .await
            .unwrap()
            .is_some(),
        "successful delivery must keep archived media evidence"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn archived_media_forgotten_selected_target_is_blocked() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "22".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", Some(55)).await;
    insert_media(pool, chat, 42, &key).await;
    let target = insert_user(pool, chat, 2, 501, "старая реплика", Some(55)).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", Some(55)).await;
    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    let queued = queue_media(&mut state, &ctx).await;
    assert_media_queued(&queued, 42, &key);
    drop(select_target(&mut state, &ctx, target).await);
    assert_eq!(state.reply_target, Some(target));
    let _: sqlx::sqlite::SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE chat_id = ? AND id = ?")
            .bind(FLAG_FORGOTTEN)
            .bind(chat)
            .bind(target)
            .execute(pool)
            .await
            .unwrap();
    api.echo_reply_parents().await;

    let current = incoming_message(chat, 900, Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            reply_target: state.reply_target,
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;

    let requests = api.snapshot().await;
    assert!(
        requests.iter().all(|request| request.method != "sendphoto"),
        "stale target must block media: {requests:?}"
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(
        text[0]
            .reply_text()
            .contains("Медиа из архива не доставлено в чат.")
    );
    assert!(text[0].reply_text().contains("Не удалось привязать ответ"));
    assert_eq!(
        text[0].fields.pointer("/reply_parameters/message_id"),
        Some(&json!(900_i64))
    );
    let rows = assistant_rows(pool, chat).await;
    assert_no_archive_delivery(&rows, 42);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("Медиа из архива не доставлено в чат."))
        .unwrap_or_else(|| panic!("missing fallback text row: {rows:?}"));
    assert_eq!(text_row.reply_to, Some(900));
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, Some(55));
    assert_eq!(text_row.flags, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn archived_media_wrong_topic_target_is_blocked() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "33".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", Some(55)).await;
    insert_media(pool, chat, 42, &key).await;
    let target = insert_user(pool, chat, 2, 501, "старая реплика", Some(66)).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", Some(55)).await;
    api.echo_reply_parents().await;
    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    let queued = queue_media(&mut state, &ctx).await;
    assert_media_queued(&queued, 42, &key);
    let current = incoming_message(chat, 900, Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            reply_target: Some(target),
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    assert!(
        requests.iter().all(|request| request.method != "sendphoto"),
        "wrong-topic target must block media: {requests:?}"
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(
        text[0]
            .reply_text()
            .contains("Медиа из архива не доставлено в чат.")
    );
    assert!(text[0].reply_text().contains("Не удалось привязать ответ"));
    assert_eq!(text[0].fields["message_thread_id"], json!(55_i64));
    let rows = assistant_rows(pool, chat).await;
    assert_no_archive_delivery(&rows, 42);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("Медиа из архива не доставлено в чат."))
        .unwrap_or_else(|| panic!("missing fallback text row: {rows:?}"));
    assert_eq!(text_row.reply_to, Some(900));
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, Some(55));
    assert_eq!(text_row.flags, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn archived_media_stale_forgotten_binding_is_not_sent() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "44".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", None).await;
    insert_media(pool, chat, 42, &key).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", None).await;
    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    let queued = queue_media(&mut state, &ctx).await;
    assert_media_queued(&queued, 42, &key);
    let _: sqlx::sqlite::SqliteQueryResult = sqlx::query(
        "UPDATE chat_messages SET flags = flags | ? WHERE chat_id = ? AND message_id = 42",
    )
    .bind(FLAG_FORGOTTEN)
    .bind(chat)
    .execute(pool)
    .await
    .unwrap();
    api.echo_reply_parents().await;
    let current = incoming_message(chat, 900, None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    assert!(
        requests.iter().all(|request| request.method != "sendphoto"),
        "forgotten binding must not send media: {requests:?}"
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(
        text[0]
            .reply_text()
            .contains("Медиа из архива не доставлено в чат."),
        "{}",
        text[0].reply_text()
    );
    let rows = assistant_rows(pool, chat).await;
    assert_no_archive_delivery(&rows, 42);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("Медиа из архива не доставлено в чат."))
        .unwrap_or_else(|| panic!("missing fallback text row: {rows:?}"));
    assert_eq!(text_row.reply_to, Some(900));
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, None);
    assert_eq!(text_row.flags, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_selection_blocks_queued_media_and_keeps_text() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "77".repeat(32);
    insert_media(pool, chat, 42, &key).await;
    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    let queued = queue_media(&mut state, &ctx).await;
    assert_media_queued(&queued, 42, &key);
    api.echo_reply_parents().await;
    let current = incoming_message(chat, 900, None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target_rejection: chat_turn::ReplyTargetRejection::Rejected,
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    assert!(
        requests.iter().all(|request| request.method != "sendphoto"),
        "rejected selection must block queued media: {requests:?}"
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(
        text[0]
            .reply_text()
            .contains("Медиа из архива не доставлено в чат.")
    );
    assert!(text[0].reply_text().contains("ответ"));
    assert_eq!(
        text[0].fields.pointer("/reply_parameters/message_id"),
        Some(&json!(900_i64))
    );
    let rows = assistant_rows(pool, chat).await;
    assert_no_archive_delivery(&rows, 42);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("ответ"))
        .unwrap_or_else(|| panic!("missing text row: {rows:?}"));
    assert!(
        text_row
            .text
            .contains("Медиа из архива не доставлено в чат.")
    );
    assert_eq!(text_row.reply_to, Some(900));
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, None);
    assert_eq!(text_row.flags, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn selected_target_revalidated_after_media_before_text() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    let cfg = Arc::new(settings);
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "66".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", Some(55)).await;
    insert_media(pool, chat, 42, &key).await;
    let target = insert_user(pool, chat, 2, 501, "старая реплика", Some(55)).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", Some(55)).await;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let bot = Bot::new("123:dialogue-action-token").set_api_url(url);
    let records = Arc::new(std::sync::Mutex::new(Vec::new()));
    let server_records = Arc::clone(&records);
    let server_pool = pool.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = feature_support::feature_read_request(&mut stream).await;
            let photo = request.method == "sendphoto";
            server_records.lock().unwrap().push(request);
            if photo {
                let _: sqlx::sqlite::SqliteQueryResult = sqlx::query(
                    "UPDATE chat_messages SET flags = flags | ? WHERE chat_id = ? AND id = ?",
                )
                .bind(FLAG_FORGOTTEN)
                .bind(chat)
                .bind(target)
                .execute(&server_pool)
                .await
                .unwrap();
            }
            let result = feature_support::feature_message(
                chat,
                if photo { 1 } else { 2 },
                photo.then_some("photo"),
                "cached-file-42",
            );
            let body = json!({"ok": true, "result": result}).to_string();
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
        }
    });

    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    drop(queue_media(&mut state, &ctx).await);
    drop(select_target(&mut state, &ctx, target).await);
    let current = incoming_message(chat, 900, Some(55));
    deliver_chat_reply(
        &bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: state.reply_target,
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;
    server.abort();
    let requests = records.lock().unwrap().clone();
    let photo = requests
        .iter()
        .find(|request| request.method == "sendphoto")
        .expect("archived media must be sent");
    assert_eq!(
        photo.fields.pointer("/reply_parameters/message_id"),
        Some(&json!(501_i64))
    );
    assert_ne!(
        photo
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true)
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(text[0].reply_text().contains("Не удалось привязать ответ"));
    assert!(text[0].reply_text().contains("ответ"));
    assert_eq!(
        text[0].fields.pointer("/reply_parameters/message_id"),
        Some(&json!(900_i64)),
        "text must fall back to current after the selected target is invalidated"
    );
    assert_eq!(
        text[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true)
    );
    let rows = assistant_rows(pool, chat).await;
    let media_row = rows
        .iter()
        .find(|row| is_archive_delivery_row(row, 42))
        .unwrap_or_else(|| panic!("missing media delivery row: {rows:?}"));
    assert_eq!(media_row.reply_to, None);
    assert_eq!(media_row.trigger, Some(900));
    assert_eq!(media_row.thread_id, Some(55));
    assert_eq!(media_row.flags, 0);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("ответ"))
        .unwrap_or_else(|| panic!("missing fallback text row: {rows:?}"));
    assert_eq!(text_row.reply_to, None);
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, Some(55));
    assert_eq!(text_row.flags, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn archived_media_target_missing_at_telegram_fails_closed() {
    let (_root, cfg, api) = fixture().await;
    let pool = &cfg.database;
    let chat = -1_001_i64;
    let key = "55".repeat(32);
    let _ = insert_user(pool, chat, 7, 42, "фото", Some(55)).await;
    insert_media(pool, chat, 42, &key).await;
    let target = insert_user(pool, chat, 2, 501, "старая реплика", Some(55)).await;
    let _ = insert_user(pool, chat, 7, 900, "покажи", Some(55)).await;
    let chat_cfg = cfg.chat.as_ref().unwrap();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        chat: chat_cfg,
        pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(chat),
        user_id: UserId(7),
        sender_name: "Участник",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: Some(&api.bot),
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
        scheduled_run: false,
    };
    let mut state = ToolState::new(false, false);
    state.lookup_acked = true;
    drop(queue_media(&mut state, &ctx).await);
    drop(select_target(&mut state, &ctx, target).await);
    api.reject_next(FeatureReply::reject(
        "Bad Request: message to be replied not found",
    ))
    .await;
    let current = incoming_message(chat, 900, Some(55));
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        chat_cfg,
        false,
        ChatReply {
            text: "ответ".into(),
            reply_target: state.reply_target,
            pending_media: std::mem::take(&mut state.pending_media),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    let photos: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "sendphoto")
        .collect();
    assert_eq!(
        photos.len(),
        1,
        "missing target must not be retried: {requests:?}"
    );
    assert_eq!(
        photos[0].fields.pointer("/reply_parameters/message_id"),
        Some(&json!(501_i64))
    );
    assert_ne!(
        photos[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true)
    );
    let text = text_requests(&requests);
    assert_eq!(text.len(), 1, "{requests:?}");
    assert!(text[0].reply_text().contains("ответ"));
    assert!(
        text[0]
            .reply_text()
            .contains("Медиа из архива не доставлено в чат.")
    );
    let rows = assistant_rows(pool, chat).await;
    assert_no_archive_delivery(&rows, 42);
    let text_row = rows
        .iter()
        .find(|row| row.text.contains("ответ"))
        .unwrap_or_else(|| panic!("missing text row: {rows:?}"));
    assert!(
        text_row
            .text
            .contains("Медиа из архива не доставлено в чат.")
    );
    assert_eq!(text_row.reply_to, None);
    assert_eq!(text_row.trigger, Some(900));
    assert_eq!(text_row.thread_id, Some(55));
    assert_eq!(text_row.flags, 0);
}
