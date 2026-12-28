use super::*;
use crate::feature_support::{FeatureApi, FeatureReply, FeatureRequest};

/// # Panics
///
/// Panics when the synthetic message is not valid JSON for `Message`.
fn reply_message(chat: i64, id: i32, text: &str, topic: Option<i32>) -> Message {
    let mut payload = serde_json::json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": if chat < 0 { "supergroup" } else { "private" }},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "text": text,
    });
    if let Some(topic) = topic {
        payload["chat"]["is_forum"] = serde_json::json!(true);
        payload["is_topic_message"] = serde_json::json!(true);
        payload["message_thread_id"] = serde_json::json!(topic);
    }
    serde_json::from_value(payload).unwrap()
}

/// # Panics
///
/// Panics when the fixture cannot be created.
async fn delivery_fixture() -> (tempfile::TempDir, Arc<Settings>, FeatureApi) {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    (root, Arc::new(settings), FeatureApi::new().await)
}

fn text_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.is_text_reply())
        .collect()
}

fn sticker_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.method == "sendsticker")
        .collect()
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn sticker_target_is_strict_and_keeps_topic_while_discarding_stub() {
    let (_root, cfg, api) = delivery_fixture().await;
    let chat = -100_9;
    let row = insert_message(&cfg.database, chat, "старая реплика", Some(501), Some(55)).await;
    let current = reply_message(chat, 900, "ответь стикером", Some(55));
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
        Some(rich_message::MessageReceipt::unconfirmed(MessageId(77))),
    )
    .await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(501)
    );
    assert!(
        stickers[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .is_none()
    );
    assert_eq!(
        stickers[0].fields["message_thread_id"],
        serde_json::json!(55)
    );
    assert_eq!(stickers[0].fields["disable_notification"], true);
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    assert!(
        requests
            .iter()
            .any(|request| request.method == "deletemessage"),
        "stub must be discarded instead of edited: {requests:?}"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.method == "editmessagetext"),
        "{requests:?}"
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn unavailable_target_never_sends_sticker_and_edits_stub_to_notice() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(&cfg.database, 1, "старая реплика", Some(501), None).await;
    let _updated: sqlx::sqlite::SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
            .bind(FLAG_FORGOTTEN)
            .bind(row)
            .execute(&cfg.database)
            .await
            .unwrap();
    let current = reply_message(1, 900, "ответь стикером", None);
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
        Some(rich_message::MessageReceipt::unconfirmed(MessageId(77))),
    )
    .await;
    let requests = api.snapshot().await;
    assert!(sticker_requests(&requests).is_empty(), "{requests:?}");
    let edits: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "editmessagetext")
        .collect();
    assert_eq!(edits.len(), 1, "{requests:?}");
    assert!(
        edits[0].reply_text().contains("Не удалось привязать"),
        "{:?}",
        edits[0].fields
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    let incidents: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, detail FROM chat_incidents WHERE chat_id = 1")
            .fetch_all(&cfg.database)
            .await
            .unwrap();
    assert_eq!(
        incidents,
        [(
            "sticker_nothing_delivered".to_owned(),
            "target_unavailable".to_owned()
        )]
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn missing_target_at_sticker_send_does_not_misdirect_or_duplicate() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(&cfg.database, 1, "старая реплика", Some(501), None).await;
    api.fail_sticker_next(FeatureReply::reject(
        "Bad Request: message to be replied not found",
    ))
    .await;
    let current = reply_message(1, 900, "ответь стикером", None);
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
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(501)
    );
    assert!(
        stickers[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .is_none()
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    let assistants: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages WHERE chat_id = 1 AND role = 'assistant'",
    )
    .fetch_one(&cfg.database)
    .await
    .unwrap();
    assert_eq!(assistants, 0);
    let incidents: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, detail FROM chat_incidents WHERE chat_id = 1")
            .fetch_all(&cfg.database)
            .await
            .unwrap();
    assert_eq!(
        incidents,
        [(
            "sticker_nothing_delivered".to_owned(),
            "rejected".to_owned()
        )]
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn missing_target_at_send_falls_back_text_without_misdirecting_sticker() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(&cfg.database, 1, "старая реплика", Some(501), None).await;
    api.reject_reply_target(501).await;
    api.fail_sticker_next(FeatureReply::reject(
        "Bad Request: message to be replied not found",
    ))
    .await;
    let current = reply_message(1, 900, "ответь стикером и текстом", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "ответ".into(),
            sticker: Some(FileId("sticker-target".into())),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(501)
    );
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 2, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(501)
    );
    assert_eq!(
        replies[1].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    assert!(replies[1].reply_text().contains("Не удалось привязать"));
    assert!(replies[1].reply_text().contains("ответ"));
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn ordinary_sticker_without_target_stays_on_current_message() {
    let (_root, cfg, api) = delivery_fixture().await;
    let current = reply_message(1, 900, "да", None);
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
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    assert_eq!(
        stickers[0].fields["reply_parameters"]["allow_sending_without_reply"],
        serde_json::json!(true)
    );
    assert_eq!(stickers[0].fields["disable_notification"], true);
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
}

/// # Panics
///
/// Panics when the insert fails.
async fn seed_dialog_row(
    pool: &SqlitePool,
    chat_id: i64,
    author_id: i64,
    author_name: &str,
    text: &str,
    message_id: i32,
    flags: i64,
    thread_id: Option<i32>,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, ?, ?, 'user', ?, ?, ?, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(text)
    .bind(i64::from(message_id))
    .bind(flags)
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// # Panics
///
/// Panics when the synthetic Telegram message is not valid JSON for `Message`.
fn native_message(
    chat: i64,
    id: i32,
    sender: u64,
    text: &str,
    topic: Option<i32>,
    reply: Option<(i32, u64, bool, &str, Option<i32>)>,
) -> Message {
    let chat_json =
        serde_json::json!({"id": chat, "type": if chat < 0 { "supergroup" } else { "private" }});
    let mut payload = serde_json::json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": chat_json,
        "from": {"id": sender, "is_bot": false, "first_name": "Пользователь"},
        "text": text,
    });
    if let Some(topic_id) = topic {
        payload["chat"]["is_forum"] = serde_json::json!(true);
        payload["is_topic_message"] = serde_json::json!(true);
        payload["message_thread_id"] = serde_json::json!(topic_id);
    }
    if let Some((reply_id, reply_author, reply_bot, reply_text, reply_topic)) = reply {
        let mut nested = serde_json::json!({
            "message_id": reply_id,
            "date": 1_700_000_000_i64,
            "chat": chat_json,
            "from": {"id": reply_author, "is_bot": reply_bot, "first_name": "Другой"},
            "text": reply_text,
        });
        if let Some(topic_id) = reply_topic {
            nested["chat"]["is_forum"] = serde_json::json!(true);
            nested["is_topic_message"] = serde_json::json!(true);
            nested["message_thread_id"] = serde_json::json!(topic_id);
        }
        payload["reply_to_message"] = nested;
    }
    serde_json::from_value(payload).unwrap()
}

/// # Panics
///
/// Panics when the fixture cannot be created.
async fn chat_host() -> (tempfile::TempDir, Settings, FeatureApi, ChatId) {
    let root = tempfile::tempdir().unwrap();
    let settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    let chat = ChatId(-100_777);
    set_group_enabled(&settings.database, chat, true)
        .await
        .unwrap();
    (root, settings, FeatureApi::new().await, chat)
}

/// # Panics
///
/// Panics when the loopback URL or test catalog cannot be built.
fn configure_chat(settings: &mut Settings, url: &Url, entries: &[(&str, &str, &str, &str, &str)]) {
    settings.chat = Some(ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    ));
    settings.sticker_catalog = Arc::new(RwLock::new(StickerCatalog::for_tests(entries)));
}

async fn dispatch_chat(api: &FeatureApi, cfg: &Arc<Settings>, message: Message) {
    time::timeout(
        Duration::from_secs(5),
        Box::pin(handle_message(api.bot.clone(), message, Arc::clone(cfg))),
    )
    .await
    .expect("chat handler stalled")
    .unwrap();
}

async fn native_result(
    pool: &SqlitePool,
    chat: i64,
    sender: UserId,
    reply: (i32, u64, bool, &str),
) -> Option<Result<i64, reply_target::TargetError>> {
    let message = native_message(
        chat,
        900,
        sender.0,
        "ответь ему стикером",
        None,
        Some((reply.0, reply.1, reply.2, reply.3, None)),
    );
    reply_target::native_reply_target(pool, &message, sender, false).await
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn native_reply_target_accepts_valid_quoted_human() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-100_777);
    let sender = UserId(22);
    let no_reply = native_message(chat.0, 900, 22, "ответь ему стикером", None, None);
    assert_eq!(
        reply_target::native_reply_target(&pool, &no_reply, sender, false).await,
        None
    );
    let valid_row = seed_dialog_row(&pool, chat.0, 33, "Другой", "старое", 995_771, 0, None).await;
    let message = native_message(
        chat.0,
        900,
        22,
        "ответь ему стикером",
        None,
        Some((995_771, 33, false, "старое", None)),
    );
    assert_eq!(
        reply_target::native_reply_target(&pool, &message, sender, false).await,
        Some(Ok(valid_row))
    );
    assert_eq!(
        reply_target::native_reply_target(&pool, &message, sender, true).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    let topic_row = seed_dialog_row(
        &pool,
        chat.0,
        33,
        "Другой",
        "та же тема",
        995_776,
        0,
        Some(55),
    )
    .await;
    let same_topic = native_message(
        chat.0,
        900,
        22,
        "ответь ему стикером",
        Some(55),
        Some((995_776, 33, false, "та же тема", Some(55))),
    );
    assert_eq!(
        reply_target::native_reply_target(&pool, &same_topic, sender, false).await,
        Some(Ok(topic_row))
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn native_reply_target_fails_closed_on_invalid_rows() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-100_777);
    let sender = UserId(22);
    assert_eq!(
        native_result(&pool, chat.0, sender, (995_771, 22, false, "своё")).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    assert_eq!(
        native_result(&pool, chat.0, sender, (995_771, 33, true, "бот")).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    let _flagged = seed_dialog_row(
        &pool,
        chat.0,
        33,
        "Другой",
        "скрытое",
        995_772,
        FLAG_FORGOTTEN,
        None,
    )
    .await;
    assert_eq!(
        native_result(&pool, chat.0, sender, (995_772, 33, false, "скрытое")).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    let _first = seed_dialog_row(&pool, chat.0, 33, "Другой", "дубль", 995_773, 0, None).await;
    let _second = seed_dialog_row(&pool, chat.0, 33, "Другой", "дубль", 995_773, 0, None).await;
    assert_eq!(
        native_result(&pool, chat.0, sender, (995_773, 33, false, "дубль")).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    assert_eq!(
        native_result(&pool, chat.0, sender, (995_774, 33, false, "нет")).await,
        Some(Err(reply_target::TargetError::Unavailable))
    );
    let _wrong_topic = seed_dialog_row(
        &pool,
        chat.0,
        33,
        "Другой",
        "другая тема",
        995_775,
        0,
        Some(56),
    )
    .await;
    let wrong_topic = native_message(
        chat.0,
        900,
        22,
        "ответь ему стикером",
        Some(55),
        Some((995_775, 33, false, "другая тема", Some(55))),
    );
    assert_eq!(
        reply_target::native_reply_target(&pool, &wrong_topic, sender, false).await,
        Some(Err(reply_target::TargetError::WrongTopic))
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn explicit_reply_to_human_targets_sticker_without_history_search() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _row = seed_dialog_row(
        &settings.database,
        chat.0,
        33,
        "Другой",
        "старое сообщение",
        995_771,
        0,
        None,
    )
    .await;
    let llm = mock_server(vec![
        tool_response("find_stickers", serde_json::json!({"query": "иди нахуй"})),
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
    ])
    .await;
    configure_chat(
        &mut settings,
        &llm.url,
        &[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")],
    );
    let cfg = Arc::new(settings);
    let message = native_message(
        chat.0,
        900,
        22,
        "Максут, ответь ему стикером без текста",
        None,
        Some((995_771, 33, false, "старое сообщение", None)),
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(995_771)
    );
    assert!(
        stickers[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .is_none()
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    assert_eq!(llm.requests.lock().unwrap().len(), 2);
    llm.task.abort();
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn unavailable_native_reply_target_fails_closed_without_sticker() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let llm = mock_server(vec![
        tool_response("find_stickers", serde_json::json!({"query": "иди нахуй"})),
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("готово"),
    ])
    .await;
    configure_chat(
        &mut settings,
        &llm.url,
        &[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")],
    );
    let cfg = Arc::new(settings);
    let message = native_message(
        chat.0,
        900,
        22,
        "Максут, ответь ему стикером без текста",
        None,
        Some((995_771, 33, false, "старое сообщение", None)),
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    assert!(sticker_requests(&requests).is_empty(), "{requests:?}");
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    let text = replies[0].reply_text();
    assert!(text.contains("Не удалось привязать"), "{text}");
    assert!(!text.contains("готово"), "{text}");
    llm.task.abort();
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn bare_sticker_ignores_reselected_historical_target() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _quoted = seed_dialog_row(
        &settings.database,
        chat.0,
        33,
        "Другой",
        "чужое сообщение",
        995_771,
        0,
        None,
    )
    .await;
    let target_row = seed_dialog_row(
        &settings.database,
        chat.0,
        44,
        "Третий",
        "покажи ишью",
        995_772,
        0,
        None,
    )
    .await;
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "покажи ишью"})),
        tool_response(
            "select_reply_target",
            serde_json::json!({"message_id": target_row}),
        ),
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
    ])
    .await;
    configure_chat(
        &mut settings,
        &llm.url,
        &[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")],
    );
    let cfg = Arc::new(settings);
    let message = native_message(
        chat.0,
        900,
        22,
        "Максут, просто стикер",
        None,
        Some((995_771, 33, false, "чужое сообщение", None)),
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    assert_eq!(
        stickers[0].fields["reply_parameters"]["allow_sending_without_reply"],
        serde_json::json!(true)
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    let llm_requests = llm.requests.lock().unwrap();
    assert_eq!(llm_requests.len(), 3);
    let bodies: Vec<Value> = llm_requests.iter().map(|raw| body_of(raw)).collect();
    assert!(
        bodies[1].to_string().contains(&target_row.to_string()),
        "chat_search result must expose the reselected row: {:?}",
        bodies[1]
    );
    drop(llm_requests);
    llm.task.abort();
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn historical_selection_wins_over_native_reply_target() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _quoted = seed_dialog_row(
        &settings.database,
        chat.0,
        33,
        "Другой",
        "старое сообщение",
        995_771,
        0,
        None,
    )
    .await;
    let target_row = seed_dialog_row(
        &settings.database,
        chat.0,
        44,
        "Третий",
        "покажи старую ишью",
        995_772,
        0,
        None,
    )
    .await;
    let llm = mock_server(vec![
        tool_response(
            "chat_search",
            serde_json::json!({"query": "покажи старую ишью"}),
        ),
        tool_response(
            "select_reply_target",
            serde_json::json!({"message_id": target_row}),
        ),
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
    ])
    .await;
    configure_chat(
        &mut settings,
        &llm.url,
        &[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")],
    );
    let cfg = Arc::new(settings);
    let message = native_message(
        chat.0,
        900,
        22,
        "Максут, найди его сообщение и ответь стикером",
        None,
        Some((995_771, 33, false, "старое сообщение", None)),
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(995_772)
    );
    assert!(
        stickers[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .is_none()
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    llm.task.abort();
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn mixed_sticker_and_explanation_stays_unchanged() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _quoted = seed_dialog_row(
        &settings.database,
        chat.0,
        33,
        "Другой",
        "старое сообщение",
        995_771,
        0,
        None,
    )
    .await;
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("Колобок повесился"),
    ])
    .await;
    configure_chat(
        &mut settings,
        &llm.url,
        &[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")],
    );
    let cfg = Arc::new(settings);
    let message = native_message(
        chat.0,
        900,
        22,
        "Максут, скинь стикер и расскажи анекдот",
        None,
        Some((995_771, 33, false, "старое сообщение", None)),
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert!(replies[0].reply_text().contains("Колобок"), "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    llm.task.abort();
}
