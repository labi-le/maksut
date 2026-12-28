use crate::feature_support::{FeatureApi, FeatureRequest};
use crate::test_support::*;
use crate::*;
use std::collections::HashSet;

/// Inserts one `chat_messages` row for reply-target tests and returns its id.
///
/// # Panics
///
/// Panics when the insert fails.
async fn insert_message(
    pool: &SqlitePool,
    chat_id: i64,
    role: &str,
    text: &str,
    message_id: Option<i32>,
    flags: i64,
    thread_id: Option<i32>,
) -> i64 {
    let author_id = if role == "assistant" { 0_i64 } else { 2_i64 };
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, ?, 'Участник', ?, ?, ?, ?, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(role)
    .bind(text)
    .bind(message_id.map(i64::from))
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
fn message(
    chat: i64,
    id: i32,
    sender: u64,
    name: &str,
    text: &str,
    thread_id: Option<i32>,
) -> Message {
    let mut payload = serde_json::json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": if chat < 0 { "supergroup" } else { "private" }},
        "from": {"id": sender, "is_bot": false, "first_name": name},
        "text": text,
    });
    if let Some(topic) = thread_id {
        payload["is_topic_message"] = serde_json::json!(true);
        payload["message_thread_id"] = serde_json::json!(topic);
    }
    serde_json::from_value(payload).unwrap()
}

fn tool_call(name: &str, arguments: Value) -> Value {
    let arguments_text = arguments.to_string();
    drop(arguments);
    serde_json::json!({
        "function": {"name": name, "arguments": arguments_text},
    })
}

fn text_response(text: &str) -> String {
    serde_json::json!({"choices": [{"message": {"role": "assistant", "content": text}}]})
        .to_string()
}

fn tool_response(name: &str, arguments: Value) -> String {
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

fn text_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.is_text_reply())
        .collect()
}

