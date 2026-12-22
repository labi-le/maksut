use crate::chat_recall::{RecallOutcome, recall_for_turn_at};
use crate::qdrant::QdrantClient;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use sqlx::sqlite::SqliteQueryResult;
use std::io::{Error as IoError, Result as IoResult};
use std::sync::Mutex;
use tracing::subscriber;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;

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

/// Returns whether an outcome was a hit.
fn is_hit(outcome: &RecallOutcome) -> bool {
    matches!(
        outcome,
        RecallOutcome::Hit {
            candidates: _,
            selected: _,
            chars: _
        }
    )
}

/// Returns the selected count of a hit outcome.
fn selected_count(outcome: &RecallOutcome) -> Option<usize> {
    match outcome {
        RecallOutcome::Hit {
            selected,
            candidates: _,
            chars: _,
        } => Some(*selected),
        RecallOutcome::Empty | RecallOutcome::Skipped(_) | RecallOutcome::Degraded(_) => None,
    }
}

fn recall_turn(prompt: &str) -> ChatTurn<'_> {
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

fn hit_point(point_id: i64, score: f64, row_id: i64, kind: &str) -> Value {
    json!({
        "id": point_id,
        "score": score,
        "payload": {
            "kind": kind,
            "message_id": row_id,
            "text": "old payload text",
            "author_name": "stale payload author",
            "created_at": 1_i64,
        },
    })
}

fn qdrant_points(points: &[Value]) -> String {
    json!({"result": {"points": points}}).to_string()
}

/// One synthetic chat row: chat id, author id, author name, text, flags, created time, Telegram message id.
struct NewRow<'row>(i64, i64, &'row str, &'row str, i64, i64, i64);

/// # Panics
///
/// Panics when a synthetic row cannot be inserted.
async fn insert_row(pool: &SqlitePool, row: NewRow<'_>) -> i64 {
    let NewRow(chat_id, author_id, author_name, text, flags, created_at, message_id) = row;
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, ?, ?, 'user', ?, ?, ?, ?, NULL)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(text)
    .bind(message_id)
    .bind(flags)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// # Panics
///
/// Panics when the metadata-cap fixture cannot be inserted.
async fn insert_metadata_cap_rows(
    pool: &SqlitePool,
    now: i64,
    author_name: &str,
    text: &str,
) -> i64 {
    let fact = insert_row(
        pool,
        NewRow(1, 8, author_name, text, 0, now.saturating_sub(100), 21),
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    for index in 0..2049_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(100);
        let message_id = i32::try_from(index).unwrap().saturating_add(30);
        let _inserted: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, 'user', ?, ?, 0, ?, NULL)",
        )
        .bind(author_id)
        .bind(format!("user{index}"))
        .bind(format!("message {index}"))
        .bind(message_id)
        .bind(now.saturating_sub(200))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    fact
}

/// # Panics
///
/// Panics when the request log is not exactly one Qdrant query.
fn qdrant_query_body(requests: &Arc<Mutex<Vec<String>>>) -> Value {
    let locked = requests.lock().unwrap();
    assert_eq!(
        locked.len(),
        1,
        "exactly one Qdrant query request is expected"
    );
    body_of(&locked[0])
}

/// # Panics
///
/// Panics when the request log is not exactly one Qdrant query.
fn filter_has_author(requests: &Arc<Mutex<Vec<String>>>, author_id: i64) -> bool {
    let body = qdrant_query_body(requests);
    body["filter"]["must"]
        .as_array()
        .unwrap()
        .iter()
        .any(|clause| clause["key"] == "author_id" && clause["match"]["value"] == json!(author_id))
}

#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        self.0
            .lock()
            .map_err(|error| IoError::other(format!("log sink mutex poisoned: {error}")))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}

impl<'writer> MakeWriter<'writer> for LogSink {
    type Writer = LogWriter;

    fn make_writer(&'writer self) -> Self::Writer {
        LogWriter(Arc::clone(&self.0))
    }
}

