use crate::chat_embeddings::{
    coverage, embed_texts, embed_texts_bulk, index_pending, reindex_with,
};
use crate::chat_search::{SearchRequest, parse_search_request, search, search_with};
use crate::chat_search_query::{
    display_day_bounds, display_day_bounds_with, display_day_bounds_with_offsets,
};
use crate::qdrant::QdrantClient;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use sqlx::sqlite::SqliteQueryResult;

const DIM: usize = 384;
fn axis(index: usize) -> Vec<f32> {
    let mut vector = vec![0.0_f32; DIM];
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

fn chat_config(url: &Url) -> ChatConfig {
    ChatConfig::new(
        url.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    )
}

fn qdrant_client(server: &MockServer) -> QdrantClient {
    QdrantClient::new(
        server.url.clone(),
        "test_memory".into(),
        Duration::from_secs(2),
        1024 * 1024,
    )
}

fn ready_responses() -> Vec<String> {
    vec!["{}".to_owned(); 8]
}

/// # Panics
///
/// Panics when the message cannot be recorded.
async fn recorded(pool: &SqlitePool, chat: i64, author: i64, name: &str, text: &str, flags: i64) {
    record_message(
        pool,
        RecordMessage::new(ChatId(chat), author, name, "user", text).with_flags(flags),
    )
    .await
    .unwrap();
}

/// # Panics
///
/// Panics when the arguments are not a valid search request.
fn request(args: &Value) -> SearchRequest {
    parse_search_request(args).unwrap()
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn embeddings_retry_a_transient_status() {
    let server =
        mock_server_with_statuses(vec![(503, "{}".into()), (200, embeddings_body(&[axis(0)]))])
            .await;
    let chat = chat_config(&server.url);
    let vectors = embed_texts(&chat, &["котики".to_owned()]).await.unwrap();
    assert_eq!(vectors.len(), 1);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn embeddings_do_not_retry_a_rejected_request() {
    let server = mock_server_with_statuses(vec![(400, "{}".into())]).await;
    let chat = chat_config(&server.url);
    drop(
        embed_texts(&chat, &["котики".to_owned()])
            .await
            .unwrap_err(),
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    server.task.abort();
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn bulk_embeddings_are_serialized_across_background_tasks() {
    let server = timed_mock_server(vec![
        (Duration::from_millis(150), embeddings_body(&[axis(0)])),
        (Duration::from_millis(150), embeddings_body(&[axis(1)])),
    ])
    .await;
    let chat = chat_config(&server.url);
    let left_input = ["left".to_owned()];
    let right_input = ["right".to_owned()];
    let started = time::Instant::now();
    let (left, right) = tokio::join!(
        embed_texts_bulk(&chat, &left_input),
        embed_texts_bulk(&chat, &right_input)
    );
    let elapsed = started.elapsed();
    assert_eq!(left.unwrap().len(), 1);
    assert_eq!(right.unwrap().len(), 1);
    assert!(
        elapsed >= Duration::from_millis(250),
        "bulk embeddings overlapped: {elapsed:?}"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn failed_bulk_embedding_releases_gate() {
    let server =
        mock_server_with_statuses(vec![(400, "{}".into()), (200, embeddings_body(&[axis(0)]))])
            .await;
    let chat = chat_config(&server.url);
    drop(
        embed_texts_bulk(&chat, &["bad".to_owned()])
            .await
            .unwrap_err(),
    );
    let vectors = time::timeout(
        Duration::from_secs(1),
        embed_texts_bulk(&chat, &["good".to_owned()]),
    )
    .await
    .expect("bulk gate was not released after an embedding error")
    .unwrap();
    assert_eq!(vectors.len(), 1);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn cancelled_bulk_embedding_releases_gate() {
    let server = timed_mock_server(vec![
        (Duration::from_millis(300), embeddings_body(&[axis(0)])),
        (Duration::ZERO, embeddings_body(&[axis(1)])),
    ])
    .await;
    let chat = chat_config(&server.url);
    let holder_chat = chat.clone();
    let holder =
        tokio::spawn(async move { embed_texts_bulk(&holder_chat, &["held".to_owned()]).await });
    wait_for_requests(&server, 1).await;
    holder.abort();
    assert!(holder.await.unwrap_err().is_cancelled());
    let vectors = time::timeout(
        Duration::from_secs(2),
        embed_texts_bulk(&chat, &["after-cancel".to_owned()]),
    )
    .await
    .expect("bulk gate was not released after cancellation")
    .unwrap();
    assert_eq!(vectors.len(), 1);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    server.task.abort();
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn foreground_embedding_bypasses_bulk_gate() {
    let server = timed_mock_server(vec![
        (Duration::from_millis(500), embeddings_body(&[axis(0)])),
        (Duration::ZERO, embeddings_body(&[axis(1)])),
    ])
    .await;
    let chat = chat_config(&server.url);
    let bulk_chat = chat.clone();
    let bulk =
        tokio::spawn(async move { embed_texts_bulk(&bulk_chat, &["bulk".to_owned()]).await });
    wait_for_requests(&server, 1).await;
    let started = time::Instant::now();
    let vectors = time::timeout(
        Duration::from_millis(300),
        embed_texts(&chat, &["foreground".to_owned()]),
    )
    .await
    .expect("foreground embedding waited behind the bulk gate")
    .unwrap();
    assert_eq!(vectors.len(), 1);
    assert!(started.elapsed() < Duration::from_millis(300));
    assert!(!bulk.is_finished());
    assert_eq!(bulk.await.unwrap().unwrap().len(), 1);
    server.task.abort();
}

/// # Panics
///
/// Panics when the mock server does not receive the expected request.
async fn wait_for_requests(server: &MockServer, expected: usize) {
    let deadline = time::Instant::now()
        .checked_add(Duration::from_secs(2))
        .expect("test deadline");
    loop {
        if server.requests.lock().unwrap().len() >= expected {
            return;
        }
        assert!(
            time::Instant::now() < deadline,
            "mock server did not receive {expected} requests"
        );
        time::sleep(Duration::from_millis(5)).await;
    }
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn index_writes_vectors_for_unflagged_messages_only() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0), axis(1)])]).await;
    let qdrant = mock_server([ready_responses(), vec!["{}".to_owned()]].concat()).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "котики любят рыбу", 0).await;
    recorded(&pool, 1, 11, "петя", "секрет token=abcdef", FLAG_SECRET).await;
    recorded(&pool, 1, 12, "вася", "собаки любят мясо", 0).await;

    let indexed = index_pending(&chat, &pool, &qdrant_client(&qdrant))
        .await
        .unwrap();
    assert_eq!(indexed, 2);
    let model = config().memory.embedding_model.trim().to_owned();
    assert_eq!(
        coverage(&pool, Some(&qdrant_client(&qdrant)), &model)
            .await
            .unwrap(),
        (2, 0)
    );

    let body = body_of(&server.requests.lock().unwrap()[0]);
    assert_eq!(body["model"], json!(model));
    let inputs = body["input"].as_array().unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(!format!("{inputs:?}").contains("секрет"));
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn search_scopes_to_one_chat_and_drops_low_scores() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "котики любят рыбу", 0).await;
    recorded(&pool, 1, 11, "петя", "погода в москве", 0).await;
    recorded(&pool, 2, 10, "аня", "котики в чужом чате", 0).await;
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM chat_messages ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [
                        {
                            "id": 1_i64,
                            "score": 0.9_f64,
                            "payload": {
                                "message_id": ids[0],
                                "author_id": 10_i64,
                                "author_name": "аня",
                                "created_at": 1_700_000_000_i64,
                                "text": "котики любят рыбу",
                            },
                        },
                        {
                            "id": 2_i64,
                            "score": 0.1_f64,
                            "payload": {
                                "message_id": ids[1],
                                "author_id": 11_i64,
                                "author_name": "петя",
                                "created_at": 1_700_000_001_i64,
                                "text": "погода в москве",
                            },
                        },
                        {
                            "id": 3_i64,
                            "score": 0.95_f64,
                            "payload": {
                                "message_id": ids[2],
                                "author_id": 10_i64,
                                "author_name": "аня",
                                "created_at": 1_700_000_002_i64,
                                "text": "котики в чужом чате",
                            },
                        },
                    ]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let client = qdrant_client(&qdrant);
    let output = search_with(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "котики"})),
        Some(&client),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    let texts: Vec<&str> = value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, vec!["котики любят рыбу"]);
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn search_merges_recent_messages_and_dedupes() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "старая реплика про котиков", 0).await;
    recorded(&pool, 1, 11, "петя", "новая реплика", 0).await;
    let first_id: i64 = sqlx::query_scalar("SELECT id FROM chat_messages ORDER BY id LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [{
                        "id": 1_i64,
                        "score": 0.9_f64,
                        "payload": {
                            "message_id": first_id,
                            "author_id": 10_i64,
                            "author_name": "аня",
                            "created_at": 1_700_000_000_i64,
                            "text": "старая реплика про котиков",
                        },
                    }]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let client = qdrant_client(&qdrant);
    let output = search_with(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "котики"})),
        Some(&client),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 1);
    let recent: Vec<&str> = value["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(recent, vec!["новая реплика"]);
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn chat_search_tool_scopes_to_the_current_chat() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "котики любят рыбу", 0).await;
    recorded(&pool, 2, 10, "аня", "котики в чужом чате", 0).await;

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
        user_id: UserId(10),
        sender_name: "аня",
        username: None,
        message_id: 0,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    };
    let mut state = ToolState::new(false, false);
    let call = json!({
        "function": {
            "name": "chat_search",
            "arguments": json!({"query": "котики", "chat_id": 2_i64}).to_string(),
        },
    });
    let output = run_tool_call(&call, &ctx, &mut state).await;
    let value: Value = serde_json::from_str(&output).unwrap();
    let texts: Vec<&str> = value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, vec!["котики любят рыбу"]);
    assert_eq!(state.chat_search_calls, 1);
    server.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn search_never_returns_flagged_rows() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "секрет token=abcdef", FLAG_SECRET).await;
    let message_id: i64 = sqlx::query_scalar("SELECT id FROM chat_messages LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [{
                        "id": 1_i64,
                        "score": 0.99_f64,
                        "payload": {
                            "message_id": message_id,
                            "author_id": 10_i64,
                            "author_name": "аня",
                            "created_at": 1_700_000_000_i64,
                            "text": "секрет token=abcdef",
                        },
                    }]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let client = qdrant_client(&qdrant);

    let output = search_with(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "секрет"})),
        Some(&client),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["results"].as_array().unwrap(), &Vec::<Value>::new());
    assert_eq!(value["recent"].as_array().unwrap(), &Vec::<Value>::new());
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn search_filters_by_author_and_date_window() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "реплика номер один", 0).await;
    recorded(&pool, 1, 11, "петя", "реплика номер два", 0).await;
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET created_at = ?")
        .bind(1_780_000_000_i64)
        .execute(&pool)
        .await
        .unwrap();

    let by_author = search(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "реплика", "author_id": 11_i64})),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&by_author).unwrap();
    let texts: Vec<&str> = value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, vec!["реплика номер два"]);

    let inside = search(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "реплика", "since": "2026-05-01", "until": "2026-07-01"})),
    )
    .await
    .unwrap();
    let inside_value: Value = serde_json::from_str(&inside).unwrap();
    let mut inside_texts: Vec<&str> = inside_value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    inside_texts.sort_unstable();
    assert_eq!(
        inside_texts,
        vec!["реплика номер два", "реплика номер один"]
    );

    let outside = search(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "реплика", "since": "2026-07-01"})),
    )
    .await
    .unwrap();
    let outside_value: Value = serde_json::from_str(&outside).unwrap();
    assert_eq!(
        outside_value["results"].as_array().unwrap(),
        &Vec::<Value>::new()
    );
    server.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn index_reembeds_rows_left_by_another_model() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server([ready_responses(), vec!["{}".to_owned()]].concat()).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "котики", 0).await;
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES ('qdrant_chat_cursor:old-model', '1')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let model = config().memory.embedding_model.trim().to_owned();
    assert_eq!(coverage(&pool, None, &model).await.unwrap(), (0, 1));
    assert_eq!(
        index_pending(&chat, &pool, &qdrant_client(&qdrant))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        coverage(&pool, Some(&qdrant_client(&qdrant)), &model)
            .await
            .unwrap(),
        (1, 0)
    );
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn reindex_reports_coverage() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server([ready_responses(), vec!["{}".to_owned()]].concat()).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "аня", "котики", 0).await;

    let report: Value =
        serde_json::from_str(&reindex_with(&chat, &pool, &qdrant_client(&qdrant), 2).await)
            .unwrap();
    assert_eq!(report["indexed_now"], json!(1_i64));
    assert_eq!(report["indexed"], json!(1_i64));
    assert_eq!(report["pending"], json!(0_i64));
    server.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when date bounds disagree with the display offset.
