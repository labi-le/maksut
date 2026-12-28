use crate::feature_support::{FeatureApi, FeatureRequest};
use crate::*;
use core::sync::atomic::{AtomicUsize, Ordering};
use serde_json::json;
use tokio::net::TcpListener;

#[tokio::test]
/// # Panics
///
/// Panics when the stub server does not receive the expected requests.
async fn the_stub_is_sent_and_deleted() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_002), MessageId(12), None);
    assert_eq!(progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());

    progress.show("🔎 Ищу: «rust»").await;

    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    let sent = requests
        .iter()
        .find(|request| request.method == "sendmessage")
        .expect("sendMessage request");
    assert_eq!(sent.fields["text"], json!("💭"));
    assert_eq!(sent.fields["chat_id"], json!(-920_002_i64));
    assert_eq!(sent.fields["reply_parameters"]["message_id"], json!(12_i64));
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[1].fields["message_id"], json!(stub));

    api.clear().await;
    chat_stub::discard(&api.bot, ChatId(-920_002), Some(MessageId(stub))).await;
    let after = api.snapshot().await;
    let deleted = after
        .iter()
        .find(|request| request.method == "deletemessage")
        .expect("deleteMessage request");
    assert_eq!(deleted.fields["message_id"], json!(stub));
}

#[tokio::test]
/// # Panics
///
/// Panics when the stub receipt invents a parent Telegram omitted.
async fn stub_receipt_keeps_only_confirmed_parent() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_011), MessageId(14), None);

    progress.show("🔎 Ищу: «rust»").await;

    let receipt = progress.receipt().await.expect("stub receipt");
    assert_eq!(receipt.reply_to, None);
}

#[tokio::test]
/// # Panics
///
/// Panics when a confirmed reply parent is dropped from the stub receipt.
async fn stub_receipt_keeps_confirmed_reply_parent() {
    let api = FeatureApi::new().await;
    api.echo_reply_parents().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_012), MessageId(15), None);

    progress.show("🔎 Ищу: «rust»").await;

    let receipt = progress.receipt().await.expect("stub receipt");
    assert_eq!(receipt.reply_to, Some(15));
}

