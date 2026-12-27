use crate::chat_authors::backfill_tick;
use crate::feature_support::{FeatureApi, FeatureRequest};
use crate::test_support::*;
use crate::*;

/// Builds one assistant response with multiple tool calls in order.
fn multi_tool_response(calls: &[(&str, Value)]) -> String {
    let payload: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (name, arguments))| {
            serde_json::json!({
                "id": format!("call_{index}"),
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()},
            })
        })
        .collect();
    serde_json::json!({"choices": [{"message": {
        "role": "assistant",
        "content": null,
        "tool_calls": payload,
    }}]})
    .to_string()
}

/// Inserts an archived participant message and returns its row id.
async fn seed_history_message(
    pool: &SqlitePool,
    chat_id: i64,
    author_id: i64,
    author_name: &str,
    text: &str,
    message_id: i32,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, ?, ?, 'user', ?, ?, 0, 1700000000, NULL, NULL)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(text)
    .bind(i64::from(message_id))
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// Runs bounded backfill ticks until the author metadata is complete.
async fn complete_author_backfill(pool: &SqlitePool) {
    let mut guard = 0_usize;
    loop {
        let tick = backfill_tick(pool).await.unwrap();
        if tick.complete {
            break;
        }
        guard = guard.saturating_add(1);
        assert!(guard < 50, "author backfill did not converge");
    }
}

/// Seeds fixture authors with messages and completes author metadata.
async fn seed_known_messages(
    pool: &SqlitePool,
    chat_id: i64,
    rows: &[(i64, &str, &str, i32)],
) -> Vec<i64> {
    let mut ids = Vec::with_capacity(rows.len());
    for &(author_id, author_name, text, message_id) in rows {
        ids.push(
            seed_history_message(pool, chat_id, author_id, author_name, text, message_id).await,
        );
    }
    complete_author_backfill(pool).await;
    ids
}

/// Builds one synthetic Telegram message with an optional quoted reply.
fn chat_message(
    chat: i64,
    id: i32,
    sender: u64,
    text: &str,
    reply: Option<(i32, u64, &str)>,
) -> Message {
    let chat_json = serde_json::json!({"id": chat, "type": "supergroup"});
    let mut payload = serde_json::json!({
        "message_id": id,
        "date": 1_700_000_000_i64,
        "chat": chat_json,
        "from": {"id": sender, "is_bot": false, "first_name": "Пользователь"},
        "text": text,
    });
    if let Some((reply_id, reply_author, reply_text)) = reply {
        payload["reply_to_message"] = serde_json::json!({
            "message_id": reply_id,
            "date": 1_700_000_000_i64,
            "chat": chat_json,
            "from": {"id": reply_author, "is_bot": false, "first_name": "Другой"},
            "text": reply_text,
        });
    }
    serde_json::from_value(payload).unwrap()
}

/// Builds an enabled group chat host with fake Telegram and downloader.
#[cfg(unix)]
async fn chat_host() -> (tempfile::TempDir, Settings, FeatureApi, ChatId) {
    let root = tempfile::tempdir().unwrap();
    let settings = fake_settings(root.path(), "#!/bin/sh\n").await;
    let chat = ChatId(-100_777);
    set_group_enabled(&settings.database, chat, true)
        .await
        .unwrap();
    (root, settings, FeatureApi::new().await, chat)
}

/// Configures the offline chat client and a one-sticker catalog.
fn configure_chat(settings: &mut Settings, url: &Url) {
    settings.chat = Some(ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    ));
    settings.sticker_catalog = Arc::new(RwLock::new(StickerCatalog::for_tests(&[(
        "monkey",
        "pack",
        "обезьяны",
        "🐒",
        "обезьяна иди нахуй",
    )])));
}

/// Dispatches one inbound message through the chat handler with a deadline.
async fn dispatch_chat(api: &FeatureApi, cfg: &Arc<Settings>, message: Message) {
    time::timeout(
        Duration::from_secs(5),
        Box::pin(handle_message(api.bot.clone(), message, Arc::clone(cfg))),
    )
    .await
    .expect("chat handler stalled")
    .unwrap();
}

/// Filters outbound text replies from the fake Telegram log.
fn text_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.is_text_reply())
        .collect()
}