#[test]
fn display_day_bounds_follow_display_offset_and_reject_invalid_dates() {
    assert_eq!(
        display_day_bounds_with("1970-01-02", 3 * 3600),
        Some((86_400 - 10_800, 172_800 - 10_800)),
        "a positive display offset shifts both UTC midnights"
    );
    assert_eq!(
        display_day_bounds_with("1970-01-02", 0),
        Some((86_400, 172_800)),
        "UTC keeps the civil-day boundaries"
    );
    assert_eq!(
        display_day_bounds_with("1970-01-02", -5 * 3600),
        Some((86_400 + 18_000, 172_800 + 18_000)),
        "a negative display offset shifts both UTC midnights"
    );
    assert_eq!(
        display_day_bounds_with("2026-02-30", 0),
        None,
        "invalid calendar dates have no bounds"
    );
    assert_eq!(
        display_day_bounds("2026-02-30"),
        None,
        "production parser rejects invalid calendar dates"
    );
    let (start, end) = display_day_bounds("1970-01-02").unwrap();
    assert!(
        start < end,
        "production bounds always form a non-empty display day"
    );
    let (local_start, local_end) = display_day_bounds_with("1970-01-02", 3 * 3600).unwrap();
    assert_eq!(
        local_start, 75_600,
        "display-zone start is the local midnight"
    );
    assert_eq!(
        local_end, 162_000,
        "display-zone end is the next local midnight"
    );
    assert!(
        local_start <= 75_600 && 75_600 < local_end,
        "the first second of the display day is included"
    );
    assert!(
        local_start <= 161_999 && 161_999 < local_end,
        "the last second of the display day is included"
    );
    assert!(
        !(local_start <= 162_000 && 162_000 < local_end),
        "the next display-zone day boundary is excluded"
    );
}