#[test]
/// # Panics
///
/// Panics when a message fixture cannot be parsed or a parent assertion fails.
fn receipt_rejects_topic_root_and_invalid_reply_parents() {
    let parse = |value: Value| -> Message { serde_json::from_value(value).unwrap() };
    let chat = -100_9_i64;
    let topic_root = parse(json!({
        "message_id": 907_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup", "is_forum": true},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "в теме",
        "is_topic_message": true,
        "message_thread_id": 55_i32,
        "reply_to_message": {
            "message_id": 55_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup", "is_forum": true},
            "is_topic_message": true,
            "message_thread_id": 55_i32,
            "forum_topic_created": {"name": "Тема", "icon_color": 9367192_i64}
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &topic_root).reply_to,
        None
    );

    let topic_reply = parse(json!({
        "message_id": 913_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup", "is_forum": true},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "ответ в теме",
        "is_topic_message": true,
        "message_thread_id": 55_i32,
        "reply_to_message": {
            "message_id": 899_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup", "is_forum": true},
            "from": {"id": 11_i32, "is_bot": false, "first_name": "B"},
            "text": "родитель в теме",
            "is_topic_message": true,
            "message_thread_id": 55_i32
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &topic_reply).reply_to,
        Some(899)
    );

    let general = parse(json!({
        "message_id": 908_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup", "is_forum": true},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "в общем разделе",
        "reply_to_message": {
            "message_id": 55_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup", "is_forum": true},
            "from": {"id": 11_i32, "is_bot": false, "first_name": "B"},
            "text": "родитель"
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &general).reply_to,
        Some(55)
    );

    let nonforum = parse(json!({
        "message_id": 909_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup"},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "без форума",
        "message_thread_id": 55_i32,
        "reply_to_message": {
            "message_id": 55_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup"},
            "from": {"id": 11_i32, "is_bot": false, "first_name": "B"},
            "text": "родитель"
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &nonforum).reply_to,
        Some(55)
    );

    let self_reply = parse(json!({
        "message_id": 910_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup"},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "сам себе",
        "reply_to_message": {
            "message_id": 910_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup"},
            "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
            "text": "сам себе"
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &self_reply).reply_to,
        None
    );

    let foreign_parent = parse(json!({
        "message_id": 911_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup"},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "чужой родитель",
        "reply_to_message": {
            "message_id": 55_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": -100_8_i64, "type": "supergroup"},
            "from": {"id": 11_i32, "is_bot": false, "first_name": "B"},
            "text": "родитель"
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &foreign_parent).reply_to,
        None
    );

    let zero_parent = parse(json!({
        "message_id": 912_i32,
        "date": 1_700_000_000_i64,
        "chat": {"id": chat, "type": "supergroup"},
        "from": {"id": 10_i32, "is_bot": false, "first_name": "A"},
        "text": "нулевой",
        "reply_to_message": {
            "message_id": 0_i32,
            "date": 1_700_000_000_i64,
            "chat": {"id": chat, "type": "supergroup"},
            "from": {"id": 11_i32, "is_bot": false, "first_name": "B"},
            "text": "родитель"
        }
    }));
    assert_eq!(
        rich_message::MessageReceipt::from_message(ChatId(chat), &zero_parent).reply_to,
        None
    );
}

#[tokio::test]
/// # Panics
///
/// Panics when the forum stub is sent without its topic id.
async fn topic_stub_sends_message_thread_id() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_010), MessageId(13), Some(55));

    progress.show("🔎 Ищу: «rust»").await;

    let requests = api.snapshot().await;
    let sent = requests
        .iter()
        .find(|request| request.method == "sendmessage")
        .expect("sendMessage request");
    assert_eq!(sent.fields["message_thread_id"], json!(55));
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

#[tokio::test]
/// # Panics
///
/// Panics when terminal phases create a stub without a prior tool phase.
async fn finish_without_a_stub_touches_nothing() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_008), MessageId(75), None);

    progress.transition("Обрабатываю результаты").await;
    progress.finish("Формирую ответ").await;

    assert_eq!(progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());
}

#[tokio::test]
/// # Panics
///
/// Panics when forced phases are dropped by the interval or send a second stub.
async fn forced_phases_replace_the_stub_without_waiting() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_009), MessageId(76), None);

    progress.begin("🔎 Ищу: «a»").await;
    progress.begin("📚 1/2 запроса · источников: 1").await;
    progress.transition("Обрабатываю результаты").await;
    progress.transition("Обрабатываю результаты").await;
    progress.finish("Формирую ответ").await;

    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    let edits = edit_requests(&api).await;
    let texts: Vec<&str> = edits
        .iter()
        .map(|edit| edit.fields["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        texts,
        [
            "🔎 Ищу: «a»",
            "📚 1/2 запроса · источников: 1",
            "Обрабатываю результаты",
            "Формирую ответ",
        ]
    );
    let stub = progress.receipt().await.expect("one stub").message_id;
    for edit in &edits {
        assert_eq!(edit.fields["message_id"], json!(stub));
    }
}

/// Bot API `editMessageText` requests the stub server received, in order.
async fn edit_requests(api: &FeatureApi) -> Vec<FeatureRequest> {
    api.snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "editmessagetext")
        .collect()
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion on the edit requests fails.
async fn thinking_progress_edits_only_when_due() {
    let api = FeatureApi::new().await;
    let progress =
        chat_stub::TurnProgress::new(api.bot.clone(), ChatId(-920_004), MessageId(71), None);

    progress.show("🔎 Ищу: «a»").await;
    progress.show("🔎 Ищу: «a»").await;
    progress.show("📚 1/2 запроса · источников: 3").await;

    let edits = edit_requests(&api).await;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].fields["chat_id"], json!(-920_004_i64));
    assert_eq!(
        edits[0].fields["message_id"],
        json!(
            progress
                .receipt()
                .await
                .expect("created stub receipt")
                .message_id
        )
    );
    assert_eq!(edits[0].fields["text"], json!("🔎 Ищу: «a»"));

    time::sleep(Duration::from_millis(1_300)).await;
    progress.show("📚 2/2 запроса · источников: 5").await;
    progress.finish("Формирую ответ").await;

    let all_edits = edit_requests(&api).await;
    let texts: Vec<&str> = all_edits
        .iter()
        .map(|edit| edit.fields["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        texts,
        [
            "🔎 Ищу: «a»",
            "📚 2/2 запроса · источников: 5",
            "Формирую ответ",
        ]
    );
}

#[tokio::test]
/// # Panics
///
/// Panics when the stalled listener cannot bind or an assertion fails.
async fn a_stalled_edit_is_bounded_and_disables_progress() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    let bot = Bot::new("123:features-token-one").set_api_url(url);
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&connections);
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let _: usize = seen.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
        drop(held);
    });
    let progress = chat_stub::TurnProgress::new(bot, ChatId(-920_005), MessageId(72), None);

    let started = time::Instant::now();
    progress.show("🔎 Ищу: «a»").await;
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");

    progress.show("📚 1/2 запроса · источников: 3").await;
    progress.finish("Формирую ответ").await;
    time::sleep(Duration::from_millis(50)).await;
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    server.abort();
}
