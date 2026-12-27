use super::*;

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

/// Builds the shared ordinary-chat turn for sticker scenario tests.
fn sticker_chat_turn(prompt: &str, message_id: i32, followup: bool) -> ChatTurn<'_> {
    ChatTurn {
        mode: TurnMode::Chat,
        chat_id: ChatId(77),
        user_id: UserId(22),
        sender_name: "Денис",
        username: None,
        message_id,
        reply_user_id: None,
        owner: false,
        prompt,
        original_prompt_blank: false,
        image: None,
        effort: None,
        followup,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: None,
    }
}

/// # Panics
///
/// When the targeted sticker-only request leaks text or misses its target.
#[tokio::test]
async fn sticker_only_ordinary_targeted_reply_keeps_target_without_confirmation_text() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_769).await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            ("chat_search", serde_json::json!({"query": "покажи ишью"})),
            ("find_stickers", serde_json::json!({"query": "иди нахуй"})),
        ]),
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        reply_response("нашёл его сообщение, реплаем туда и ушёл стикер"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn(
        "найди какое-то его сообщение и ответь ему на него стикером \"иди нахуй\"",
        1_026_928,
        false,
    );
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "");
    assert_eq!(
        reply.sticker.as_ref().map(|id| id.0.as_str()),
        Some("monkey")
    );
    assert_eq!(reply.reply_target, Some(old_row));
    let requests = llm.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "sticker shortcut must stop once target and sticker resolve"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When the follow-up sticker request does not recover its failed target.
#[tokio::test]
async fn sticker_only_followup_recovers_failed_target_without_confirmation_text() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(
        &pool,
        77,
        33,
        "зораон",
        "покажи что ты ему покажешь",
        995_771,
    )
    .await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        multi_tool_response(&[
            (
                "chat_search",
                serde_json::json!({"query": "покажи что ты ему покажешь"}),
            ),
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
        ]),
        reply_response("реплай выбран, стикер уйдёт ему"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn("отправь именно ему стикер", 1_026_933, true);
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "");
    assert_eq!(
        reply.sticker.as_ref().map(|id| id.0.as_str()),
        Some("monkey")
    );
    assert_eq!(reply.reply_target, Some(old_row));
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When a failed target still dispatches a sticker to the requester.
#[tokio::test]
async fn sticker_only_failed_target_never_dispatches_sticker_or_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_771).await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        reply_response("не удалось привязать оригинал, стикер не отправил"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn("отправь именно ему стикер", 1_026_934, true);
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(reply.sticker.is_none());
    assert_eq!(reply.reply_target, None);
    assert_eq!(
        reply.text,
        "Не удалось привязать стикер к выбранному сообщению: оригинал не выбран, стикер не отправлен."
    );
    llm.task.abort();
}