/// Filters outbound sticker sends from the fake Telegram log.
fn sticker_requests(requests: &[FeatureRequest]) -> Vec<&FeatureRequest> {
    requests
        .iter()
        .filter(|request| request.method == "sendsticker")
        .collect()
}

/// Asserts the turn replied only with a clarification and no sticker.
fn assert_clarification_reply(requests: &[FeatureRequest]) {
    assert!(sticker_requests(requests).is_empty(), "{requests:?}");
    let replies = text_requests(requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(900)
    );
    let text = replies[0].reply_text();
    assert!(text.contains("уточни"), "{text}");
    assert!(text.contains("стикер не отправлен"), "{text}");
    assert!(!text.contains("готово"), "{text}");
    assert!(!text.contains("держи"), "{text}");
}

/// Rejects a shown row from another author without sending to the requester.
#[cfg(unix)]
#[tokio::test]
async fn wrong_author_shown_row_is_rejected_and_never_sent_to_requester() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let danya = seed_known_messages(
        &settings.database,
        chat.0,
        &[
            (33, "Андрей", "другой разговор", 995_801),
            (44, "Даня", "покажи ишью", 995_802),
        ],
    )
    .await[1];
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "покажи ишью"})),
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": danya}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        reply_response("готово, отправил стикер"),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, а андрею на его сообщение отправь стикер няшек",
        None,
    );
    dispatch_chat(&api, &cfg, message).await;
    assert_clarification_reply(&api.snapshot().await);
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        body_of(&requests[2])
            .to_string()
            .contains("другому участнику")
    );
    drop(requests);
    llm.task.abort();
}

/// Recovers from a rejected row by searching the recipient author id.
#[cfg(unix)]
#[tokio::test]
async fn corrective_author_search_and_selection_sends_sticker_to_named_recipient() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[
            (33, "Андрей", "покажи ишью", 995_801),
            (44, "Даня", "покажи ишью", 995_802),
        ],
    )
    .await;
    let andrey = ids[0];
    let danya = ids[1];
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "покажи ишью"})),
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": danya}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        tool_response(
            "chat_search",
            serde_json::json!({"query": "покажи ишью", "author_id": 33}),
        ),
        tool_response(
            "select_reply_target",
            serde_json::json!({"message_id": andrey}),
        ),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, найди сообщение «покажи ишью» и отправь стикер Андрею без текста",
        None,
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(995_801)
    );
    assert!(
        stickers[0]
            .fields
            .pointer("/reply_parameters/allow_sending_without_reply")
            .is_none()
    );
    assert!(text_requests(&requests).is_empty(), "{requests:?}");
    assert_eq!(
        llm.requests.lock().unwrap().len(),
        4,
        "unexpected model round count"
    );
    llm.task.abort();
}

/// Refuses to send a named recipient's sticker to the requester without a target.
#[cfg(unix)]
#[tokio::test]
async fn named_recipient_without_selection_never_sends_sticker_to_requester() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[(33, "Андрей", "покажи ишью", 995_801)],
    )
    .await;
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("держи стикер"),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(chat.0, 900, 22, "Максут, ОТПРАВЬ СТиКеР Андрею", None);
    dispatch_chat(&api, &cfg, message).await;
    assert_clarification_reply(&api.snapshot().await);
    llm.task.abort();
}

/// Drops an early-exit sticker whose native reply quotes the wrong author.
#[cfg(unix)]
#[tokio::test]
async fn native_reply_to_wrong_author_is_never_sent_by_early_exit() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[
            (33, "Андрей", "покажи ишью", 995_801),
            (44, "Даня", "старое сообщение", 995_802),
        ],
    )
    .await;
    let llm = mock_server(vec![tool_response(
        "send_sticker",
        serde_json::json!({"query": "иди нахуй"}),
    )])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, ответь Андрею стикером на его сообщение",
        Some((995_802, 44, "старое сообщение")),
    );
    dispatch_chat(&api, &cfg, message).await;
    assert_clarification_reply(&api.snapshot().await);
    assert_eq!(llm.requests.lock().unwrap().len(), 1);
    llm.task.abort();
}