/// # Panics
///
/// Panics when fixture setup fails.
async fn delivery_fixture() -> (tempfile::TempDir, Arc<Settings>, FeatureApi) {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    settings.chat = Some(offline_chat());
    let cfg = Arc::new(settings);
    let api = FeatureApi::new().await;
    (root, cfg, api)
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[test]
fn shown_results_track_normal_and_selector_ids() {
    let mut ids = HashSet::new();
    reply_target::track_shown_results(
        r#"{"results":[{"message_id":11},{"message_id":"12"}],"recent":[{"message_id":13}]}"#,
        &mut ids,
    );
    reply_target::track_shown_results(
        r#"{"rows":[{"message_id":"21"}],"context_rows":[{"for_message_id":"21","message_id":"22"}],"media_results":[{"message_id":23}]}"#,
        &mut ids,
    );
    assert_eq!(ids, HashSet::from([11, 12, 13, 21, 22]));
    let mut unchanged = HashSet::new();
    reply_target::track_shown_results("chat_search: selector_timeout", &mut unchanged);
    assert!(unchanged.is_empty());
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn resolve_rejects_ineligible_rows_and_other_topics() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-1_001);
    let eligible = insert_message(&pool, chat.0, "user", "пятница", Some(501), 0, None).await;
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, eligible)
            .await
            .unwrap(),
        MessageId(501)
    );
    // Row ids and Telegram ids are deliberately different.
    assert_ne!(eligible, 501);

    let other_chat = insert_message(&pool, -1_002, "user", "чужой", Some(501), 0, None).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::NonForum,
            other_chat,
        )
        .await,
        Err(reply_target::TargetError::Unavailable)
    );
    let no_tg = insert_message(&pool, chat.0, "user", "без id", None, 0, None).await;
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, no_tg).await,
        Err(reply_target::TargetError::Unavailable)
    );
    for flags in [FLAG_FORGOTTEN, FLAG_SECRET, FLAG_JUNK, FLAG_IGNORED] {
        let flagged =
            insert_message(&pool, chat.0, "user", "скрытое", Some(502), flags, None).await;
        assert_eq!(
            reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, flagged,)
                .await,
            Err(reply_target::TargetError::Unavailable)
        );
    }
    let bot = insert_message(&pool, chat.0, "assistant", "ответ бота", Some(503), 0, None).await;
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, bot).await,
        Err(reply_target::TargetError::Unavailable)
    );
    let current = insert_message(&pool, chat.0, "user", "текущий", Some(900), 0, None).await;
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, current).await,
        Err(reply_target::TargetError::Unavailable)
    );

    let topic_ok = insert_message(&pool, chat.0, "user", "в теме", Some(504), 0, Some(55)).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::Forum(55),
            topic_ok,
        )
        .await
        .unwrap(),
        MessageId(504)
    );
    let other_topic = insert_message(
        &pool,
        chat.0,
        "user",
        "в другой теме",
        Some(505),
        0,
        Some(56),
    )
    .await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::Forum(55),
            other_topic,
        )
        .await,
        Err(reply_target::TargetError::WrongTopic)
    );
    let unknown_topic =
        insert_message(&pool, chat.0, "user", "тема неизвестна", Some(506), 0, None).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::Forum(55),
            unknown_topic,
        )
        .await,
        Err(reply_target::TargetError::WrongTopic)
    );
    let topic_from_general =
        insert_message(&pool, chat.0, "user", "в теме", Some(507), 0, Some(55)).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::NonForum,
            topic_from_general,
        )
        .await,
        Err(reply_target::TargetError::WrongTopic)
    );
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn select_tool_requires_shown_id_and_hidden_in_research_and_scheduled() {
    let (_dir, pool) = test_pool().await;
    let chat = offline_chat();
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        scheduled_run: false,
        chat: &chat,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: false,
        chat_id: ChatId(1),
        user_id: UserId(2),
        sender_name: "тестер",
        username: None,
        message_id: 900,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    };
    let row = insert_message(&pool, 1, "user", "пятница", Some(501), 0, None).await;

    let mut state = ToolState::new(false, false);
    let outside = run_tool_call(
        &tool_call(
            "select_reply_target",
            serde_json::json!({"message_id": row}),
        ),
        &ctx,
        &mut state,
    )
    .await;
    assert!(outside.contains("не показан"), "{outside}");
    assert_eq!(state.reply_target, None);

    let _: bool = state.shown_search_ids.insert(row);
    let selected = run_tool_call(
        &tool_call(
            "select_reply_target",
            serde_json::json!({"message_id": row}),
        ),
        &ctx,
        &mut state,
    )
    .await;
    assert!(selected.contains("цель ответа выбрана"), "{selected}");
    assert_eq!(state.reply_target, Some(row));

    let rejected =
        insert_message(&pool, 1, "user", "скрытое", Some(502), FLAG_FORGOTTEN, None).await;
    let _: bool = state.shown_search_ids.insert(rejected);
    let failed = run_tool_call(
        &tool_call(
            "select_reply_target",
            serde_json::json!({"message_id": rejected}),
        ),
        &ctx,
        &mut state,
    )
    .await;
    assert!(failed.contains("не удалось привязать"), "{failed}");
    assert_eq!(state.reply_target, None);

    let registry = ToolRegistry::builtin();
    assert_eq!(
        registry
            .find("select_reply_target", ToolMode::default())
            .map(|spec| spec.kind),
        Some(ToolKind::SelectReplyTarget)
    );
    let research = registry.payload_for_mode(ToolMode {
        owner: true,
        feature_tools: true,
        research_mode: true,
        ..ToolMode::default()
    });
    assert!(
        !research
            .and_then(|payload| payload.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .any(|tool| tool.pointer("/function/name")
                == Some(&serde_json::json!("select_reply_target")))
    );
    let scheduled = registry.payload_for_mode(ToolMode {
        owner: true,
        feature_tools: true,
        scheduled_run: true,
        ..ToolMode::default()
    });
    assert!(
        !scheduled
            .and_then(|payload| payload.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .any(|tool| tool.pointer("/function/name")
                == Some(&serde_json::json!("select_reply_target")))
    );

    let mut research_state = ToolState::new(false, false);
    research_state.research.used = true;
    let _: bool = research_state.shown_search_ids.insert(row);
    let denied_research = run_tool_call(
        &tool_call(
            "select_reply_target",
            serde_json::json!({"message_id": row}),
        ),
        &ctx,
        &mut research_state,
    )
    .await;
    assert!(
        denied_research.to_lowercase().contains("недоступен"),
        "{denied_research}"
    );

    let scheduled_ctx = ToolContext {
        scheduled_run: true,
        ..ctx
    };
    let mut scheduled_state = ToolState::new(false, false);
    let _: bool = scheduled_state.shown_search_ids.insert(row);
    let denied_scheduled = run_tool_call(
        &tool_call(
            "select_reply_target",
            serde_json::json!({"message_id": row}),
        ),
        &scheduled_ctx,
        &mut scheduled_state,
    )
    .await;
    assert!(
        denied_scheduled.to_lowercase().contains("недоступен"),
        "{denied_scheduled}"
    );
    assert_eq!(scheduled_state.reply_target, None);
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn inbound_topic_is_recorded_on_chat_messages() {
    let (_dir, pool) = test_pool().await;
    let inbound = message(-1_001, 900, 2, "Участник", "в теме", Some(55));
    record_message(&pool, user_record(&inbound, 2, "Участник", "в теме", 0))
        .await
        .unwrap();
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT thread_id FROM chat_messages WHERE chat_id = ? AND message_id = ?",
    )
    .bind(-1_001_i64)
    .bind(900_i64)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, Some(55));
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn forum_general_and_topic_keys_keep_unverifiable_rows_out() {
    let (_dir, pool) = test_pool().await;
    let forum: Message = serde_json::from_value(serde_json::json!({
        "message_id": 900_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": -100_9, "type": "supergroup", "is_forum": true},
        "from": {"id": 2, "is_bot": false, "first_name": "Участник"},
        "text": "в общем разделе",
    }))
    .unwrap();
    assert_eq!(
        reply_target::topic_key(&forum),
        reply_target::TopicKey::Forum(0)
    );
    assert_eq!(reply_target::message_thread_id(&forum), None);
    let chat = ChatId(-100_9);
    let old_unverifiable =
        insert_message(&pool, chat.0, "user", "старое", Some(501), 0, None).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::Forum(0),
            old_unverifiable,
        )
        .await,
        Err(reply_target::TargetError::WrongTopic)
    );
    let general = insert_message(&pool, chat.0, "user", "общий", Some(502), 0, Some(0)).await;
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::Forum(0), general,)
            .await
            .unwrap(),
        MessageId(502)
    );
    let topic = serde_json::from_value::<Message>(serde_json::json!({
        "message_id": 900_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": -100_9, "type": "supergroup", "is_forum": true},
        "from": {"id": 2, "is_bot": false, "first_name": "Участник"},
        "is_topic_message": true,
        "message_thread_id": 55,
        "text": "в теме",
    }))
    .unwrap();
    assert_eq!(
        reply_target::topic_key(&topic),
        reply_target::TopicKey::Forum(55)
    );
    assert_eq!(reply_target::message_thread_id(&topic), Some(55));
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn delivery_uses_old_telegram_id_for_short_rich_long_and_stub_turns() {
    for (length, expect_rich, expect_chunks, stub) in [
        (20_usize, false, false, false),
        (5000, true, false, false),
        (5000, true, false, true),
        (17_000, false, true, false),
        (20, false, false, true),
    ] {
        let (_root, cfg, api) = delivery_fixture().await;
        let row = insert_message(
            &cfg.database,
            1,
            "user",
            "старая реплика",
            Some(501),
            0,
            None,
        )
        .await;
        let current = message(1, 900, 1, "Owner", "вопрос", None);
        let text = "а".repeat(length);
        deliver_chat_reply(
            &api.bot,
            &current,
            &cfg,
            cfg.chat.as_ref().unwrap(),
            false,
            ChatReply {
                text,
                proposed_feature: expect_chunks,
                reply_target: Some(row),
                ..Default::default()
            },
            stub.then_some(rich_message::MessageReceipt::unconfirmed(MessageId(77))),
        )
        .await;
        let requests = api.snapshot().await;
        let replies = text_requests(&requests);
        assert!(!replies.is_empty(), "{requests:?}");
        if expect_rich {
            assert_eq!(replies.len(), 1, "{requests:?}");
            assert_eq!(replies[0].method, "sendrichmessage");
        }
        assert_eq!(
            replies[0]
                .fields
                .pointer("/reply_parameters/message_id")
                .and_then(Value::as_i64),
            Some(501),
            "must reply to old Telegram id, not current id or row id: {:?}",
            replies[0].fields
        );
        assert_ne!(
            replies[0]
                .fields
                .pointer("/reply_parameters/message_id")
                .and_then(Value::as_i64),
            Some(900)
        );
        assert_ne!(
            replies[0]
                .fields
                .pointer("/reply_parameters/message_id")
                .and_then(Value::as_i64),
            Some(row)
        );
        assert_ne!(
            replies[0]
                .fields
                .pointer("/reply_parameters/allow_sending_without_reply")
                .and_then(Value::as_bool),
            Some(true)
        );
        if expect_chunks {
            assert!(replies.len() > 1, "{requests:?}");
            assert!(
                replies[1]
                    .fields
                    .pointer("/reply_parameters")
                    .is_none_or(Value::is_null),
                "only the first chunk carries the reply anchor"
            );
        }
        if stub {
            assert!(
                requests
                    .iter()
                    .any(|request| request.method == "deletemessage"),
                "stub must be discarded instead of edited"
            );
            assert!(
                !requests
                    .iter()
                    .any(|request| request.method == "editmessagetext"),
                "stub editing would keep the old current-question anchor"
            );
        }
    }
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn edited_stub_chunks_and_error_reply_keep_forum_thread_id() {
    let (_root, cfg, api) = delivery_fixture().await;
    let current: Message = serde_json::from_value(serde_json::json!({
        "message_id": 900_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": -1_001_i64, "type": "supergroup", "is_forum": true},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Owner"},
        "is_topic_message": true,
        "message_thread_id": 55_i32,
        "text": "вопрос",
    }))
    .unwrap();
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а".repeat(17_000),
            proposed_feature: true,
            ..Default::default()
        },
        Some(rich_message::MessageReceipt::unconfirmed(MessageId(77))),
    )
    .await;
    let requests = api.snapshot().await;
    let chunks: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .collect();
    assert!(!chunks.is_empty(), "{requests:?}");
    for chunk in chunks {
        assert_eq!(
            chunk.fields["message_thread_id"],
            serde_json::json!(55),
            "{:?}",
            chunk.fields
        );
    }

    api.clear().await;
    send_turn_error_reply(&api.bot, &current, false, "timeout").await;
    let after = api.snapshot().await;
    let error = after
        .iter()
        .find(|request| request.method == "sendmessage")
        .expect("error sendMessage request");
    assert_eq!(error.fields["message_thread_id"], serde_json::json!(55));
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn ordinary_reply_without_target_keeps_current_anchor() {
    let (_root, cfg, api) = delivery_fixture().await;
    let current = message(1, 900, 1, "Owner", "вопрос", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "обычный ответ".into(),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .and_then(Value::as_bool),
        Some(true)
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn unavailable_target_falls_back_to_current_with_notice() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(
        &cfg.database,
        1,
        "user",
        "старая реплика",
        Some(501),
        0,
        None,
    )
    .await;
    // Forget the row after search/selection.
    let _updated: sqlx::sqlite::SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
            .bind(FLAG_FORGOTTEN)
            .bind(row)
            .execute(&cfg.database)
            .await
            .unwrap();
    let current = message(1, 900, 1, "Owner", "вопрос", None);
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
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    let text = replies[0].reply_text();
    assert!(text.contains("Не удалось привязать"), "{text}");
    assert!(text.contains("ответ"), "{text}");
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn missing_target_at_send_falls_back_once() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(
        &cfg.database,
        1,
        "user",
        "старая реплика",
        Some(501),
        0,
        None,
    )
    .await;
    api.reject_reply_target(501).await;
    let current = message(1, 900, 1, "Owner", "вопрос", None);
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
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 2, "{requests:?}");
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(501)
    );
    assert_eq!(
        replies[1]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    assert!(replies[1].reply_text().contains("Не удалось привязать"));
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn ambiguous_send_does_not_duplicate() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(
        &cfg.database,
        1,
        "user",
        "старая реплика",
        Some(501),
        0,
        None,
    )
    .await;
    api.fail_reply_target_ambiguously(501).await;
    let current = message(1, 900, 1, "Owner", "вопрос", None);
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
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(
        replies.len(),
        1,
        "ambiguous send must not duplicate: {requests:?}"
    );
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(501)
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn rich_missing_target_falls_back_to_current_with_notice() {
    let (_root, cfg, api) = delivery_fixture().await;
    let row = insert_message(
        &cfg.database,
        1,
        "user",
        "старая реплика",
        Some(501),
        0,
        None,
    )
    .await;
    api.reject_reply_target(501).await;
    let current = message(1, 900, 1, "Owner", "вопрос", None);
    deliver_chat_reply(
        &api.bot,
        &current,
        &cfg,
        cfg.chat.as_ref().unwrap(),
        false,
        ChatReply {
            text: "а".repeat(5000),
            reply_target: Some(row),
            ..Default::default()
        },
        None,
    )
    .await;
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 2, "{requests:?}");
    assert_eq!(replies[0].method, "sendrichmessage");
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(501)
    );
    assert_eq!(replies[1].method, "sendrichmessage");
    assert_eq!(
        replies[1]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    assert!(
        replies[1].fields["rich_message"]["html"]
            .as_str()
            .unwrap_or("")
            .contains("Не удалось привязать")
    );
}

