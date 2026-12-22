use crate::chat_selector_lifecycle::ensure_selector_collection;
use crate::chat_selector_policy::sha256_hex;
use crate::chat_selector_publish as publish;
use crate::chat_selector_store::{self as store, HorizonHash, PendingInput, StateRow};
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

fn verify_collection() -> String {
    json!({
        "result": {
            "config": {
                "params": {
                    "vectors": {
                        "singleton": {"size": DIM, "distance": "Cosine"},
                        "context": {"size": DIM, "distance": "Cosine"}
                    }
                }
            }
        }
    })
    .to_string()
}

async fn insert_message(pool: &SqlitePool, id: i64, chat_id: i64, text: &str, created_at: i64) {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, ?, 10, 'ann', 'user', ?, NULL, 0, ?, NULL)",
    )
    .bind(id)
    .bind(chat_id)
    .bind(text)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

async fn publish_one(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i64,
    tag: &str,
    collection: &str,
    model: &str,
) -> u64 {
    let state = store::acquire_lease(
        pool,
        chat_id,
        collection,
        model,
        store::SELECTOR_POLICY_VERSION,
        "seed",
        10,
    )
    .await
    .unwrap();
    let input = PendingInput {
        message_id,
        singleton_sha256: sha256_hex(&format!("s-{tag}")),
        window_sha256: sha256_hex(&format!("w-{tag}")),
    };
    let allocated = store::allocate_pending(pool, chat_id, &[input], 10)
        .await
        .unwrap();
    let hashes = vec![HorizonHash {
        message_id,
        singleton_sha256: sha256_hex(&format!("s-{tag}")),
        window_sha256: sha256_hex(&format!("w-{tag}")),
    }];
    let request = publish::PublishRequest {
        chat_id,
        token: "seed",
        observed_dirty_generation: state.dirty_generation,
        observed_published_generation: state.published_generation,
        collection,
        model,
        policy_version: store::SELECTOR_POLICY_VERSION,
        horizon: &hashes,
        pending: &allocated,
        now: 11,
    };
    publish::publish_delta(pool, &request).await.unwrap();
    allocated[0].point_id
}

