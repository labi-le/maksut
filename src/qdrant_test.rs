use crate::chat_embeddings::index_pending;
use crate::chat_search::{parse_search_request, search_with};
use crate::qdrant::{QdrantClient, point_id};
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
        "test".into(),
        url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    )
}

fn client(server: &MockServer) -> QdrantClient {
    QdrantClient::new(
        server.url.clone(),
        "test_memory".into(),
        Duration::from_secs(2),
        1024 * 1024,
    )
}

/// One collection create plus the seven payload indexes `ensure` sends.
fn ready_responses() -> Vec<String> {
    vec!["{}".to_owned(); 8]
}

/// Records one user message into the test database.
///
/// # Panics
///
/// Panics when the insert fails.
async fn recorded(pool: &SqlitePool, chat: i64, author: i64, name: &str, text: &str) {
    record_message(
        pool,
        RecordMessage::new(ChatId(chat), author, name, "user", text),
    )
    .await
    .unwrap();
}

/// # Panics
///
/// Panics when a generated id disagrees with the expected value.
#[test]
fn point_ids_are_stable_and_bounded() {
    let first = point_id("chat:intfloat/multilingual-e5-small:1:2");
    assert_eq!(first, point_id("chat:intfloat/multilingual-e5-small:1:2"));
    assert_ne!(first, point_id("chat:intfloat/multilingual-e5-small:1:3"));
    assert_ne!(first, point_id("chat:other-model:1:2"));
    assert_ne!(first, point_id("self:память"));
    assert!(first < 1_u64 << 63_i32);
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_sync_embeds_messages_directly_to_qdrant_and_advances_cursor() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    recorded(&pool, 1, 11, "петя", "собаки любят мясо").await;
    let embed = mock_server(vec![
        embeddings_body(&[axis(0), axis(1)]),
        embeddings_body(&[axis(0)]),
    ])
    .await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                "{}".to_owned(),
                json!({"result": {"points": [{"id": 1_i32, "payload": {}}]}}).to_string(),
                "{}".to_owned(),
            ],
        ]
        .concat(),
    )
    .await;
    let synced = index_pending(&chat, &pool, &client(&qdrant)).await.unwrap();
    assert_eq!(synced, 2);
    assert_eq!(embed.requests.lock().unwrap().len(), 1);

    {
        let requests = qdrant.requests.lock().unwrap();
        assert_eq!(requests.len(), 9);
        let create = body_of(&requests[0]);
        let upsert = body_of(&requests[8]);
        drop(requests);
        assert_eq!(create["vectors"]["size"], json!(DIM));
        let points = upsert["points"].as_array().unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0]["payload"]["kind"], "chat");
        assert_eq!(points[0]["payload"]["chat_id"], 1_i32);
        assert_eq!(points[0]["payload"]["text"], "котики любят рыбу");
    }
    let cursor: String =
        sqlx::query_scalar("SELECT value FROM memory_meta WHERE key LIKE 'qdrant_chat_cursor:%'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cursor, "2");

    // Append a new message and verify only the new row is embedded and synced.
    recorded(&pool, 1, 12, "вася", "попугаи любят зерно").await;
    let resynced = index_pending(&chat, &pool, &client(&qdrant)).await.unwrap();
    assert_eq!(resynced, 1);
    {
        let requests = qdrant.requests.lock().unwrap();
        assert_eq!(requests.len(), 11);
        let upsert = body_of(&requests[10]);
        drop(requests);
        let points = upsert["points"].as_array().unwrap();
        assert_eq!(points.len(), 1);
        assert_eq!(points[0]["payload"]["message_id"], 3_i32);
    }
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_search_answers_from_qdrant_when_indexed() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    let message_id: i64 = sqlx::query_scalar("SELECT id FROM chat_messages LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [{
                        "id": 1_i32,
                        "score": 0.9_f64,
                        "payload": {
                            "message_id": message_id,
                            "author_id": 10_i32,
                            "author_name": "аня",
                            "created_at": 1_700_000_000_i32,
                            "text": "котики любят рыбу",
                        },
                    }]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let client = client(&qdrant);
    let request = parse_search_request(&json!({"query": "котики"})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&client))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["results"][0]["text"], "котики любят рыбу");
    assert!(value.get("degraded").is_none(), "{value}");

    let requests = qdrant.requests.lock().unwrap();
    let query = body_of(&requests[8]);
    drop(requests);
    let must = query["filter"]["must"].as_array().unwrap();
    assert!(must.iter().any(
        |clause| clause["key"] == "kind" && clause["match"]["any"] == json!(["chat", "media"])
    ));
    assert!(
        must.iter()
            .any(|clause| clause["key"] == "chat_id" && clause["match"]["value"] == 1_i32)
    );
    assert!(must.iter().any(|clause| clause["key"] == "model"));
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_search_degrades_explicitly_when_qdrant_is_down() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let dead = QdrantClient::new(
        Url::parse("http://127.0.0.1:9/").unwrap(),
        "test_memory".into(),
        Duration::from_secs(1),
        1024 * 1024,
    );
    let request = parse_search_request(&json!({"query": "котики"})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&dead))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["results"][0]["text"], "котики любят рыбу");
    let degraded = value["degraded"].as_str().unwrap();
    assert!(degraded.starts_with("qdrant:"), "{value}");
    embed.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn self_fact_upsert_and_delete_hit_the_same_point() {
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant =
        mock_server([ready_responses(), vec!["{}".to_owned(), "{}".to_owned()]].concat()).await;
    let client = client(&qdrant);
    qdrant_index::index_self_fact(
        &chat,
        &client,
        "память",
        "хранит summary",
        "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L11",
    )
    .await
    .unwrap();
    qdrant_index::delete_self_points(&client, &["память".to_owned()])
        .await
        .unwrap();

    let requests = qdrant.requests.lock().unwrap();
    assert_eq!(requests.len(), 10);
    let upsert = body_of(&requests[8]);
    let point = &upsert["points"][0];
    assert_eq!(point["id"], json!(point_id("self:память")));
    assert_eq!(point["payload"]["kind"], "self");
    assert_eq!(point["payload"]["topic"], "память");
    assert_eq!(
        point["payload"]["model"],
        config().memory.embedding_model.trim()
    );
    let delete = body_of(&requests[9]);
    drop(requests);
    assert_eq!(delete["points"][0], json!(point_id("self:память")));
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn self_sync_embeds_only_missing_facts_and_drops_stale_points() {
    let (_dir, pool) = test_pool().await;
    let base = tempfile::tempdir().unwrap();
    fs::create_dir_all(base.path().join("src")).unwrap();
    fs::write(base.path().join("src/memory.rs"), "// memory\n").unwrap();
    let offline = offline_chat();
    for (topic, fact) in [("память", "хранит summary"), ("поиск", "идёт через qdrant")]
    {
        code_inspect::record_self_fact(
            &offline,
            &pool,
            base.path(),
            topic,
            fact,
            "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1",
        )
        .await
        .unwrap();
    }

    let existing_id = point_id("self:память");
    let stale_id = point_id("self:удалено");
    let model = config().memory.embedding_model.trim().to_owned();
    let source = "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1";
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({"result": {"points": [
                    {
                        "id": existing_id,
                        "payload": {
                            "topic": "память",
                            "fact": "хранит summary",
                            "source_url": source,
                            "model": model,
                        },
                    },
                    {"id": stale_id, "payload": {"topic": "удалено"}},
                ]}})
                .to_string(),
                "{}".to_owned(),
                "{}".to_owned(),
            ],
        ]
        .concat(),
    )
    .await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let synced = qdrant_index::sync_self_points(&chat, &pool, &client(&qdrant))
        .await
        .unwrap();
    assert_eq!(synced, 1);
    let embed_requests = embed.requests.lock().unwrap();
    assert_eq!(embed_requests.len(), 1);
    let input = body_of(&embed_requests[0])["input"][0]
        .as_str()
        .unwrap()
        .to_owned();
    drop(embed_requests);
    assert!(input.contains("поиск"), "{input}");

    let requests = qdrant.requests.lock().unwrap();
    assert_eq!(requests.len(), 11);
    let upsert = body_of(&requests[9]);
    let delete = body_of(&requests[10]);
    drop(requests);
    assert_eq!(upsert["points"][0]["payload"]["topic"], "поиск");
    assert_eq!(delete["points"][0], json!(stale_id));
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn self_memory_keeps_owner_directives_while_ranking_facts() {
    let (_dir, pool) = test_pool().await;
    let base = tempfile::tempdir().unwrap();
    fs::create_dir_all(base.path().join("src")).unwrap();
    fs::write(base.path().join("src/memory.rs"), "// memory\n").unwrap();
    let offline = offline_chat();
    code_inspect::record_self_fact(&offline, &pool, base.path(), "даня", "материть", "")
        .await
        .unwrap();
    code_inspect::record_self_fact(
        &offline,
        &pool,
        base.path(),
        "память",
        "хранит summary",
        "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1",
    )
    .await
    .unwrap();
    // More facts than `memory.self_fact_limit` (default 10), so the ranked path
    // runs instead of the full-injection shortcut.
    for index in 0_i32..11_i32 {
        code_inspect::record_self_fact(
            &offline,
            &pool,
            base.path(),
            &format!("факт{index}"),
            "просто факт",
            "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1",
        )
        .await
        .unwrap();
    }

    let qdrant = mock_server(
        [
            ready_responses(),
            vec![json!({
                "result": {"points": [{
                    "id": point_id("self:память"),
                    "score": 0.8_f64,
                    "payload": {
                        "topic": "память",
                        "fact": "хранит summary",
                        "source_url": "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1",
                    },
                }]},
            })
            .to_string()],
        ]
        .concat(),
    )
    .await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let memory = self_memory::load_self_memory_with(
        &chat,
        &pool,
        "что там с памятью",
        Some(&client(&qdrant)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(memory.contains("- [owner] даня: материть"), "{memory}");
    assert!(memory.contains("память: хранит summary"), "{memory}");
    assert!(!memory.contains("факт0:"), "{memory}");
    assert_eq!(embed.requests.lock().unwrap().len(), 1);
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the database fixture fails or an assertion fails.
#[tokio::test]
async fn self_memory_eviction_keeps_memory_max_rows() {
    let (_dir, pool) = test_pool().await;
    let offline = offline_chat();
    let base = tempfile::tempdir().unwrap();
    for index in 0_i32..51_i32 {
        code_inspect::record_self_fact(
            &offline,
            &pool,
            base.path(),
            &format!("тема{index}"),
            "заметка",
            "",
        )
        .await
        .unwrap();
    }
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, config().code.memory_max_rows);
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn self_sync_refreshes_changed_fact_payload() {
    let (_dir, pool) = test_pool().await;
    let base = tempfile::tempdir().unwrap();
    fs::create_dir_all(base.path().join("src")).unwrap();
    fs::write(base.path().join("src/memory.rs"), "// memory\n").unwrap();
    let source = "https://github.com/labi-le/maksut/blob/main/src/memory.rs#L1";
    let offline = offline_chat();
    code_inspect::record_self_fact(
        &offline,
        &pool,
        base.path(),
        "память",
        "хранит summary",
        source,
    )
    .await
    .unwrap();
    let model = config().memory.embedding_model.trim().to_owned();
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({"result": {"points": [{
                    "id": point_id("self:память"),
                    "payload": {
                        "topic": "память",
                        "fact": "старый текст",
                        "source_url": source,
                        "model": model,
                    },
                }]}})
                .to_string(),
                "{}".to_owned(),
            ],
        ]
        .concat(),
    )
    .await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let synced = qdrant_index::sync_self_points(&chat, &pool, &client(&qdrant))
        .await
        .unwrap();
    assert_eq!(synced, 1);
    let requests = qdrant.requests.lock().unwrap();
    assert_eq!(requests.len(), 10);
    let upsert = body_of(&requests[9]);
    drop(requests);
    assert_eq!(upsert["points"][0]["payload"]["fact"], "хранит summary");
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_search_rejects_stale_author_payload() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    record_message(
        &pool,
        RecordMessage::new(ChatId(1), 99, "бот", "assistant", "бот ответил про котиков"),
    )
    .await
    .unwrap();
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM chat_messages ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    let (user_id, assistant_id) = (ids[0], ids[1]);
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [
                        {
                            "id": 1_i32,
                            "score": 0.9_f64,
                            "payload": {
                                "message_id": user_id,
                                "author_id": 10_i32,
                                "author_name": "аня",
                                "created_at": 1_700_000_000_i32,
                                "text": "котики любят рыбу",
                            },
                        },
                        {
                            "id": 2_i32,
                            "score": 0.8_f64,
                            "payload": {
                                "message_id": assistant_id,
                                "author_id": 10_i32,
                                "author_name": "бот",
                                "created_at": 1_700_000_001_i32,
                                "text": "бот ответил про котиков",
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
    let request = parse_search_request(&json!({"query": "котики", "author_id": 10_i32})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&client(&qdrant)))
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
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_search_empty_result_is_not_degraded() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    let embed = mock_server(vec![embeddings_body(&[axis(1)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![json!({"result": {"points": []}}).to_string()],
        ]
        .concat(),
    )
    .await;
    let request = parse_search_request(&json!({"query": "зебра"})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&client(&qdrant)))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 0);
    assert!(value.get("degraded").is_none(), "{value}");
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn ensure_recreates_collection_when_existing_dimension_differs() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            vec![
                json!({"status": {"error": "Wrong input: Collection already exists!"}}).to_string(),
                json!({"result": {"config": {"params": {"vectors": {"size": 1536_i32}}}}})
                    .to_string(),
                "{}".to_owned(),
                "{}".to_owned(),
            ],
            vec!["{}".to_owned(); 7],
            vec!["{}".to_owned()],
        ]
        .concat(),
    )
    .await;
    let client = client(&qdrant);
    let _: SqliteQueryResult = sqlx::query("INSERT INTO memory_meta (key, value) VALUES (?, '99')")
        .bind(format!(
            "qdrant_chat_cursor:{}|{}",
            client.identity(),
            config().memory.embedding_model.trim()
        ))
        .execute(&pool)
        .await
        .unwrap();

    let synced = index_pending(&chat, &pool, &client).await.unwrap();
    assert_eq!(synced, 1);
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn sync_resets_cursor_when_qdrant_collection_is_empty() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "аня", "котики любят рыбу").await;
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({"result": {"points": []}}).to_string(),
                "{}".to_owned(),
            ],
        ]
        .concat(),
    )
    .await;
    let client = client(&qdrant);
    let _: SqliteQueryResult = sqlx::query("INSERT INTO memory_meta (key, value) VALUES (?, '50')")
        .bind(format!(
            "qdrant_chat_cursor:{}|{}",
            client.identity(),
            config().memory.embedding_model.trim()
        ))
        .execute(&pool)
        .await
        .unwrap();

    let synced = index_pending(&chat, &pool, &client).await.unwrap();
    assert_eq!(synced, 1);
    embed.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn chat_search_qdrant_expands_user_hit_with_adjacent_assistant_reply() {
    let (_dir, pool) = test_pool().await;
    recorded(&pool, 1, 10, "денис", "какой я пылесос выбрал").await;
    record_message(
        &pool,
        RecordMessage::new(
            ChatId(1),
            10,
            "максут",
            "assistant",
            "Qrevo Edge 3 Pro: волосы не мотает вообще",
        ),
    )
    .await
    .unwrap();
    let user_msg_id: i64 =
        sqlx::query_scalar("SELECT id FROM chat_messages WHERE role = 'user' LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    let created_at: i64 = sqlx::query_scalar("SELECT created_at FROM chat_messages WHERE id = ?")
        .bind(user_msg_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let embed = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                json!({
                    "result": {"points": [{
                        "id": 1_i32,
                        "score": 0.88_f64,
                        "payload": {
                            "message_id": user_msg_id,
                            "author_id": 10_i32,
                            "author_name": "денис",
                            "created_at": created_at,
                            "text": "какой я пылесос выбрал",
                        },
                    }]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let request = parse_search_request(&json!({"query": "пылесос"})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&client(&qdrant)))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    let texts: Vec<&str> = value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        vec![
            "какой я пылесос выбрал",
            "Qrevo Edge 3 Pro: волосы не мотает вообще"
        ]
    );
    embed.task.abort();
    qdrant.task.abort();
}

/// Seeds one described photo binding and returns its message id and key.
///
/// # Panics
///
/// Panics when the database fixtures fail.
async fn seed_described_media(pool: &SqlitePool) -> (i64, String) {
    record_message(
        pool,
        RecordMessage::new(ChatId(1), 10, "аня", "user", "[вложение]")
            .with_message_id(Some(501_i32))
            .with_flags(FLAG_JUNK),
    )
    .await
    .unwrap();
    let internal_id: i64 = sqlx::query_scalar("SELECT id FROM chat_messages LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    let key = "ab".repeat(32);
    media_store::insert_blob(
        pool,
        &media_store::BlobRecord {
            sha256: &key,
            kind: "photo",
            bytes: 512,
            created_at: 1_700_000_000,
            mime: "image/jpeg",
        },
    )
    .await
    .unwrap();
    media_store::set_blob_description(
        pool,
        &key,
        "мем с котом в шапке и надписью про прод",
        1_700_000_001,
    )
    .await
    .unwrap();
    media_store::insert_binding(
        pool,
        &media_store::MediaBinding {
            chat_id: 1,
            message_id: 501,
            kind: "photo",
            file_unique_id: "u-501",
            file_id: "f-501",
            storage_key: &key,
        },
        1_700_000_000,
    )
    .await
    .unwrap();
    (internal_id, key)
}

/// # Panics
///
/// Panics when the mock servers return unexpected data or an assertion fails.
#[tokio::test]
async fn media_points_sync_to_qdrant_and_surface_in_chat_search() {
    let (_dir, pool) = test_pool().await;
    let (internal_id, key) = seed_described_media(&pool).await;

    let embed = mock_server(vec![
        embeddings_body(&[axis(0)]),
        embeddings_body(&[axis(0)]),
    ])
    .await;
    let chat = chat_config(&embed.url);
    let qdrant = mock_server(
        [
            ready_responses(),
            vec![
                "{}".to_owned(),
                json!({
                    "result": {"points": [{
                        "id": 1_i32,
                        "score": 0.92_f64,
                        "payload": {
                            "kind": "media",
                            "message_id": internal_id,
                            "telegram_message_id": 501_i32,
                            "author_id": 10_i32,
                            "author_name": "аня",
                            "created_at": 1_700_000_000_i32,
                            "media_kind": "photo",
                            "storage_key": key,
                            "text": "[photo: мем с котом в шапке и надписью про прод]",
                        },
                    }]},
                })
                .to_string(),
            ],
        ]
        .concat(),
    )
    .await;
    let qclient = client(&qdrant);
    let synced = media_describe::sync_media_points(&chat, &pool, &qclient)
        .await
        .unwrap();
    assert_eq!(synced, 1);

    let request = parse_search_request(&json!({"query": "мем с котом про прод"})).unwrap();
    let output = search_with(&chat, &pool, ChatId(1), 0, &request, Some(&qclient))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    let hit = &value["results"][0];
    assert_eq!(hit["message_id"], internal_id);
    assert_eq!(hit["telegram_message_id"], 501_i32);
    assert_eq!(hit["media_kind"], "photo");
    assert_eq!(hit["storage_key"], key);
    assert_eq!(
        hit["media_description"],
        "мем с котом в шапке и надписью про прод"
    );
    embed.task.abort();
    qdrant.task.abort();
}