/// # Panics
///
/// Panics when date-scoped recall admits rows outside the requested day.
#[tokio::test]
async fn date_filter_keeps_only_rows_inside_requested_day() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let (since, until) = chat_search_query::display_day_bounds("2026-12-20").unwrap();
    assert!(
        until <= now,
        "fixture day must not be in the future: {until} > {now}"
    );
    let before = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "тема до даты", 0, since.saturating_sub(1), 20),
    )
    .await;
    let at_start = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "тема ровно с начала", 0, since, 23),
    )
    .await;
    let inside = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня",
            "тема в дате",
            0,
            since.saturating_add(100),
            21,
        ),
    )
    .await;
    let after = insert_row(&pool, NewRow(1, 10, "Аня", "тема после даты", 0, until, 22)).await;
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[
        hit_point(1, 0.95, before, "chat"),
        hit_point(2, 0.92, at_start, "chat"),
        hit_point(3, 0.90, inside, "chat"),
        hit_point(4, 0.85, after, "chat"),
    ])])
    .await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let prompt = "что было про тему 2026-12-20";
    let turn = recall_turn(prompt);
    let block = recall_for_turn_at(&chat, &pool, &turn, prompt, &[], now).await;
    assert_eq!(
        selected_count(&block.outcome),
        Some(2),
        "the inclusive day start and interior row may render: {:?}",
        block.outcome
    );
    let text = block.text.unwrap();
    assert!(text.contains("тема ровно с начала"), "{text}");
    assert!(text.contains("тема в дате"), "{text}");
    assert!(!text.contains("тема до даты"), "{text}");
    assert!(!text.contains("тема после даты"), "{text}");
    let body = qdrant_query_body(&qdrant.requests);
    let range = body["filter"]["must"]
        .as_array()
        .unwrap()
        .iter()
        .find(|clause| clause["key"] == "created_at")
        .expect("created_at range filter");
    assert_eq!(range["range"]["gte"], json!(since));
    assert_eq!(range["range"]["lt"], json!(until));
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when unavailable metadata, unconfigured Qdrant or unavailable Qdrant escapes as data.
#[tokio::test]
async fn unavailable_metadata_and_qdrant_degrade_without_data() {
    let (_dir, closed_pool) = test_pool().await;
    closed_pool.close().await;
    let embedding = mock_server(Vec::new()).await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("тема");
    let metadata = recall_for_turn_at(&chat, &closed_pool, &turn, "тема", &[], 1_800_000_000).await;
    assert!(
        matches!(metadata.outcome, RecallOutcome::Degraded("metadata")),
        "closed database must degrade metadata: {:?}",
        metadata.outcome
    );
    assert!(
        metadata.text.is_none(),
        "metadata failure renders no recall data"
    );

    let mut unconfigured = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    unconfigured.qdrant = None;
    let unconfigured_block = recall_for_turn_at(
        &unconfigured,
        &closed_pool,
        &turn,
        "тема",
        &[],
        1_800_000_000,
    )
    .await;
    assert!(
        matches!(
            unconfigured_block.outcome,
            RecallOutcome::Skipped("unconfigured")
        ),
        "missing Qdrant client must skip before metadata: {:?}",
        unconfigured_block.outcome
    );
    assert!(
        unconfigured_block.text.is_none(),
        "unconfigured Qdrant renders no recall data"
    );
    assert!(
        embedding.requests.lock().unwrap().is_empty(),
        "metadata failure and unconfigured Qdrant make no embedding request"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "metadata failure and unconfigured Qdrant make no Qdrant request"
    );
    embedding.task.abort();
    qdrant.task.abort();

    let (_other_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let ok_embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let unavailable = QdrantClient::new(
        Url::parse(&format!("http://{address}/")).unwrap(),
        "test_memory".into(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    let chat = recalled_chat(&ok_embedding.url, unavailable);
    let turn = recall_turn("synthetic fact");
    let started = time::Instant::now();
    let block = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert!(
        matches!(block.outcome, RecallOutcome::Degraded("qdrant")),
        "unreachable Qdrant must degrade: {:?}",
        block.outcome
    );
    assert!(
        block.text.is_none(),
        "unreachable Qdrant renders no recall data"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "unreachable Qdrant must fail fast: {:?}",
        started.elapsed()
    );
    ok_embedding.task.abort();
}

/// # Panics
///
/// Panics when skipped turns make metadata or network requests.
#[tokio::test]
async fn skips_without_network_when_disabled_scheduled_or_blank() {
    let (_dir, pool) = test_pool().await;
    let embedding = mock_server(Vec::new()).await;
    let qdrant = mock_server(Vec::new()).await;
    let mut chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    chat.proactive_recall = false;
    let turn = recall_turn("тема");
    let disabled = recall_for_turn_at(&chat, &pool, &turn, "тема", &[], 1_800_000_000).await;
    assert!(
        matches!(disabled.outcome, RecallOutcome::Skipped("disabled")),
        "disabled config must skip before any work"
    );
    chat.proactive_recall = true;
    let mut scheduled_turn = recall_turn("тема");
    scheduled_turn.mode = TurnMode::Scheduled;
    let scheduled =
        recall_for_turn_at(&chat, &pool, &scheduled_turn, "тема", &[], 1_800_000_000).await;
    assert!(
        matches!(scheduled.outcome, RecallOutcome::Skipped("scheduled")),
        "scheduled turns must skip before any work"
    );
    let blank_turn = recall_turn("   ");
    let blank = recall_for_turn_at(
        &chat,
        &pool,
        &blank_turn,
        "сгенерированный медиа-промпт",
        &[],
        1_800_000_000,
    )
    .await;
    assert!(
        matches!(blank.outcome, RecallOutcome::Skipped("blank")),
        "blank media prompts must skip even when prepare_turn substitutes text"
    );
    assert!(
        embedding.requests.lock().unwrap().is_empty(),
        "skipped turns must not call embeddings"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "skipped turns must not call Qdrant"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when canonical text or JSON serialization is wrong.
#[tokio::test]
async fn retrieves_canonical_row_and_renders_serialized_data() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let canonical_text = "synthetic fact <tag> \"quoted\" \\\\ tail";
    let row_id = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня (@anya)",
            canonical_text,
            0,
            now.saturating_sub(100),
            5,
        ),
    )
    .await;
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id, "chat")])]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("что было про synthetic fact");
    let block =
        recall_for_turn_at(&chat, &pool, &turn, "что было про synthetic fact", &[], now).await;
    assert_eq!(
        selected_count(&block.outcome),
        Some(1),
        "valid canonical row must be selected: {:?}",
        block.outcome
    );
    let text = block.text.expect("hit must render a data block");
    assert!(
        text.contains("synthetic fact"),
        "canonical text must reach the data block"
    );
    assert!(
        !text.contains("old payload text"),
        "stale payload text must never reach the model"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    let rows = value["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one canonical row is rendered");
    assert_eq!(
        rows[0]["text"], canonical_text,
        "SQLite text must replace the stale payload text"
    );
    assert_eq!(
        rows[0]["author"], "Аня (@anya)",
        "SQLite author must replace the stale payload author"
    );
    assert_eq!(
        rows[0]["created_at"],
        now.saturating_sub(100).to_string(),
        "SQLite timestamp must be rendered as a JSON string"
    );
    let requests = embedding.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "one embedding request is made");
    drop(requests);
    let qdrant_requests = qdrant.requests.lock().unwrap();
    assert!(
        qdrant_requests
            .iter()
            .all(|request| request.starts_with("POST /collections/test_memory/points/query")),
        "only the read-only Qdrant query endpoint is called"
    );
    drop(qdrant_requests);
    let body = qdrant_query_body(&qdrant.requests);
    assert_eq!(body["limit"], 64_i64, "Qdrant candidate limit is fixed");
    assert_eq!(
        body["score_threshold"], 0.25_f64,
        "Qdrant minimum score is fixed"
    );
    let must = body["filter"]["must"].as_array().unwrap();
    assert!(
        must.iter()
            .any(|clause| { clause["key"] == "kind" && clause["match"]["value"] == json!("chat") }),
        "kind=chat is mandatory"
    );
    assert!(
        must.iter().any(|clause| {
            clause["key"] == "created_at" && clause["range"]["lt"] == json!(now.saturating_add(1))
        }),
        "future rows are excluded at the Qdrant boundary"
    );
    let must_not = body["filter"]["must_not"].as_array().unwrap();
    assert!(
        must_not.iter().any(|clause| {
            clause["key"] == "telegram_message_id" && clause["match"]["value"] == json!(77_i64)
        }),
        "current Telegram message id is excluded in Qdrant"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a forbidden row reaches the rendered block.
#[tokio::test]
async fn rejects_foreign_stale_forgotten_current_future_replayed_and_duplicate_hits() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let past = now.saturating_sub(100);
    let foreign = insert_row(&pool, NewRow(2, 10, "Чужой", "foreign row", 0, past, 10)).await;
    let forgotten = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "forgotten row", FLAG_FORGOTTEN, past, 11),
    )
    .await;
    let secret = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "secret row", FLAG_SECRET, past, 12),
    )
    .await;
    let current = insert_row(&pool, NewRow(1, 10, "Аня", "current row", 0, past, 77)).await;
    let future = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "future row", 0, now.saturating_add(100), 13),
    )
    .await;
    let replayed = insert_row(&pool, NewRow(1, 10, "Аня", "replayed row", 0, past, 14)).await;
    let media = insert_row(&pool, NewRow(1, 10, "Аня", "media row", 0, past, 15)).await;
    let ignored = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "ignored row", FLAG_IGNORED, past, 16),
    )
    .await;
    let injection = insert_row(
        &pool,
        NewRow(1, 10, "Аня", "injection row", FLAG_INJECTION, past, 17),
    )
    .await;
    let junk = insert_row(&pool, NewRow(1, 10, "Аня", "junk row", FLAG_JUNK, past, 18)).await;
    let blank = insert_row(&pool, NewRow(1, 10, "Аня", "   ", 0, past, 19)).await;
    let points = vec![
        hit_point(1, 0.99, foreign, "chat"),
        hit_point(2, 0.98, forgotten, "chat"),
        hit_point(3, 0.97, secret, "chat"),
        hit_point(4, 0.96, current, "chat"),
        hit_point(5, 0.95, future, "chat"),
        hit_point(6, 0.94, replayed, "chat"),
        hit_point(7, 0.93, media, "media"),
        hit_point(8, 0.92, forgotten, "chat"),
        hit_point(9, 0.91, ignored, "chat"),
        hit_point(10, 0.90, injection, "chat"),
        hit_point(11, 0.89, junk, "chat"),
        hit_point(12, 0.88, blank, "chat"),
    ];
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&points)]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("что было про synthetic fact");
    let block = recall_for_turn_at(
        &chat,
        &pool,
        &turn,
        "что было про synthetic fact",
        &[replayed],
        now,
    )
    .await;
    assert!(
        matches!(block.outcome, RecallOutcome::Empty),
        "every invalid hit must be rejected: {:?}",
        block.outcome
    );
    assert!(
        block.text.is_none(),
        "no block is rendered for empty recall"
    );
    let body = qdrant_query_body(&qdrant.requests);
    let must_not = body["filter"]["must_not"].as_array().unwrap();
    assert!(
        must_not.iter().any(|clause| {
            clause["key"] == "message_id" && clause["match"]["value"] == json!(replayed)
        }),
        "replayed row id must be excluded in Qdrant"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when duplicate canonical rows are rendered twice.
#[tokio::test]
async fn deduplicates_by_row_id_and_normalized_text() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let first = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня",
            "Synthetic   FACT",
            0,
            now.saturating_sub(100),
            20,
        ),
    )
    .await;
    let duplicate = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня",
            "synthetic fact",
            0,
            now.saturating_sub(90),
            21,
        ),
    )
    .await;
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[
        hit_point(1, 0.95, first, "chat"),
        hit_point(2, 0.90, first, "chat"),
        hit_point(3, 0.80, duplicate, "chat"),
    ])])
    .await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("synthetic fact");
    let block = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert_eq!(
        selected_count(&block.outcome),
        Some(1),
        "duplicate row and normalized text must collapse to one row: {:?}",
        block.outcome
    );
    let value: Value = serde_json::from_str(&block.text.unwrap()).unwrap();
    assert_eq!(
        value["rows"].as_array().unwrap().len(),
        1,
        "one row rendered"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when row or block budgets are exceeded.
#[tokio::test]
async fn enforces_top_five_row_and_block_budgets() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let mut row_ids = Vec::new();
    for index in 0..7_usize {
        let text = format!("row {index} {}", "x".repeat(700));
        let row_id = insert_row(
            &pool,
            NewRow(
                1,
                10,
                "Аня",
                &text,
                0,
                now.saturating_sub(100),
                i64::try_from(index).unwrap().saturating_add(20),
            ),
        )
        .await;
        row_ids.push(row_id);
    }
    let scores = [
        0.90_f64, 0.85_f64, 0.80_f64, 0.75_f64, 0.70_f64, 0.65_f64, 0.60_f64,
    ];
    let points: Vec<Value> = row_ids
        .iter()
        .enumerate()
        .map(|(index, row_id)| {
            hit_point(
                i64::try_from(index).unwrap(),
                scores.get(index).copied().unwrap(),
                *row_id,
                "chat",
            )
        })
        .collect();
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&points)]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("synthetic fact");
    let block = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert_eq!(
        selected_count(&block.outcome),
        Some(5),
        "seven candidates must select the top five: {:?}",
        block.outcome
    );
    let text = block.text.unwrap();
    assert!(
        text.chars().count() <= 4000,
        "serialized block must stay within 4000 characters"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    let rows = value["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "five rows are rendered");
    assert!(
        rows.iter()
            .all(|row| { row["text"].as_str().unwrap().chars().count() <= 400 }),
        "each row text is cut to 400 characters"
    );
    assert!(
        rows[0]["text"].as_str().unwrap().starts_with("row 0"),
        "highest score row comes first"
    );
    assert!(
        rows.iter()
            .all(|row| !row["text"].as_str().unwrap().starts_with("row 6")),
        "lowest score row is outside the top five"
    );
    embedding.task.abort();
    qdrant.task.abort();
    assert_escaped_block_fits(now).await;
}

/// # Panics
///
/// Panics when escaped JSON rows exceed the serialized block cap.
async fn assert_escaped_block_fits(now: i64) {
    let (_dir, pool) = test_pool().await;
    let mut cap_ids = Vec::new();
    for index in 0..5_usize {
        let text = format!("row {index} {}", "\"".repeat(500));
        let row_id = insert_row(
            &pool,
            NewRow(
                1,
                10,
                "Аня",
                &text,
                0,
                now.saturating_sub(100),
                i64::try_from(index).unwrap().saturating_add(40),
            ),
        )
        .await;
        cap_ids.push(row_id);
    }
    let cap_points: Vec<Value> = cap_ids
        .iter()
        .enumerate()
        .map(|(index, row_id)| hit_point(i64::try_from(index).unwrap(), 0.9_f64, *row_id, "chat"))
        .collect();
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&cap_points)]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("synthetic fact");
    let block = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    let text = block.text.expect("escaped rows still fit the block");
    assert!(
        text.chars().count() <= 4000,
        "escaped JSON block must stay within 4000 characters"
    );
    let value: Value = serde_json::from_str(&text).unwrap();
    assert!(
        !value["rows"].as_array().unwrap().is_empty(),
        "block cap keeps at least one valid row"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when the measured name-only author filter is missing.
#[tokio::test]
async fn name_only_and_no_handle_queries_keep_measured_author_filter() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let other = insert_row(
        &pool,
        NewRow(
            1,
            7,
            "One (@one)",
            "other author fact",
            0,
            now.saturating_sub(100),
            20,
        ),
    )
    .await;
    let wanted = insert_row(
        &pool,
        NewRow(
            1,
            8,
            "Other Person",
            "synthetic fact from eight",
            0,
            now.saturating_sub(100),
            21,
        ),
    )
    .await;
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[
        hit_point(1, 0.95, other, "chat"),
        hit_point(2, 0.90, wanted, "chat"),
    ])])
    .await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let prompt = "что говорил Other Person про synthetic fact";
    let turn = recall_turn(prompt);
    let block = recall_for_turn_at(&chat, &pool, &turn, prompt, &[], now).await;
    assert_eq!(
        selected_count(&block.outcome),
        Some(1),
        "only the matched author's row may survive: {:?}",
        block.outcome
    );
    assert!(
        filter_has_author(&qdrant.requests, 8),
        "Qdrant request must carry the resolved author_id filter"
    );
    let text = block.text.unwrap();
    assert!(
        text.contains("synthetic fact from eight"),
        "canonical row from the matched author is rendered"
    );
    assert!(
        !text.contains("other author fact"),
        "canonical SQL must enforce the author predicate"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when truncated metadata is logged with sensitive text or leaves an author filter.
#[tokio::test]
async fn metadata_cap_skips_author_filter_and_logs_truncation() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let fact =
        insert_metadata_cap_rows(&pool, now, "Other Person", "synthetic fact under cap").await;
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::DEBUG)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _guard = subscriber::set_default(subscriber);
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, fact, "chat")])]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let prompt = "что говорил Other Person про synthetic fact";
    let turn = recall_turn(prompt);
    let block = recall_for_turn_at(&chat, &pool, &turn, prompt, &[], now).await;
    assert!(
        is_hit(&block.outcome),
        "truncated metadata still allows unfiltered dense retrieval: {:?}",
        block.outcome
    );
    assert!(
        !filter_has_author(&qdrant.requests, 8),
        "truncated metadata must not apply a guessed author filter"
    );
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        logs.matches("metadata_truncated").count(),
        1,
        "truncation must be logged exactly once: {logs}"
    );
    assert!(
        !logs.contains("Other Person")
            && !logs.contains("synthetic fact")
            && !logs.contains(prompt),
        "recall logs must not include prompt, query, text or author names: {logs}"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when an empty extracted query reaches embeddings or Qdrant.
#[tokio::test]
async fn empty_planned_query_skips_before_embedding() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let _first = insert_row(
        &pool,
        NewRow(
            1,
            7,
            "One (@one)",
            "first fact",
            0,
            now.saturating_sub(100),
            5,
        ),
    )
    .await;
    let _second = insert_row(
        &pool,
        NewRow(
            1,
            8,
            "Other Person",
            "second fact",
            0,
            now.saturating_sub(100),
            6,
        ),
    )
    .await;
    let embedding = mock_server(Vec::new()).await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    for prompt in ["🙂", "2026-12-20", "@one", "One", "@one 2026-12-20"] {
        let turn = recall_turn(prompt);
        let block = recall_for_turn_at(&chat, &pool, &turn, prompt, &[], now).await;
        assert!(block.text.is_none(), "empty query renders no recall data");
        assert!(
            matches!(block.outcome, RecallOutcome::Empty),
            "empty query is an empty recall, not a degraded request: {:?}",
            block.outcome
        );
    }
    assert!(
        embedding.requests.lock().unwrap().is_empty(),
        "empty query must skip embeddings"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "empty query must skip Qdrant"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when disabled embeddings touch metadata, embeddings or Qdrant.
#[tokio::test]
async fn disabled_embeddings_skip_before_metadata_scan() {
    let (_dir, pool) = test_pool().await;
    pool.close().await;
    let embedding = mock_server(Vec::new()).await;
    let qdrant = mock_server(Vec::new()).await;
    let mut chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    chat.embeddings_enabled = false;
    let turn = recall_turn("текущий вопрос");
    let block = recall_for_turn_at(&chat, &pool, &turn, "текущий вопрос", &[], 1_800_000_000).await;
    assert!(
        matches!(block.outcome, RecallOutcome::Skipped("embeddings_disabled")),
        "disabled embeddings must skip before the metadata query: {:?}",
        block.outcome
    );
    assert!(block.text.is_none(), "disabled embeddings render no recall");
    assert!(
        embedding.requests.lock().unwrap().is_empty(),
        "disabled embeddings make no embedding request"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "disabled embeddings make no Qdrant request"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when metadata truncation disappears on later provider failures.
#[tokio::test]
async fn metadata_truncation_log_survives_embedding_error_and_timeout() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    assert_truncated_error_log(&pool, now).await;
    assert_truncated_timeout_log(&pool, now).await;
}

/// # Panics
///
/// Panics when a truncated metadata scan loses its log on embedding failure.
async fn assert_truncated_error_log(pool: &SqlitePool, now: i64) {
    let _row_id =
        insert_metadata_cap_rows(pool, now, "Other Person", "synthetic fact under cap").await;
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::DEBUG)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _guard = subscriber::set_default(subscriber);
    let embedding = mock_server_with_statuses(vec![(400, "{}".into())]).await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let prompt = "что говорил Other Person про synthetic fact";
    let turn = recall_turn(prompt);
    let block = recall_for_turn_at(&chat, pool, &turn, prompt, &[], now).await;
    assert!(
        matches!(block.outcome, RecallOutcome::Degraded("embedding")),
        "embedding failure still degrades: {:?}",
        block.outcome
    );
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        logs.matches("metadata_truncated").count(),
        1,
        "truncation log survives embedding error: {logs}"
    );
    assert!(
        logs.contains("embedding"),
        "the later embedding failure is also logged: {logs}"
    );
    assert!(
        !logs.contains("Other Person")
            && !logs.contains("synthetic fact")
            && !logs.contains(prompt),
        "logs never contain prompt, query, text or author names: {logs}"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a truncated metadata scan loses its log on timeout.
async fn assert_truncated_timeout_log(pool: &SqlitePool, now: i64) {
    let _row_id =
        insert_metadata_cap_rows(pool, now, "Other Person", "synthetic fact under cap").await;
    let sink = LogSink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::DEBUG)
        .with_ansi(false)
        .with_writer(sink.clone())
        .finish();
    let _guard = subscriber::set_default(subscriber);
    let embedding = timed_mock_server(vec![(
        Duration::from_millis(3000),
        embeddings_body(&[axis(0)]),
    )])
    .await;
    let qdrant = mock_server(Vec::new()).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let prompt = "что говорил Other Person про synthetic fact";
    let turn = recall_turn(prompt);
    let started = time::Instant::now();
    let block = recall_for_turn_at(&chat, pool, &turn, prompt, &[], now).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(block.outcome, RecallOutcome::Degraded("timeout")),
        "slow embedding still times out: {:?}",
        block.outcome
    );
    assert!(
        elapsed < Duration::from_millis(2500),
        "truncated timeout stays bounded: {elapsed:?}"
    );
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        logs.matches("metadata_truncated").count(),
        1,
        "truncation log survives timeout: {logs}"
    );
    assert!(
        logs.contains("timeout"),
        "the later timeout is also logged: {logs}"
    );
    assert!(
        !logs.contains("Other Person")
            && !logs.contains("synthetic fact")
            && !logs.contains(prompt),
        "logs never contain prompt, query, text or author names: {logs}"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when a slow embedding request outlives the retrieval budget.
#[tokio::test]
async fn deadline_cancels_embedding_retry() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let row_id = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня",
            "synthetic fact",
            0,
            now.saturating_sub(100),
            5,
        ),
    )
    .await;
    let embedding = timed_mock_server(vec![(
        Duration::from_millis(3000),
        embeddings_body(&[axis(0)]),
    )])
    .await;
    let qdrant = mock_server(vec![qdrant_points(&[hit_point(1, 0.9, row_id, "chat")])]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("synthetic fact");
    let started = time::Instant::now();
    let block = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(block.outcome, RecallOutcome::Degraded("timeout")),
        "slow embedding must degrade with timeout: {:?}",
        block.outcome
    );
    assert!(block.text.is_none(), "timed-out recall renders no data");
    assert!(
        elapsed < Duration::from_millis(2500),
        "outer deadline must cancel the embedding wait: {elapsed:?}"
    );
    assert!(
        qdrant.requests.lock().unwrap().is_empty(),
        "Qdrant is never called after the embedding deadline expires"
    );
    embedding.task.abort();
    qdrant.task.abort();
}