/// Asks for clarification when author metadata is incomplete.
#[cfg(unix)]
#[tokio::test]
async fn incomplete_author_lookup_asks_clarification_without_sticker() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _andrey = seed_history_message(
        &settings.database,
        chat.0,
        33,
        "Андрей",
        "покажи ишью",
        995_801,
    )
    .await;
    let _cleared: sqlx::sqlite::SqliteQueryResult =
        sqlx::query("DELETE FROM memory_meta WHERE key LIKE 'chat_authors_backfill:%'")
            .execute(&settings.database)
            .await
            .unwrap();
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("держи стикер"),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(chat.0, 900, 22, "Максут, отправь стикер Андрею", None);
    dispatch_chat(&api, &cfg, message).await;
    assert_clarification_reply(&api.snapshot().await);
    let requests = llm.requests.lock().unwrap();
    assert!(
        body_of(&requests[1])
            .to_string()
            .contains("не определён однозначно"),
        "sticker readiness must refuse an incomplete author lookup"
    );
    drop(requests);
    llm.task.abort();
}

/// Asks for clarification when the named recipient is unknown.
#[cfg(unix)]
#[tokio::test]
async fn unknown_named_recipient_asks_clarification_without_sticker() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[(33, "Андрей", "покажи ишью", 995_801)],
    )
    .await;
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("держи стикер"),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(chat.0, 900, 22, "Максут, отправь стикер Неизвестному", None);
    dispatch_chat(&api, &cfg, message).await;
    assert_clarification_reply(&api.snapshot().await);
    let requests = llm.requests.lock().unwrap();
    assert!(
        body_of(&requests[1])
            .to_string()
            .contains("не определён однозначно"),
        "sticker readiness must explain the unresolved recipient"
    );
    drop(requests);
    llm.task.abort();
}

/// Answers a non-request question that only mentions a sticker.
#[cfg(unix)]
#[tokio::test]
async fn sticker_mention_question_is_answered_without_recipient_clarification() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[(33, "Андрей", "покажи ишью", 995_801)],
    )
    .await;
    let llm = mock_server(vec![reply_response("Это старый стикер.")]).await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, почему @ivan прислал стикер?",
        None,
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    assert!(sticker_requests(&requests).is_empty(), "{requests:?}");
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    let text = replies[0].reply_text();
    assert!(text.contains("старый стикер"), "{text}");
    assert!(!text.contains("уточни"), "{text}");
    assert!(!text.contains("стикер не отправлен"), "{text}");
    llm.task.abort();
}

/// Replaces model delivery claims with clarification when a mixed recipient fails.
#[cfg(unix)]
#[tokio::test]
async fn mixed_request_failed_recipient_replaces_claim_with_clarification() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let _ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[(33, "Андрей", "покажи ишью", 995_801)],
    )
    .await;
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("готово, отправил стикер, объясняю: небо синее из-за рассеяния света"),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, объясни, почему небо синее, и отправь стикер Андрею",
        None,
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    assert_clarification_reply(&requests);
    assert!(
        !text_requests(&requests)[0]
            .reply_text()
            .contains("объясняю"),
        "{requests:?}"
    );
    llm.task.abort();
}

/// Preserves a verified mixed sticker reply and its explanation.
#[cfg(unix)]
#[tokio::test]
async fn mixed_request_verified_recipient_keeps_explanation_and_sticker() {
    let (_root, mut settings, api, chat) = chat_host().await;
    let ids = seed_known_messages(
        &settings.database,
        chat.0,
        &[(33, "Андрей", "покажи ишью", 995_801)],
    )
    .await;
    let andrey = ids[0];
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "покажи ишью"})),
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": andrey}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        reply_response("Небо синее из-за рассеяния света."),
    ])
    .await;
    configure_chat(&mut settings, &llm.url);
    let cfg = Arc::new(settings);
    let message = chat_message(
        chat.0,
        900,
        22,
        "Максут, объясни, почему небо синее, и отправь стикер Андрею",
        None,
    );
    dispatch_chat(&api, &cfg, message).await;
    let requests = api.snapshot().await;
    let stickers = sticker_requests(&requests);
    assert_eq!(stickers.len(), 1, "{requests:?}");
    assert_eq!(
        stickers[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(995_801)
    );
    let replies = text_requests(&requests);
    assert_eq!(replies.len(), 1, "{requests:?}");
    assert!(
        replies[0].reply_text().contains("рассеяния"),
        "{requests:?}"
    );
    assert_eq!(
        replies[0].fields["reply_parameters"]["message_id"],
        serde_json::json!(995_801)
    );
    llm.task.abort();
}
