use crate::chat_recall::RECALL_DATA_INSTRUCTION;
use crate::qdrant::QdrantClient;
use crate::test_support::*;
use crate::*;
use serde_json::json;

fn axis(index: usize) -> Vec<f32> {
    let mut vector = vec![0.0_f32; 384];
    if let Some(slot) = vector.get_mut(index) {
        *slot = 1.0;
    }
    vector
}

fn embeddings_body(vectors: &[Vec<f32>]) -> String {
    let data: Vec<Value> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| json!({"index": index, "embedding": vector}))
        .collect();
    json!({"data": data}).to_string()
}

fn qdrant_client(server: &MockServer) -> QdrantClient {
    QdrantClient::new(
        server.url.clone(),
        "test_memory".into(),
        Duration::from_secs(2),
        1024 * 1024,
    )
}

fn recalled_chat(embed_url: &Url, qdrant: QdrantClient) -> ChatConfig {
    let mut chat = ChatConfig::new(
        embed_url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        embed_url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.qdrant = Some(qdrant);
    chat.proactive_recall = true;
    chat
}

fn base_turn(prompt: &str) -> ChatTurn<'_> {
    ChatTurn {
        mode: TurnMode::Chat,
        chat_id: ChatId(1),
        user_id: UserId(2),
        sender_name: "tester",
        username: None,
        message_id: 77,
        reply_user_id: None,
        owner: false,
        prompt,
        original_prompt_blank: prompt.trim().is_empty(),
        image: None,
        effort: None,
        followup: false,
        router_mode: RouterMode::Off,
        reply_context: None,
        bot: None,
    }
}

fn qdrant_points(points: &[Value]) -> String {
    json!({"result": {"points": points}}).to_string()
}

fn hit_point(point_id: i64, score: f64, row_id: i64) -> Value {
    json!({
        "id": point_id,
        "score": score,
        "payload": {
            "kind": "chat",
            "message_id": row_id,
            "text": "stale payload text",
            "author_name": "stale author",
            "created_at": 1_i64,
        },
    })
}

/// # Panics
///
/// Panics when a synthetic compacted history row cannot be inserted.
async fn insert_compacted_fact(
    pool: &SqlitePool,
    author_name: &str,
    text: &str,
    message_id: i64,
) -> i64 {
    let now = unix_now();
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (1, 10, ?, 'user', ?, ?, 0, ?, ?)",
    )
    .bind(author_name)
    .bind(text)
    .bind(message_id)
    .bind(now.saturating_sub(100))
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// # Panics
///
/// Panics when the mock request log mutex is poisoned.
fn completion_requests(server: &MockServer) -> Vec<String> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with("POST /chat/completions"))
        .cloned()
        .collect()
}

/// # Panics
///
/// Panics when the mock request log mutex is poisoned.
fn embedding_requests(server: &MockServer) -> Vec<String> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with("POST /embeddings"))
        .cloned()
        .collect()
}

fn is_recall_content(content: &str) -> bool {
    serde_json::from_str::<Value>(content)
        .ok()
        .and_then(|value| value.get("rows").and_then(Value::as_array).cloned())
        .is_some()
}

/// # Panics
///
/// Panics when the completion body has no messages array.
fn recall_indices(body: &Value) -> Vec<usize> {
    let messages = body["messages"].as_array().unwrap();
    messages
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            message["role"] == "user" && message["content"].as_str().is_some_and(is_recall_content)
        })
        .map(|(index, _)| index)
        .collect()
}

fn user_text(message: &Value) -> Option<String> {
    if let Some(text) = message["content"].as_str() {
        return Some(text.to_owned());
    }
    let parts = message["content"].as_array()?;
    parts
        .iter()
        .find_map(|part| part["text"].as_str().map(str::to_owned))
}

/// # Panics
///
/// Panics when the body has no messages array or no matching current question.
fn current_user_index(body: &Value, marker: &str) -> usize {
    let messages = body["messages"].as_array().unwrap();
    messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_none_or(|content| !is_recall_content(content))
                && user_text(message).is_some_and(|text| text.contains(marker))
        })
        .map(|(index, _)| index)
        .unwrap()
}