/// # Panics
///
/// Panics when empty or failed retrieval mutates Qdrant or surfaces errors.
#[tokio::test]
async fn empty_and_provider_errors_never_mutate_qdrant() {
    let (_dir, pool) = test_pool().await;
    let now = 1_800_000_000_i64;
    let _fact_row = insert_row(
        &pool,
        NewRow(
            1,
            10,
            "Аня",
            "synthetic fact",
            0,
            now.saturating_sub(100),
            5,
        ),
    )
    .await;
    let embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let qdrant = mock_server(vec![qdrant_points(&[])]).await;
    let chat = recalled_chat(&embedding.url, qdrant_client(&qdrant));
    let turn = recall_turn("synthetic fact");
    let empty = recall_for_turn_at(&chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert!(
        matches!(empty.outcome, RecallOutcome::Empty),
        "no hits is a normal empty result: {:?}",
        empty.outcome
    );
    assert!(empty.text.is_none(), "empty result renders no block");
    {
        let empty_requests = qdrant.requests.lock().unwrap();
        assert!(
            empty_requests
                .iter()
                .all(|request| request.starts_with("POST /collections/test_memory/points/query")),
            "empty retrieval only queries Qdrant read-only"
        );
        drop(empty_requests);
    }
    embedding.task.abort();
    qdrant.task.abort();

    let error_embedding = mock_server_with_statuses(vec![(400, "{}".into())]).await;
    let untouched_qdrant = mock_server(Vec::new()).await;
    let error_chat = recalled_chat(&error_embedding.url, qdrant_client(&untouched_qdrant));
    let error_block =
        recall_for_turn_at(&error_chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert!(
        matches!(error_block.outcome, RecallOutcome::Degraded("embedding")),
        "embedding rejection degrades statically: {:?}",
        error_block.outcome
    );
    assert!(
        untouched_qdrant.requests.lock().unwrap().is_empty(),
        "embedding failure must not call Qdrant"
    );
    error_embedding.task.abort();
    untouched_qdrant.task.abort();

    let ok_embedding = mock_server(vec![embeddings_body(&[axis(0)])]).await;
    let error_qdrant = mock_server_with_statuses(vec![(500, "{}".into())]).await;
    let qdrant_chat = recalled_chat(&ok_embedding.url, qdrant_client(&error_qdrant));
    let qdrant_block =
        recall_for_turn_at(&qdrant_chat, &pool, &turn, "synthetic fact", &[], now).await;
    assert!(
        matches!(qdrant_block.outcome, RecallOutcome::Degraded("qdrant")),
        "Qdrant failure degrades statically: {:?}",
        qdrant_block.outcome
    );
    let qdrant_requests = error_qdrant.requests.lock().unwrap();
    assert_eq!(qdrant_requests.len(), 1, "only one read-only query is sent");
    assert!(
        qdrant_requests[0].starts_with("POST /collections/test_memory/points/query"),
        "failed retrieval must not ensure, upsert or delete Qdrant points"
    );
    drop(qdrant_requests);
    ok_embedding.task.abort();
    error_qdrant.task.abort();
}