async fn fail_state_updates(pool: &SqlitePool) {
    let _: SqliteQueryResult = sqlx::query(
        "CREATE TRIGGER fail_selector_rebuild BEFORE UPDATE OF dirty ON chat_selector_state \
         WHEN NEW.dirty = 1 BEGIN SELECT RAISE(ABORT, 'fail'); END",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn clear_state_failure(pool: &SqlitePool) {
    let _: SqliteQueryResult = sqlx::query("DROP TRIGGER fail_selector_rebuild")
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_chat_rebuilt(pool: &SqlitePool, chat_id: i64, old_point: u64) -> StateRow {
    let state = store::load_state(pool, chat_id).await.unwrap().unwrap();
    assert!(state.dirty);
    assert!(!state.snapshot_ready);
    assert!(state.owner_token.is_empty());
    assert!(store::load_active(pool, chat_id).await.unwrap().is_empty());
    let old_status: String =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
            .bind(i64::try_from(old_point).unwrap())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(old_status, "retired");
    state
}

#[tokio::test]
async fn tick_collection_rebuild_retries_failed_global_mark_durably() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let old_10 = publish_one(&pool, 10, 1, "a", &collection, &model).await;
    let old_20 = publish_one(&pool, 20, 2, "b", &collection, &model).await;
    fail_state_updates(&pool).await;
    let mut statuses = vec![(404, "{}".to_owned())];
    statuses.push((404, "{}".to_owned()));
    statuses.push((200, "{}".to_owned()));
    statuses.push((200, verify_collection()));
    statuses.extend(vec![(200, "{}".to_owned()); 8]);
    let server = mock_server_with_statuses(statuses).await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        collection.clone(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert!(
        ensure_selector_collection(&pool, &qdrant, DIM, 100)
            .await
            .is_err()
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert!(!store::load_state(&pool, 10).await.unwrap().unwrap().dirty);
    assert!(
        store::load_state(&pool, 10)
            .await
            .unwrap()
            .unwrap()
            .snapshot_ready
    );
    assert!(!store::load_active(&pool, 20).await.unwrap().is_empty());
    clear_state_failure(&pool).await;
    assert!(
        ensure_selector_collection(&pool, &qdrant, DIM, 200)
            .await
            .unwrap()
    );
    assert_eq!(server.requests.lock().unwrap().len(), 12);
    let _state_10 = assert_chat_rebuilt(&pool, 10, old_10).await;
    let _state_20 = assert_chat_rebuilt(&pool, 20, old_20).await;
    assert!(
        !ensure_selector_collection(&pool, &qdrant, DIM, 201)
            .await
            .unwrap()
    );
    assert_eq!(server.requests.lock().unwrap().len(), 12);
    server.task.abort();
}

#[tokio::test]
async fn job_collection_rebuild_retries_failed_mark_and_rebuilds_all_chats() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    insert_message(&pool, 1, 11, "chat eleven", 10).await;
    insert_message(&pool, 2, 22, "chat twenty two", 20).await;
    let old_11 = publish_one(&pool, 11, 1, "c", &collection, &model).await;
    let old_22 = publish_one(&pool, 22, 2, "d", &collection, &model).await;
    fail_state_updates(&pool).await;
    let embed = mock_server(vec![
        embeddings_body(&[axis(0), axis(1)]),
        embeddings_body(&[axis(0), axis(1)]),
    ])
    .await;
    let mut statuses = vec![(404, "{}".to_owned())];
    statuses.push((404, "{}".to_owned()));
    statuses.push((200, "{}".to_owned()));
    statuses.push((200, verify_collection()));
    statuses.extend(vec![(200, "{}".to_owned()); 8]);
    statuses.push((200, "{}".to_owned()));
    statuses.push((200, "{}".to_owned()));
    let server = mock_server_with_statuses(statuses).await;
    let qdrant = QdrantClient::new(
        server.url.clone(),
        collection.clone(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    let mut chat = ChatConfig::new(
        embed.url.clone(),
        "key".into(),
        "test".into(),
        embed.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.selector_qdrant = Some(qdrant.clone());
    let failed = chat_selector_index::index_chat_job(&chat, &pool, &qdrant, 11, "tokA", 100).await;
    assert!(failed.is_err(), "expected mark failure: {failed:?}");
    assert_eq!(
        server.requests.lock().unwrap().len(),
        1,
        "job error={failed:?}"
    );
    assert!(!store::load_state(&pool, 11).await.unwrap().unwrap().dirty);
    assert!(!store::load_active(&pool, 22).await.unwrap().is_empty());
    clear_state_failure(&pool).await;
    let first = chat_selector_index::index_chat_job(&chat, &pool, &qdrant, 11, "tokB", 200)
        .await
        .unwrap();
    assert!(first.published);
    let after_11 = store::load_state(&pool, 11).await.unwrap().unwrap();
    assert!(!after_11.dirty);
    assert!(after_11.snapshot_ready);
    let active_11 = store::load_active(&pool, 11).await.unwrap();
    assert_eq!(
        active_11.len(),
        1,
        "outcome={first:?} state={after_11:?} active={active_11:?}"
    );
    assert!(active_11[0].point_id > old_11);
    let rebuilt_22 = assert_chat_rebuilt(&pool, 22, old_22).await;
    assert!(rebuilt_22.dirty);
    let second = chat_selector_index::index_chat_job(&chat, &pool, &qdrant, 22, "tokC", 300)
        .await
        .unwrap();
    assert!(second.published);
    let after_22 = store::load_state(&pool, 22).await.unwrap().unwrap();
    assert!(!after_22.dirty);
    assert!(after_22.snapshot_ready);
    let active_22 = store::load_active(&pool, 22).await.unwrap();
    assert_eq!(active_22.len(), 1);
    assert!(active_22[0].point_id > old_22);
    assert_eq!(server.requests.lock().unwrap().len(), 14);
    embed.task.abort();
    server.task.abort();
}