#[cfg(unix)]
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn handler_replies_to_found_old_message_end_to_end() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    let group = ChatId(-100_555);
    set_group_enabled(&settings.database, group, true)
        .await
        .unwrap();
    let old_row = insert_message(
        &settings.database,
        group.0,
        "user",
        "Релиз переносим на пятницу",
        Some(501),
        0,
        None,
    )
    .await;
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "пятницу"})),
        tool_response(
            "select_reply_target",
            serde_json::json!({"message_id": old_row}),
        ),
        text_response("Пятницу предложил участник с репликой про перенос релиза."),
    ])
    .await;
    settings.chat = Some(ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "model".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    ));
    let cfg = Arc::new(settings);
    let api = FeatureApi::new().await;
    let current = message(
        group.0,
        900,
        3,
        "Oleg",
        "максут напомни, кто вчера предложил пятницу, и ответь прямо на то сообщение",
        None,
    );
    time::timeout(
        Duration::from_secs(10),
        Box::pin(handle_message(api.bot.clone(), current, Arc::clone(&cfg))),
    )
    .await
    .unwrap()
    .unwrap();
    let requests = api.snapshot().await;
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(501)
    );
    assert_ne!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(900)
    );
    assert_ne!(
        replies[0]
            .fields
            .pointer("/reply_parameters/message_id")
            .and_then(Value::as_i64),
        Some(old_row)
    );
    assert!(replies[0].reply_text().contains("Пятницу"));
    llm.task.abort();
}
