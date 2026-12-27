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
        Some(MessageId(77)),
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
        Some(MessageId(77)),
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
