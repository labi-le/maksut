use crate::feature_support::FeatureApi;
use crate::*;
use serde_json::json;

#[tokio::test]
/// # Panics
///
/// Panics when the stub server does not receive the expected requests.
async fn the_stub_is_sent_and_deleted() {
    let api = FeatureApi::new().await;
    let message: Message = serde_json::from_value(json!({
        "message_id": 12_i64,
        "date": 1_700_000_000_i64,
        "chat": {"id": -920_002_i64, "type": "supergroup"},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Денис"},
        "text": "вопрос"
    }))
    .unwrap();
    let stub = chat_stub::send(&api.bot, &message)
        .await
        .expect("stub message id");
    let requests = api.snapshot().await;
    let sent = requests
        .iter()
        .find(|request| request.method == "sendmessage")
        .expect("sendMessage request");
    assert_eq!(sent.fields["text"], json!("думаю…"));
    assert_eq!(sent.fields["chat_id"], json!(-920_002_i64));
    assert_eq!(sent.fields["reply_parameters"]["message_id"], json!(12_i64));

    api.clear().await;
    chat_stub::discard(&api.bot, message.chat.id, Some(stub)).await;
    let after = api.snapshot().await;
    let deleted = after
        .iter()
        .find(|request| request.method == "deletemessage")
        .expect("deleteMessage request");
    assert_eq!(deleted.fields["message_id"], json!(stub.0));
}

#[tokio::test]
/// # Panics
///
/// Panics when a no-op discard performs a request.
async fn discarding_no_stub_touches_nothing() {
    let api = FeatureApi::new().await;
    chat_stub::discard(&api.bot, ChatId(-920_003), None).await;
    assert!(api.snapshot().await.is_empty());
}