/// # Panics
///
/// Panics when the completion body has no messages array.
fn system_has_instruction(body: &Value) -> bool {
    body["messages"].as_array().unwrap().iter().any(|message| {
        message["role"] == "system"
            && message["content"]
                .as_str()
                .is_some_and(|content| content.contains(RECALL_DATA_INSTRUCTION))
    })
}

/// # Panics
///
/// Panics when recall data or the trusted instruction is present.
fn assert_no_recall(body: &Value) {
    assert!(
        recall_indices(body).is_empty(),
        "no recall data message may be inserted: {body}"
    );
    assert!(
        !system_has_instruction(body),
        "trusted instruction must not appear without recall data: {body}"
    );
}

/// # Panics
///
/// Panics when there is not exactly one recall message or its content is not a string.
fn recall_content(body: &Value) -> String {
    let indices = recall_indices(body);
    assert_eq!(indices.len(), 1, "exactly one recall message is expected");
    body["messages"][indices[0]]["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// # Panics
///
/// Panics when recall placement, role separation or instruction placement is wrong.
#[tokio::test]
async fn recall_is_separate_user_data_immediately_before_current_question() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let turn = base_turn("текущий вопрос");
    for row in [
        RecordMessage::new(turn.chat_id, 2, "tester", "user", "начало ветки")
            .with_message_id(Some(75)),
        RecordMessage::new(turn.chat_id, 2, "бот", "assistant", "[m95] старый ответ")
            .with_message_id(Some(76))
            .with_dialogue_links(Some(75), Some(75)),
        RecordMessage::new(turn.chat_id, 2, "tester", "user", turn.prompt)
            .with_message_id(Some(turn.message_id))
            .with_dialogue_links(Some(76), None),
    ] {
        record_message(&pool, row).await.unwrap();
    }
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        reply_response("[m92] (reply_to=m91 trigger=m91) готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "готовый ответ", "normal reply is delivered");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 1, "one completion request is sent");
    let body = body_of(&completions[0]);
    let messages = body["messages"].as_array().unwrap();
    let recall_index = recall_indices(&body)[0];
    let current_index = messages.len().saturating_sub(1);
    let previous = &messages[recall_index - 1];
    assert_eq!(previous["role"], "assistant");
    assert_eq!(previous["content"], "старый ответ");
    let metadata = &messages[recall_index - 2];
    assert_eq!(metadata["role"], "user");
    assert!(
        metadata["content"]
            .as_str()
            .unwrap()
            .contains("reply_to=m1")
    );
    assert_eq!(
        recall_index.saturating_add(1),
        current_index,
        "recall data is immediately before the current question"
    );
    assert_eq!(
        messages[recall_index]["role"], "user",
        "recall data is a user-role message"
    );
    assert!(
        messages.iter().all(|message| {
            !(message["role"] == "system"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("synthetic fact")))
        }),
        "retrieved text never enters a system message"
    );
    assert!(
        system_has_instruction(&body),
        "static trust instruction lives in the trusted system message"
    );
    assert!(
        messages[current_index]["content"]
            .as_str()
            .unwrap()
            .contains("текущий вопрос"),
        "current question is unchanged"
    );
    assert!(
        !messages[current_index]["content"]
            .as_str()
            .unwrap()
            .contains("synthetic fact"),
        "current question does not absorb retrieved text"
    );
    let recall_value: Value = serde_json::from_str(&recall_content(&body)).unwrap();
    assert!(
        recall_value["rows"][0]["text"]
            .as_str()
            .unwrap()
            .contains("synthetic fact"),
        "recall JSON carries the canonical historical fact"
    );
    assert!(
        messages.iter().all(|message| message["role"] != "tool"),
        "recall does not insert tool messages"
    );
    assert_eq!(embedding_requests(&llm).len(), 1, "one embedding request");
    assert_eq!(
        qdrant.requests.lock().unwrap().len(),
        1,
        "one Qdrant query request"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when disabled, scheduled or blank turns make recall requests.
#[tokio::test]
async fn disabled_scheduled_and_blank_turns_make_no_recall_requests() {
    let (_dir, pool) = test_pool().await;
    let _fact_row = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![
        reply_response("готовый ответ"),
        reply_response("готовый ответ"),
        reply_response("готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(Vec::new()).await;
    let mut chat = recalled_chat(&llm.url, qdrant_client(&qdrant));

    chat.proactive_recall = false;
    let disabled_turn = base_turn("текущий вопрос");
    let disabled_reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &disabled_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        disabled_reply.text, "готовый ответ",
        "disabled reply succeeds"
    );

    chat.proactive_recall = true;
    let mut scheduled_turn = base_turn("текущий вопрос");
    scheduled_turn.mode = TurnMode::Scheduled;
    scheduled_turn.owner = true;
    let scheduled_reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &scheduled_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        scheduled_reply.text, "готовый ответ",
        "scheduled reply succeeds"
    );

    let image = ChatImage {
        bytes: b"x".to_vec(),
        mime: "image/jpeg".into(),
    };
    let mut blank_turn = base_turn("   ");
    blank_turn.image = Some(&image);
    let blank_reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &blank_turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        blank_reply.text, "готовый ответ",
        "blank media reply succeeds"
    );

    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 3, "three completions ran");
    for request in &completions {
        assert_no_recall(&body_of(request));
    }
    assert!(
        embedding_requests(&llm).is_empty(),
        "no recall embedding request is made for skipped turns"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "no recall Qdrant request is made for skipped turns"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a failed blank-message attachment substitution still triggers recall.
#[tokio::test]
async fn blank_media_attachment_failure_keeps_recall_blank() {
    let (_dir, pool) = test_pool().await;
    let _fact_row = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![reply_response("готовый ответ")]).await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let mut turn = base_turn("");
    turn.prompt = "\n[не удалось загрузить вложение]";
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "готовый ответ", "reply succeeds");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 1, "one completion ran");
    assert_no_recall(&body_of(&completions[0]));
    assert!(
        embedding_requests(&llm).is_empty(),
        "blank attachment failure makes no recall embedding request"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "blank attachment failure makes no recall Qdrant request"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the tool loop runs recall twice or shifts the question index.
#[tokio::test]
async fn tool_loop_keeps_current_question_index_and_runs_recall_once() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        tool_response("read_url", json!({"url": "https://denied.example/page"})),
        reply_response("готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let turn = base_turn("текущий вопрос");
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "готовый ответ", "tool loop completes");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 2, "tool round plus final reply");
    assert_eq!(
        embedding_requests(&llm).len(),
        1,
        "recall embedding ran once"
    );
    assert_eq!(
        qdrant.requests.lock().unwrap().len(),
        1,
        "recall Qdrant query ran once"
    );
    let first_body = body_of(&completions[0]);
    let second_body = body_of(&completions[1]);
    let first_recall = recall_indices(&first_body)[0];
    let first_current = current_user_index(&first_body, "текущий вопрос");
    assert_eq!(
        first_recall.saturating_add(1),
        first_current,
        "first round keeps recall before the current question"
    );
    let second_recall = recall_indices(&second_body)[0];
    let second_current = current_user_index(&second_body, "текущий вопрос");
    assert_eq!(
        second_recall.saturating_add(1),
        second_current,
        "second round keeps recall before the current question"
    );
    let messages = second_body["messages"].as_array().unwrap();
    let tool_index = messages
        .iter()
        .position(|message| message["role"] == "tool")
        .expect("tool result exists");
    assert!(
        tool_index > second_current,
        "tool result follows the current question"
    );
    assert_eq!(
        recall_content(&first_body),
        recall_content(&second_body),
        "recall message stays unchanged across tool rounds"
    );
    assert!(
        messages[second_current]["content"]
            .as_str()
            .is_some_and(|content| content.contains("текущий вопрос")),
        "current question stays intact"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the reasoning retry drops or moves the recall message.
#[tokio::test]
async fn empty_reasoning_retry_keeps_recall_message() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        reply_response(""),
        reply_response("готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let turn = base_turn("текущий вопрос");
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text, "готовый ответ",
        "retry returns the final answer"
    );
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 2, "empty reasoning reply retried once");
    let first_body = body_of(&completions[0]);
    let second_body = body_of(&completions[1]);
    assert_eq!(
        recall_indices(&first_body).len(),
        1,
        "first attempt carries one recall message"
    );
    assert_eq!(
        recall_indices(&second_body).len(),
        1,
        "retry carries one recall message"
    );
    for body in [&first_body, &second_body] {
        let recall_index = recall_indices(body)[0];
        let current_index = current_user_index(body, "текущий вопрос");
        assert_eq!(
            recall_index.saturating_add(1),
            current_index,
            "recall stays immediately before the current question"
        );
    }
    assert_eq!(
        recall_content(&first_body),
        recall_content(&second_body),
        "retry keeps the recall message unchanged"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a length-clipped reasoning retry drops or moves the recall message.
#[tokio::test]
async fn length_clipped_reasoning_retry_keeps_recall_message() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        r#"{"choices":[{"finish_reason":"length","message":{"role":"assistant","content":"обрезанный ответ"}}]}"#.into(),
        reply_response("готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let turn = base_turn("текущий вопрос");
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text, "готовый ответ",
        "length-clipped reply retries without reasoning"
    );
    let completions = completion_requests(&llm);
    assert_eq!(
        completions.len(),
        2,
        "length-clipped reasoning reply retried once"
    );
    let first_body = body_of(&completions[0]);
    let second_body = body_of(&completions[1]);
    assert_eq!(
        second_body.get("reasoning_effort").and_then(Value::as_str),
        Some("none"),
        "retry disables reasoning: {second_body}"
    );
    for body in [&first_body, &second_body] {
        assert_eq!(
            recall_indices(body).len(),
            1,
            "each attempt carries one recall message"
        );
        let recall_index = recall_indices(body)[0];
        let current_index = current_user_index(body, "текущий вопрос");
        assert_eq!(
            recall_index.saturating_add(1),
            current_index,
            "recall stays immediately before the current question"
        );
    }
    assert_eq!(
        recall_content(&first_body),
        recall_content(&second_body),
        "retry keeps the recall message unchanged"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a vision tool round replaces or moves the recall message.
#[tokio::test]
async fn vision_turn_tool_round_replaces_only_current_question() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        tool_response("read_url", json!({"url": "https://denied.example/page"})),
        reply_response("готовый ответ при картинке"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let image = ChatImage {
        bytes: b"hello".to_vec(),
        mime: "image/jpeg".into(),
    };
    let mut turn = base_turn("что на картинке");
    turn.image = Some(&image);
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        reply.text, "готовый ответ при картинке",
        "vision reply succeeds"
    );
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 2, "vision turn ran a tool round");
    let first_body = body_of(&completions[0]);
    let second_body = body_of(&completions[1]);
    let first_messages = first_body["messages"].as_array().unwrap();
    let first_recall = recall_indices(&first_body)[0];
    let first_current = current_user_index(&first_body, "что на картинке");
    assert_eq!(
        first_recall.saturating_add(1),
        first_current,
        "vision first round keeps recall before the question"
    );
    assert!(
        first_messages[first_current]["content"].is_array(),
        "vision question starts as a multimodal content array"
    );
    let second_messages = second_body["messages"].as_array().unwrap();
    let second_recall = recall_indices(&second_body)[0];
    let second_current = current_user_index(&second_body, "что на картинке");
    assert_eq!(
        second_recall.saturating_add(1),
        second_current,
        "vision tool round keeps recall immediately before the question"
    );
    assert!(
        second_messages[second_current]["content"].is_string(),
        "vision tool round replaces the current question with plain text"
    );
    assert!(
        second_messages[second_current]["content"]
            .as_str()
            .unwrap()
            .contains("что на картинке"),
        "plain replacement keeps the current question text"
    );
    assert_eq!(
        recall_content(&first_body),
        recall_content(&second_body),
        "vision replacement leaves recall data unchanged"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when retrieved URLs authorize `read_url`.
#[tokio::test]
async fn retrieved_url_does_not_authorize_read_url() {
    let (_dir, pool) = test_pool().await;
    let target_url_server = mock_server(Vec::new()).await;
    let target_url = target_url_server.url.join("secret").unwrap();
    let target = target_url.as_str();
    let fact = format!("synthetic fact with link {target}");
    let row_id = insert_compacted_fact(&pool, "Аня (@anya)", &fact, 5).await;
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        tool_response("read_url", json!({"url": target})),
        reply_response("нельзя"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let turn = base_turn("что там по ссылке");
    let reply = chat_reply_with_proposal(
        &chat,
        &pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        &turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "нельзя", "normal denial reply is delivered");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 2, "tool round and final reply ran");
    let tool_results = tool_contents(&completions[1]).join("\n");
    assert!(
        tool_results.contains("только ссылку из текущего сообщения"),
        "read_url authorization denies the retrieved URL: {tool_results}"
    );
    assert!(
        target_url_server.requests.lock().unwrap().is_empty(),
        "denied retrieved URL causes no HTTP request"
    );
    llm.task.abort();
    qdrant.task.abort();
    target_url_server.task.abort();
}

/// # Panics
///
/// Panics when empty, failed or timed-out recall blocks the normal reply.
#[tokio::test]
async fn nohit_error_and_timeout_keep_normal_reply() {
    let (_dir, pool) = test_pool().await;
    let row_id = insert_compacted_fact(
        &pool,
        "Аня (@anya)",
        "synthetic fact omitted from replay",
        5,
    )
    .await;
    let turn = base_turn("текущий вопрос");
    assert_nohit_reply(&pool, &turn).await;
    assert_error_reply(&pool, &turn).await;
    assert_timeout_reply(&pool, row_id, &turn).await;
}

/// # Panics
///
/// Panics when an empty recall injects a block.
async fn assert_nohit_reply(pool: &SqlitePool, turn: &ChatTurn<'_>) {
    let llm = mock_server(vec![
        embeddings_body(&[axis(0)]),
        reply_response("готовый ответ"),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let reply = chat_reply_with_proposal(
        &chat,
        pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "готовый ответ", "no-hit reply succeeds");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 1, "no-hit turn sends one completion");
    assert_no_recall(&body_of(&completions[0]));
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when an embedding error injects a block or calls Qdrant.
async fn assert_error_reply(pool: &SqlitePool, turn: &ChatTurn<'_>) {
    let llm = mock_server_with_statuses(vec![
        (400, "{}".into()),
        (200, reply_response("готовый ответ")),
    ])
    .await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let reply = chat_reply_with_proposal(
        &chat,
        pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        turn,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(reply.text, "готовый ответ", "error reply succeeds");
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 1, "error turn sends one completion");
    assert_no_recall(&body_of(&completions[0]));
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "embedding error makes no Qdrant request"
    );
    llm.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a recall timeout blocks the reply or injects a block.
async fn assert_timeout_reply(pool: &SqlitePool, row_id: i64, turn: &ChatTurn<'_>) {
    let llm = timed_mock_server(vec![
        (Duration::from_millis(3000), embeddings_body(&[axis(0)])),
        (Duration::ZERO, reply_response("готовый ответ")),
    ])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id)])]).await;
    let chat = recalled_chat(&llm.url, qdrant_client(&qdrant));
    let started = time::Instant::now();
    let reply = chat_reply_with_proposal(
        &chat,
        pool,
        &StickerReplies::for_tests(),
        &StickerCatalog::default(),
        turn,
        None,
        None,
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(reply.text, "готовый ответ", "timeout reply succeeds");
    assert!(
        elapsed < Duration::from_millis(2500),
        "recall deadline keeps the reply bounded: {elapsed:?}"
    );
    let completions = completion_requests(&llm);
    assert_eq!(completions.len(), 1, "timeout turn sends one completion");
    assert_no_recall(&body_of(&completions[0]));
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "timed-out recall makes no Qdrant request"
    );
    llm.task.abort();
    qdrant.task.abort();
}
