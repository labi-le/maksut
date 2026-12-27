use crate::test_support::*;
use crate::*;
use std::collections::HashSet;

/// # Panics
///
/// Panics when the insert fails.
async fn insert_message(
    pool: &SqlitePool,
    chat_id: i64,
    text: &str,
    message_id: Option<i32>,
    thread_id: Option<i32>,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, 2, 'Участник', 'user', ?, ?, 0, 1_700_000_000, NULL, ?)",
    )
    .bind(chat_id)
    .bind(text)
    .bind(message_id.map(i64::from))
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn media_and_context_parent_ids_are_not_tracked_results() {
    let mut ids = HashSet::new();
    reply_target::track_shown_results(
        r#"{"results":[{"message_id":11}],"rows":[{"message_id":"20"}],"context_rows":[{"for_message_id":"21","message_id":"22"}],"media_results":[{"message_id":23}]}"#,
        &mut ids,
    );
    assert_eq!(ids, HashSet::from([11, 20, 22]));
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn topic_message_without_thread_id_fails_closed() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-100_9);
    let topic: Message = serde_json::from_value(serde_json::json!({
        "message_id": 900_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": -100_9_i64, "type": "supergroup", "is_forum": true},
        "from": {"id": 2_i64, "is_bot": false, "first_name": "Участник"},
        "is_topic_message": true,
        "text": "вопрос",
    }))
    .unwrap();
    let key = reply_target::topic_key(&topic);
    assert_eq!(key, reply_target::TopicKey::Unverifiable);
    assert_ne!(key, reply_target::TopicKey::Forum(0));
    assert_ne!(key, reply_target::TopicKey::NonForum);
    assert_eq!(key.stored(), Some(-1));

    let record = user_record(&topic, 2, "Участник", "вопрос", 0);
    record_message(&pool, record).await.unwrap();
    assert_eq!(
        reply_target::current_topic(&pool, chat, 900).await,
        reply_target::TopicKey::Unverifiable
    );

    for (message_id, thread_id) in [(501, Some(0)), (502, Some(55)), (503, None)] {
        let row = insert_message(&pool, chat.0, "старое", Some(message_id), thread_id).await;
        assert_eq!(
            reply_target::resolve(&pool, chat, 900, key, row).await,
            Err(reply_target::TargetError::WrongTopic)
        );
    }
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn resolve_rejects_archived_media_and_attachment_placeholders() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-1_001);
    let media = insert_message(&pool, chat.0, "фото кота", Some(501), None).await;
    let _media: sqlx::sqlite::SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media (chat_id, message_id, kind, file_unique_id, file_id, storage_key, created_at) \
         VALUES (?, 501, 'photo', 'u1', 'f1', 'key', 1_700_000_000)",
    )
    .bind(chat.0)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        reply_target::resolve(&pool, chat, 900, reply_target::TopicKey::NonForum, media).await,
        Err(reply_target::TargetError::Unavailable)
    );

    for (message_id, text) in [(502, "[вложение]"), (503, "  [вложение]  ")] {
        let placeholder = insert_message(&pool, chat.0, text, Some(message_id), None).await;
        assert_eq!(
            reply_target::resolve(
                &pool,
                chat,
                900,
                reply_target::TopicKey::NonForum,
                placeholder,
            )
            .await,
            Err(reply_target::TargetError::Unavailable)
        );
    }

    let other_chat_media = insert_message(&pool, -1_002, "медиа", Some(504), None).await;
    let _other: sqlx::sqlite::SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media (chat_id, message_id, kind, file_unique_id, file_id, storage_key, created_at) \
         VALUES (-1002, 504, 'photo', 'u2', 'f2', 'key2', 1_700_000_000)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        reply_target::resolve(
            &pool,
            ChatId(-1_002),
            900,
            reply_target::TopicKey::NonForum,
            other_chat_media,
        )
        .await,
        Err(reply_target::TargetError::Unavailable)
    );
    let text_same_telegram_id = insert_message(&pool, chat.0, "текст", Some(504), None).await;
    assert_eq!(
        reply_target::resolve(
            &pool,
            chat,
            900,
            reply_target::TopicKey::NonForum,
            text_same_telegram_id,
        )
        .await
        .unwrap(),
        MessageId(504)
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn selected_target_options_never_publish_to_telegraph() {
    use crate::chat_delivery::{ReplyAnchor, reply_options};
    let ordinary = reply_options(ReplyAnchor::Current, MessageId(900), true, None);
    assert!(ordinary.publish);

    for (anchor, reply_to, allow_missing) in [
        (ReplyAnchor::Target(MessageId(501)), MessageId(501), false),
        (ReplyAnchor::Target(MessageId(501)), MessageId(900), true),
        (ReplyAnchor::Fallback, MessageId(900), true),
    ] {
        let options = reply_options(anchor, reply_to, allow_missing, None);
        assert!(!options.publish);
    }
}

/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn early_pass_with_decision_keeps_collected_reply_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("self-improve");
    write_outbox(
        &root,
        "plan-1.json",
        serde_json::json!({
            "id": "plan-1",
            "status": "proposed",
            "requested_by": 1_i64,
            "goal": "x",
            "created_at": 1_i64,
        }),
    );
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let chat = ChatId(10);
    let old_row =
        insert_message(&pool, chat.0, "Релиз переносим на пятницу", Some(501), None).await;
    let _current = insert_message(&pool, chat.0, "кто предложил пятницу?", Some(900), None).await;
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "пятницу"})),
        tool_response(
            "select_reply_target",
            serde_json::json!({"message_id": old_row}),
        ),
        tool_response("feature_confirmation", serde_json::json!({})),
        reply_response("PASS"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "test".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::for_tests(&[]),
        &ChatTurn {
            mode: TurnMode::Chat,
            chat_id: chat,
            user_id: UserId(1),
            sender_name: "tester",
            username: None,
            message_id: 900,
            reply_user_id: None,
            owner: true,
            prompt: "кто предложил пятницу?",
            original_prompt_blank: false,
            image: None,
            effort: None,
            followup: false,
            router_mode: RouterMode::Off,
            reply_context: None,
            bot: None,
        },
        Some(&proposal),
        None,
    )
    .await
    .unwrap();
    assert!(reply.decision.is_some());
    assert!(reply.pass);
    assert_eq!(reply.reply_target, Some(old_row));
    llm.task.abort();
}

#[path = "reply_target_sticker_test.rs"]
mod reply_target_sticker_test;