/// # Panics
///
/// Panics when a differing next-midnight offset does not shift the day end.
#[test]
fn display_day_bounds_transition_day_uses_both_midnight_offsets() {
    let (start, end) = display_day_bounds_with_offsets("2026-03-29", 3_600, 7_200).unwrap();
    assert_eq!(
        start, 1_774_738_800_i64,
        "start uses the offset at the start UTC midnight"
    );
    assert_eq!(
        end, 1_774_821_600_i64,
        "end uses the offset at the next UTC midnight"
    );
    let before_start = 1_774_738_799_i64;
    let first = 1_774_738_800_i64;
    let last = 1_774_821_599_i64;
    let next = 1_774_821_600_i64;
    assert!(
        !(start <= before_start && before_start < end),
        "the instant before the display day is excluded"
    );
    assert!(
        start <= first && first < end,
        "the display day includes its first second"
    );
    assert!(
        start <= last && last < end,
        "the display day includes its last second"
    );
    assert!(
        !(start <= next && next < end),
        "the next display day starts at the exclusive end"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn search_request_rejects_bad_arguments_and_bounds_limit() {
    assert!(parse_search_request(&json!({"query": "  "})).is_err());
    assert!(parse_search_request(&json!({"query": "x", "author_id": 0_i64})).is_err());
    assert!(parse_search_request(&json!({"query": "x", "since": "2026-13-01"})).is_err());
    assert!(parse_search_request(&json!({"query": "x", "until": "not-a-date"})).is_err());
    assert!(
        parse_search_request(&json!({
            "query": "x", "since": "2026-05-01", "until": "2026-05-01"
        }))
        .is_err()
    );
    let limit = config().memory.search_limit;
    assert_eq!(
        parse_search_request(&json!({"query": "x", "limit": 999_i64}))
            .unwrap()
            .limit,
        limit
    );
}

/// # Panics
///
/// Panics when a fixture cannot be created or an assertion fails.
#[tokio::test]
async fn search_falls_back_to_lexical_matching_when_embeddings_return_403() {
    let (_dir, pool) = test_pool().await;
    let server = mock_server_with_statuses(vec![(403, "{}".into())]).await;
    let chat = chat_config(&server.url);
    recorded(&pool, 1, 10, "Денис", "какой самый лучший пылесос", 0).await;
    record_message(
        &pool,
        RecordMessage::new(
            ChatId(1),
            10,
            "максут",
            "assistant",
            "бери Roborock Qrevo Edge 3 Pro, волосы не мотает",
        ),
    )
    .await
    .unwrap();
    recorded(&pool, 1, 11, "петя", "погода в москве", 0).await;

    let output = search(
        &chat,
        &pool,
        ChatId(1),
        0,
        &request(&json!({"query": "пылесос"})),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    let texts: Vec<&str> = value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert!(texts.contains(&"какой самый лучший пылесос"), "{texts:?}");
    assert!(
        texts.contains(&"бери Roborock Qrevo Edge 3 Pro, волосы не мотает"),
        "adjacent assistant reply must be paired in lexical search: {texts:?}"
    );
    server.task.abort();
}