/// # Panics
///
/// When a mixed request or failed sticker response loses its text.
#[tokio::test]
async fn sticker_only_keeps_text_for_mixed_request_and_failed_sticker() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let mixed_llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"name": "pizda"})),
        reply_response("Колобок повесился"),
    ])
    .await;
    let mixed_config = ChatConfig::new(
        mixed_llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        mixed_llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let mixed_turn = sticker_chat_turn("скинь стикер и расскажи анекдот", 1_026_935, false);
    let mixed = chat_reply_with_proposal(
        &mixed_config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &mixed_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(mixed.sticker.is_some());
    assert_eq!(mixed.text, "Колобок повесился");
    mixed_llm.task.abort();

    let failed_llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"sticker_id": "missing"})),
        reply_response("не нашёл подходящий стикер"),
    ])
    .await;
    let failed_config = ChatConfig::new(
        failed_llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        failed_llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let failed_turn = sticker_chat_turn("скинь стикер", 1_026_936, false);
    let failed = chat_reply_with_proposal(
        &failed_config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &failed_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(failed.sticker.is_none());
    assert_eq!(failed.text, "не нашёл подходящий стикер");
    failed_llm.task.abort();
}

/// # Panics
///
/// When unsolicited sticker text or decision buttons are dropped.
#[tokio::test]
async fn sticker_with_unsolicited_caption_and_decision_keeps_text() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let caption_llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"name": "pizda"})),
        reply_response("релиз в пятницу"),
    ])
    .await;
    let caption_config = ChatConfig::new(
        caption_llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        caption_llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let caption_turn = sticker_chat_turn("что там по релизу?", 1_026_937, false);
    let caption = chat_reply_with_proposal(
        &caption_config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &caption_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(caption.sticker.is_some());
    assert_eq!(caption.text, "релиз в пятницу");
    caption_llm.task.abort();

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
    let decision_llm = mock_server(vec![
        multi_tool_response(&[
            ("feature_confirmation", serde_json::json!({})),
            ("send_sticker", serde_json::json!({"name": "pizda"})),
        ]),
        reply_response("жми кнопку"),
    ])
    .await;
    let decision_config = ChatConfig::new(
        decision_llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        decision_llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let proposal = FeatureProposal {
        dir: root,
        owner_id: UserId(1),
    };
    let decision_turn = ChatTurn {
        mode: TurnMode::Chat,
        chat_id: ChatId(77),
        user_id: UserId(1),
        sender_name: "tester",
        username: None,
        message_id: 1_026_938,
        reply_user_id: None,
        owner: true,
        prompt: "скинь стикер",
        original_prompt_blank: false,
        image: None,
        effort: None,
        followup: false,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: None,
    };
    let decision = chat_reply_with_proposal(
        &decision_config,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &decision_turn,
        Some(&proposal),
        None,
    )
    .await
    .unwrap();
    assert!(decision.decision.is_some());
    assert!(decision.sticker.is_some());
    assert_eq!(decision.text, "жми кнопку");
    decision_llm.task.abort();
}

/// # Panics
///
/// When searched but unselected sticker delivery claims success or hits the requester.
#[tokio::test]
async fn sticker_only_searched_unselected_target_fails_without_sending_to_requester() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_772).await;
    let llm = mock_server(vec![
        tool_response("chat_search", serde_json::json!({"query": "покажи ишью"})),
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("нашёл его сообщение и отправил стикер"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn(
        "найди его сообщение и ответь на него стикером",
        1_026_939,
        false,
    );
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    let requests = llm.requests.lock().unwrap();
    assert!(requests.len() >= 2, "history search must reach the model");
    let search_outputs = tool_contents(&requests[1]);
    assert!(
        search_outputs
            .iter()
            .any(|output| output.contains(&old_row.to_string())),
        "chat_search must expose the target candidate {old_row}: {search_outputs:?}"
    );
    drop(requests);
    assert!(
        reply.sticker.is_none(),
        "searched but unselected target must not send a sticker to the requester"
    );
    assert_eq!(reply.reply_target, None);
    assert!(
        !reply.pass,
        "searched but unselected target must not produce a silent success"
    );
    assert!(
        !reply.text.trim().is_empty(),
        "searched but unselected target must explain the failure"
    );
    assert!(
        !reply.text.contains("отправил стикер"),
        "failure notice must not claim delivery: {}",
        reply.text
    );
    llm.task.abort();
}

/// # Panics
///
/// When a targeted request falls back to a catalog sticker for the requester.
#[tokio::test]
async fn sticker_only_third_party_target_without_tools_skips_catalog_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![reply_response("держи")]).await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "стикер обезьяны")]);
    let turn = sticker_chat_turn("отправь именно ему стикер", 1_026_943, false);
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(reply.sticker.is_none());
    assert_eq!(reply.reply_target, None);
    assert!(
        reply.text.contains("Не удалось привязать"),
        "targeted fallback must return a failure notice: {}",
        reply.text
    );
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When a targeted sticker request without search still reaches the requester.
#[tokio::test]
async fn sticker_only_third_party_target_without_search_never_routes_requester() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    for (prompt, message_id) in [
        ("найди его сообщение и ответь на него стикером", 1_026_940),
        ("отправь именно ему стикер", 1_026_941),
    ] {
        let llm = mock_server(vec![
            tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
            reply_response("нашёл его сообщение и отправил стикер"),
        ])
        .await;
        let config = ChatConfig::new(
            llm.url.clone(),
            "key".into(),
            "deepseek-v4.1-flash".into(),
            llm.url.clone(),
            SearchProvider::DuckDuckGo,
            None,
        );
        let catalog = StickerCatalog::for_tests(&[(
            "monkey",
            "pack",
            "обезьяны",
            "🐒",
            "обезьяна иди нахуй",
        )]);
        let turn = sticker_chat_turn(prompt, message_id, false);
        let reply = chat_reply_with_proposal(
            &config,
            &pool,
            &StickerReplies::for_tests(),
            &catalog,
            &turn,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(reply.sticker.is_none(), "{prompt}");
        assert_eq!(reply.reply_target, None, "{prompt}");
        assert!(!reply.text.trim().is_empty(), "{prompt}");
        assert!(
            !reply.text.contains("отправил стикер"),
            "{prompt}: failure notice must not claim delivery: {}",
            reply.text
        );
        let requests = llm.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "{prompt}");
        drop(requests);
        llm.task.abort();
    }
}

