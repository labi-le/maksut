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
    assert_eq!(progress.message_id().await, None);
    assert!(api.snapshot().await.is_empty());

    progress.show("🔎 Ищу: «rust»").await;

    let stub = progress.message_id().await.expect("stub message id");
    let requests = api.snapshot().await;
    let sent = requests
        .iter()
        .find(|request| request.method == "sendmessage")
        .expect("sendMessage request");
    assert_eq!(sent.fields["text"], json!("💭"));
    assert_eq!(sent.fields["chat_id"], json!(-920_002_i64));
    assert_eq!(sent.fields["reply_parameters"]["message_id"], json!(12_i64));
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[1].fields["message_id"], json!(stub.0));

    api.clear().await;
    chat_stub::discard(&api.bot, ChatId(-920_002), Some(stub)).await;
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

    assert_eq!(progress.message_id().await, None);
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
    let stub = progress.message_id().await.expect("one stub");
    for edit in &edits {
        assert_eq!(edit.fields["message_id"], json!(stub.0));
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
        json!(progress.message_id().await.expect("created stub").0)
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