/// # Panics
///
/// When Sticker mode shortcuts a third-party target to the requester.
#[tokio::test]
async fn sticker_mode_third_party_target_without_search_never_routes_requester() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let llm = mock_server(vec![
        tool_response("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        reply_response("нашёл его сообщение и отправил стикер"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let mut turn = sticker_chat_turn("ответь ему стикером", 1_026_942, false);
    turn.mode = TurnMode::Sticker;
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(reply.sticker.is_none());
    assert_eq!(reply.reply_target, None);
    assert!(!reply.text.trim().is_empty());
    assert!(
        !reply.text.contains("отправил стикер"),
        "failure notice must not claim delivery: {}",
        reply.text
    );
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When rejected selection skips search or signals sticker readiness.
#[tokio::test]
async fn sticker_only_rejected_target_without_search_orders_search_before_sticker() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_773).await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("find_stickers", serde_json::json!({"query": "иди нахуй"})),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        reply_response("не удалось привязать оригинал, стикер не отправил"),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn(
        "Максут, найди сообщение Зораона «покажи ишью» от 21 ноября и ответь ему на него только стикером 👍 без текста",
        1_026_944,
        false,
    );
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(reply.sticker.is_none());
    assert_eq!(reply.reply_target, None);
    assert_eq!(
        reply.text,
        "Не удалось привязать стикер к выбранному сообщению: оригинал не выбран, стикер не отправлен."
    );
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let outputs = tool_contents(&requests[1]);
    let select = outputs
        .iter()
        .find(|output| output.contains("не показан"))
        .expect("selection rejection must be returned to the model");
    assert!(select.contains("chat_search ещё не вызывался"), "{select}");
    assert!(select.contains("Сначала вызови chat_search"), "{select}");
    assert!(
        select.contains("select_reply_target с message_id из его результатов"),
        "{select}"
    );
    assert!(
        select.contains("только после этого send_sticker"),
        "{select}"
    );
    assert!(select.contains("ответ ещё не отправлен"), "{select}");
    let send = outputs
        .iter()
        .find(|output| output.contains("пока не готов"))
        .expect("sticker readiness must be withheld after rejected selection");
    assert!(send.contains("сначала вызови chat_search"), "{send}");
    assert!(send.contains("select_reply_target"), "{send}");
    assert!(
        !outputs
            .iter()
            .any(|output| output == "стикер будет отправлен вместе с ответом"),
        "{outputs:?}"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When a rejected target does not recover after search and selection.
#[tokio::test]
async fn sticker_only_rejected_target_recovers_after_search_and_select() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_774).await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
        multi_tool_response(&[("chat_search", serde_json::json!({"query": "покажи ишью"}))]),
        multi_tool_response(&[
            (
                "select_reply_target",
                serde_json::json!({"message_id": old_row}),
            ),
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
        ]),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn(
        "найди его сообщение «покажи ишью» и ответь ему стикером",
        1_026_945,
        false,
    );
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "");
    assert_eq!(
        reply.sticker.as_ref().map(|id| id.0.as_str()),
        Some("monkey")
    );
    assert_eq!(reply.reply_target, Some(old_row));
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let first_outputs = tool_contents(&requests[1]);
    assert!(
        first_outputs
            .iter()
            .any(|output| output.contains("пока не готов") && output.contains("chat_search")),
        "{first_outputs:?}"
    );
    assert!(
        !first_outputs
            .iter()
            .any(|output| output == "стикер будет отправлен вместе с ответом"),
        "{first_outputs:?}"
    );
    let search_outputs = tool_contents(&requests[2]);
    assert!(
        search_outputs
            .iter()
            .any(|output| output.contains(&old_row.to_string())),
        "{search_outputs:?}"
    );
    drop(requests);
    llm.task.abort();
}

/// # Panics
///
/// When send-first then select loses the sticker or requires another send.
#[tokio::test]
async fn sticker_only_send_first_then_select_keeps_single_sticker_and_target() {
    let dir = tempfile::tempdir().unwrap();
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    let old_row = seed_history_message(&pool, 77, 33, "зораон", "покажи ишью", 995_775).await;
    let llm = mock_server(vec![
        multi_tool_response(&[
            ("send_sticker", serde_json::json!({"query": "иди нахуй"})),
            ("chat_search", serde_json::json!({"query": "покажи ишью"})),
        ]),
        multi_tool_response(&[(
            "select_reply_target",
            serde_json::json!({"message_id": old_row}),
        )]),
    ])
    .await;
    let config = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    let catalog =
        StickerCatalog::for_tests(&[("monkey", "pack", "обезьяны", "🐒", "обезьяна иди нахуй")]);
    let turn = sticker_chat_turn(
        "найди его сообщение «покажи ишью» и ответь ему стикером",
        1_026_946,
        false,
    );
    let reply = chat_reply_with_proposal(
        &config,
        &pool,
        &StickerReplies::for_tests(),
        &catalog,
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "");
    assert_eq!(
        reply.sticker.as_ref().map(|id| id.0.as_str()),
        Some("monkey")
    );
    assert_eq!(reply.reply_target, Some(old_row));
    let requests = llm.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let outputs = tool_contents(&requests[1]);
    assert!(
        outputs
            .iter()
            .any(|output| output == "стикер будет отправлен вместе с ответом"),
        "{outputs:?}"
    );
    drop(requests);
    llm.task.abort();
}
