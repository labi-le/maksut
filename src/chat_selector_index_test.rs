use crate::chat_admin::ForgetOutcome;
use crate::chat_embeddings::embed_texts_bulk;
use crate::chat_horizon::CanonicalRow;
use crate::chat_selector_ownership as ownership;
use crate::chat_selector_policy::sha256_hex;
use crate::chat_selector_publish as publish;
use crate::chat_selector_store::{self as store, HorizonHash, PendingInput, StateRow};
use crate::qdrant::QdrantClient;
use crate::test_support::*;
use crate::*;
use serde_json::json;
use sqlx::sqlite::SqliteQueryResult;
use std::collections::HashSet;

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

fn pending(message_id: i64, tag: &str) -> PendingInput {
    PendingInput {
        message_id,
        singleton_sha256: sha256_hex(&format!("s-{tag}")),
        window_sha256: sha256_hex(&format!("w-{tag}")),
    }
}

fn horizon(message_id: i64, tag: &str) -> HorizonHash {
    HorizonHash {
        message_id,
        singleton_sha256: sha256_hex(&format!("s-{tag}")),
        window_sha256: sha256_hex(&format!("w-{tag}")),
    }
}

async fn insert_message(
    pool: &SqlitePool,
    id: i64,
    chat_id: i64,
    author_id: i64,
    author_name: &str,
    role: &str,
    text: &str,
    created_at: i64,
) {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, ?, ?, ?, ?, ?, NULL, 0, ?, NULL)",
    )
    .bind(id)
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(role)
    .bind(text)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn allocator_is_monotonic_across_reopen_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("state.db").display());
    let pool = open_database(&url).await.unwrap();
    let first = store::allocate_pending(&pool, 1, &[pending(1, "one")], 10)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    let first_id = first[0].point_id;
    pool.close().await;

    let reopened = open_database(&url).await.unwrap();
    let second = store::allocate_pending(&reopened, 1, &[pending(2, "two")], 20)
        .await
        .unwrap();
    assert!(second[0].point_id > first_id);
    let _: SqliteQueryResult = sqlx::query("DELETE FROM selector_point_alloc WHERE id = ?")
        .bind(i64::try_from(second[0].point_id).unwrap())
        .execute(&reopened)
        .await
        .unwrap();
    let third = store::allocate_pending(&reopened, 1, &[pending(3, "three")], 30)
        .await
        .unwrap();
    assert!(third[0].point_id > second[0].point_id);
}

#[tokio::test]
async fn active_mapping_constraints_reject_duplicate_message_and_point() {
    let (_dir, pool) = test_pool().await;
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO selector_active (chat_id, message_id, point_id) VALUES (1, 1, 100)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let duplicate_message = sqlx::query(
        "INSERT INTO selector_active (chat_id, message_id, point_id) VALUES (1, 1, 101)",
    )
    .execute(&pool)
    .await;
    assert!(duplicate_message.is_err());
    let duplicate_point = sqlx::query(
        "INSERT INTO selector_active (chat_id, message_id, point_id) VALUES (1, 2, 100)",
    )
    .execute(&pool)
    .await;
    assert!(duplicate_point.is_err());
}

#[tokio::test]
async fn publication_cas_race_forget_and_failed_snapshot_recheck() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let policy = store::SELECTOR_POLICY_VERSION;
    let state = store::acquire_lease(&pool, 1, &collection, &model, policy, "tok", 1000)
        .await
        .unwrap();
    assert!(state.dirty);
    assert_eq!(state.published_generation, 0);

    let allocated = store::allocate_pending(&pool, 1, &[pending(1, "1"), pending(2, "2")], 1000)
        .await
        .unwrap();
    let hashes = vec![horizon(1, "1"), horizon(2, "2")];
    let request = publish::PublishRequest {
        chat_id: 1,
        token: "tok",
        observed_dirty_generation: 0,
        observed_published_generation: 0,
        collection: &collection,
        model: &model,
        policy_version: policy,
        horizon: &hashes,
        pending: &allocated,
        now: 1001,
    };
    publish::publish_delta(&pool, &request).await.unwrap();
    let after = store::load_state(&pool, 1).await.unwrap().unwrap();
    assert!(!after.dirty);
    assert!(after.snapshot_ready);
    assert_eq!(after.snapshot_min_id, Some(1));
    assert_eq!(after.snapshot_max_id, Some(2));
    assert_eq!(after.published_generation, 1);
    let active = store::load_active(&pool, 1).await.unwrap();
    assert_eq!(active.len(), 2);

    let stale = store::allocate_pending(&pool, 1, &[pending(3, "3")], 1002)
        .await
        .unwrap();
    let stale_hashes = vec![horizon(1, "1"), horizon(2, "2"), horizon(3, "3")];
    let stale_request = publish::PublishRequest {
        chat_id: 1,
        token: "tok",
        observed_dirty_generation: 0,
        observed_published_generation: 0,
        collection: &collection,
        model: &model,
        policy_version: policy,
        horizon: &stale_hashes,
        pending: &stale,
        now: 1003,
    };
    assert_eq!(
        publish::publish_delta(&pool, &stale_request)
            .await
            .unwrap_err(),
        "selector_snapshot_changed"
    );
    let stale_status: String =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
            .bind(i64::try_from(stale[0].point_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stale_status, "retired");

    let race_a = store::allocate_pending(&pool, 1, &[pending(4, "4")], 1004)
        .await
        .unwrap();
    let race_b = store::allocate_pending(&pool, 1, &[pending(4, "4")], 1004)
        .await
        .unwrap();
    assert!(race_b[0].point_id > race_a[0].point_id);
    let race_hashes = vec![horizon(1, "1"), horizon(2, "2"), horizon(4, "4")];
    let req_a = publish::PublishRequest {
        chat_id: 1,
        token: "tok",
        observed_dirty_generation: 0,
        observed_published_generation: 1,
        collection: &collection,
        model: &model,
        policy_version: policy,
        horizon: &race_hashes,
        pending: &race_a,
        now: 1005,
    };
    let req_b = publish::PublishRequest {
        chat_id: 1,
        token: "tok",
        observed_dirty_generation: 0,
        observed_published_generation: 1,
        collection: &collection,
        model: &model,
        policy_version: policy,
        horizon: &race_hashes,
        pending: &race_b,
        now: 1005,
    };
    let (result_a, result_b) = tokio::join!(
        publish::publish_delta(&pool, &req_a),
        publish::publish_delta(&pool, &req_b)
    );
    assert!(result_a.is_ok() ^ result_b.is_ok());
    let loser = if result_a.is_err() { &race_a } else { &race_b };
    let loser_status: String =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
            .bind(i64::try_from(loser[0].point_id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(loser_status, "retired");
    let winner_point: i64 = sqlx::query_scalar(
        "SELECT point_id FROM selector_active WHERE chat_id = 1 AND message_id = 4",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(winner_point > 2);

    insert_message(&pool, 1, 1, 10, "ann", "user", "one", 10).await;
    insert_message(&pool, 2, 1, 10, "ann", "user", "two", 20).await;
    insert_message(&pool, 4, 1, 10, "ann", "user", "four", 40).await;
    let snapshot = chat_selector_snapshot::load_snapshot(&pool, 1, 0, &[], 2000, 1_000_000)
        .await
        .unwrap();
    assert_eq!(snapshot.rows.len(), 3);
    assert_eq!(
        chat_admin::forget_chat_message(&pool, 1, 1).await.unwrap(),
        ForgetOutcome::Forgotten
    );
    let dirty = store::load_state(&pool, 1).await.unwrap().unwrap();
    assert!(dirty.dirty);
    assert_eq!(dirty.dirty_generation, 1);
    assert!(!dirty.owner_token.is_empty());
    let active_after = store::load_active(&pool, 1).await.unwrap();
    assert!(active_after.iter().all(|row| row.message_id != 1));
    assert_eq!(
        chat_selector_snapshot::load_snapshot(&pool, 1, 0, &[], 2000, 1_000_000)
            .await
            .unwrap_err(),
        "context_not_ready"
    );
}

#[tokio::test]
async fn pending_restart_recovery_retires_only_pending_rows() {
    let (_dir, pool) = test_pool().await;
    let pending_rows = store::allocate_pending(&pool, 1, &[pending(1, "a"), pending(2, "b")], 10)
        .await
        .unwrap();
    let _: SqliteQueryResult =
        sqlx::query("UPDATE selector_point_alloc SET status = 'active' WHERE id = ?")
            .bind(i64::try_from(pending_rows[0].point_id).unwrap())
            .execute(&pool)
            .await
            .unwrap();
    let recovered = store::recover_pending(&pool, 20).await.unwrap();
    assert_eq!(recovered, 1);
    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(statuses, vec!["active", "retired"]);
}

#[tokio::test]
async fn retired_gc_and_orphan_sweep_only_delete_explicit_unprotected_ids() {
    let (_dir, pool) = test_pool().await;
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO selector_point_alloc (id, chat_id, message_id, status, singleton_sha256, window_sha256, allocated_at) \
         VALUES (1, 1, 1, 'active', 's', 'w', 1), (2, 1, 2, 'pending', 's', 'w', 1), \
                (3, 1, 3, 'retired', 's', 'w', 1), (4, 1, 4, 'retired', 's', 'w', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let _: SqliteQueryResult =
        sqlx::query("INSERT INTO selector_active (chat_id, message_id, point_id) VALUES (1, 1, 1)")
            .execute(&pool)
            .await
            .unwrap();
    let whitelist = publish::whitelisted_ids(&pool, &[1, 2, 3, 4])
        .await
        .unwrap();
    assert_eq!(whitelist, HashSet::from([1_u64, 2_u64]));
    assert!(publish::orphan_whitelisted(&pool, 1).await.unwrap());
    assert!(publish::orphan_whitelisted(&pool, 2).await.unwrap());
    assert!(!publish::orphan_whitelisted(&pool, 3).await.unwrap());
    assert_eq!(publish::retired_batch(&pool, 10).await.unwrap(), vec![3, 4]);

    let gc_server = mock_server(vec!["{}".to_owned()]).await;
    let gc_client = QdrantClient::new(
        gc_server.url.clone(),
        "selector_gc_test".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert_eq!(
        chat_selector_gc::gc_retired(&pool, &gc_client)
            .await
            .unwrap(),
        2
    );
    {
        let requests = gc_server.requests.lock().unwrap();
        let body = body_of(&requests[0]);
        assert_eq!(body["points"], json!([3, 4]));
    }
    let remaining: Vec<i64> = sqlx::query_scalar("SELECT id FROM selector_point_alloc ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, vec![1, 2]);
    gc_server.task.abort();

    let sweep_server = mock_server(vec![
        json!({"result": {"points": [
            {"id": 999, "payload": {"chat_id": 900002}},
            {"id": 1, "payload": {"chat_id": 1}}
        ], "next_page_offset": null}})
        .to_string(),
        "{}".to_owned(),
    ])
    .await;
    let sweep_client = QdrantClient::new(
        sweep_server.url.clone(),
        "selector_sweep_test".to_owned(),
        Duration::from_secs(2),
        1024 * 1024,
    );
    assert_eq!(
        chat_selector_gc::sweep_orphans(&pool, &sweep_client, 1000)
            .await
            .unwrap(),
        1
    );
    {
        let requests = sweep_server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let delete = body_of(&requests[1]);
        assert_eq!(delete["points"], json!([999]));
    }
    sweep_server.task.abort();
}

#[tokio::test]
async fn production_open_does_not_force_wal_and_status_index_exists() {
    let (_dir, pool) = test_pool().await;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(mode.to_ascii_lowercase(), "wal");
    let index: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'selector_point_alloc_status'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(index.as_deref(), Some("selector_point_alloc_status"));
}

#[tokio::test]
async fn wal_read_transaction_keeps_old_state_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("wal.db").display());
    let pool_a = open_database(&url).await.unwrap();
    let wal_mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&pool_a)
        .await
        .unwrap();
    assert_eq!(wal_mode.to_ascii_lowercase(), "wal");
    let pool_b = open_database(&url).await.unwrap();
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let _state = store::acquire_lease(
        &pool_a,
        1,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        "tok",
        10,
    )
    .await
    .unwrap();
    let mut read_tx = pool_a.begin().await.unwrap();
    let before = store::load_state_in_tx(&mut read_tx, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.published_generation, 0);
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_selector_state SET published_generation = 7 WHERE chat_id = 1")
            .execute(&pool_b)
            .await
            .unwrap();
    let still_old = store::load_state_in_tx(&mut read_tx, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still_old.published_generation, 0);
    drop(read_tx);
    let after = store::load_state(&pool_a, 1).await.unwrap().unwrap();
    assert_eq!(after.published_generation, 7);
}

#[tokio::test]
async fn immediate_lease_transaction_waits_instead_of_busy_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("wal-immediate.db").display());
    let pool_a = open_database(&url).await.unwrap();
    let wal_mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&pool_a)
        .await
        .unwrap();
    assert_eq!(wal_mode.to_ascii_lowercase(), "wal");
    let pool_b = open_database(&url).await.unwrap();
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let hold = pool_a.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let job_pool = pool_b.clone();
    let job_collection = collection.clone();
    let job_model = model.clone();
    let job = tokio::spawn(async move {
        store::acquire_lease(
            &job_pool,
            901_001,
            &job_collection,
            &job_model,
            store::SELECTOR_POLICY_VERSION,
            "tok",
            100,
        )
        .await
    });
    time::sleep(Duration::from_millis(50)).await;
    hold.commit().await.unwrap();
    let state = job.await.unwrap().unwrap();
    assert_eq!(state.owner_token, "tok");
}

#[tokio::test]
async fn ownership_is_single_flight_and_cancel_joins_before_release() {
    let chat_id = 900_001;
    let guard = ownership::try_acquire(chat_id).unwrap();
    assert!(ownership::try_acquire(chat_id).is_none());
    drop(guard);
    let ready = Arc::new(tokio::sync::Notify::new());
    let ready_job = Arc::clone(&ready);
    assert!(ownership::spawn_job(chat_id, async move |_token| {
        ready_job.notified().await;
    }));
    assert!(ownership::is_owned(chat_id));
    assert!(ownership::owned_chats().contains(&chat_id));
    assert!(!ownership::spawn_job(chat_id, async |_token| {}));
    assert!(ownership::cancel_and_join_with(chat_id, async {}).await);
    assert!(!ownership::is_owned(chat_id));
}

#[tokio::test]
async fn cancellation_cleanup_releases_lease_and_retires_pending() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let chat_id = 900_401;
    let _state = store::acquire_lease(
        &pool,
        chat_id,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        "tok",
        10,
    )
    .await
    .unwrap();
    let allocated = store::allocate_pending(&pool, chat_id, &[pending(1, "cancel")], 10)
        .await
        .unwrap();
    store::cancel_chat_work(&pool, chat_id, 20).await.unwrap();
    let state = store::load_state(&pool, chat_id).await.unwrap().unwrap();
    assert!(state.owner_token.is_empty());
    assert_eq!(state.lease_until, 0);
    let status: String = sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
        .bind(i64::try_from(allocated[0].point_id).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "retired");

    let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cleanup_flag = Arc::clone(&called);
    let job_id = 900_402;
    assert!(ownership::spawn_job(job_id, async move |_token| {
        std::future::pending::<()>().await;
    }));
    assert!(
        ownership::cancel_and_join_with(job_id, async move {
            cleanup_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        })
        .await
    );
    assert!(called.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!ownership::is_owned(job_id));
}

#[tokio::test]
async fn discovery_includes_dirty_empty_and_unowned_tail_chats() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let mut guards = Vec::new();
    for chat_id in 900_101..=900_106 {
        let _state = store::acquire_lease(
            &pool,
            chat_id,
            &collection,
            &model,
            store::SELECTOR_POLICY_VERSION,
            "tok",
            10,
        )
        .await
        .unwrap();
        if chat_id <= 900_104 {
            guards.push(ownership::try_acquire(chat_id).unwrap());
        }
    }
    let found = chat_selector_index::chats_needing_index(&pool)
        .await
        .unwrap();
    assert!(found.contains(&900_105), "{found:?}");
    assert!(found.contains(&900_106), "{found:?}");
    assert!(
        found.iter().all(|chat| !(900_101..=900_104).contains(chat)),
        "{found:?}"
    );
    drop(guards);
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM chat_selector_state WHERE chat_id BETWEEN 900101 AND 900106")
            .execute(&pool)
            .await
            .unwrap();

    let tail_chat = 900_201;
    let _state = store::acquire_lease(
        &pool,
        tail_chat,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        "tok",
        10,
    )
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET dirty = 0, snapshot_ready = 1, snapshot_max_id = 1 WHERE chat_id = ?",
    )
    .bind(tail_chat)
    .execute(&pool)
    .await
    .unwrap();
    insert_message(&pool, 1, tail_chat, 10, "ann", "user", "one", 10).await;
    insert_message(&pool, 2, tail_chat, 10, "ann", "user", "two", 20).await;
    let found = chat_selector_index::chats_needing_index(&pool)
        .await
        .unwrap();
    assert!(found.contains(&tail_chat), "{found:?}");
    let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_selector_state WHERE chat_id = ?")
        .bind(tail_chat)
        .execute(&pool)
        .await
        .unwrap();

    let missing_chat = 900_301;
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chats (chat_id, title, kind, updated_at) VALUES (?, 'x', 'group', 1)",
    )
    .bind(missing_chat)
    .execute(&pool)
    .await
    .unwrap();
    insert_message(&pool, 100, missing_chat, 10, "ann", "user", "one", 10).await;
    let found = chat_selector_index::chats_needing_index(&pool)
        .await
        .unwrap();
    assert!(found.contains(&missing_chat), "{found:?}");
}

#[tokio::test]
async fn discovery_includes_negative_clean_tail_and_missing_without_chats_row() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let negative_chat = -100;
    let _state = store::acquire_lease(
        &pool,
        negative_chat,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        "tok",
        10,
    )
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET dirty = 0, snapshot_ready = 1, snapshot_max_id = NULL \
         WHERE chat_id = ?",
    )
    .bind(negative_chat)
    .execute(&pool)
    .await
    .unwrap();
    insert_message(&pool, 1, negative_chat, 10, "ann", "user", "tail", 10).await;
    let missing_chat = 900_601;
    insert_message(&pool, 2, missing_chat, 10, "ann", "user", "history", 10).await;
    let mut seen = HashSet::new();
    for _ in 0..12 {
        for chat_id in chat_selector_index::chats_needing_index(&pool)
            .await
            .unwrap()
        {
            let _: bool = seen.insert(chat_id);
        }
    }
    assert!(seen.contains(&negative_chat), "{seen:?}");
    assert!(seen.contains(&missing_chat), "{seen:?}");
}

#[tokio::test]
async fn discovery_rotates_urgent_and_missing_past_page_cap() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    for offset in 0_i64..70 {
        let chat_id = 910_000 + offset;
        insert_message(
            &pool,
            offset.saturating_add(1),
            chat_id,
            10,
            "ann",
            "user",
            "eligible",
            10,
        )
        .await;
    }
    for offset in 0_i64..6 {
        let chat_id = 920_000 + offset;
        let _state: StateRow = store::acquire_lease(
            &pool,
            chat_id,
            &collection,
            &model,
            store::SELECTOR_POLICY_VERSION,
            "tok",
            10,
        )
        .await
        .unwrap();
    }
    let mut seen = HashSet::new();
    for _ in 0..40 {
        for chat_id in chat_selector_index::chats_needing_index(&pool)
            .await
            .unwrap()
        {
            let _: bool = seen.insert(chat_id);
        }
    }
    for offset in 0_i64..70 {
        assert!(seen.contains(&(910_000 + offset)), "missing {offset}");
    }
    for offset in 0_i64..6 {
        assert!(seen.contains(&(920_000 + offset)), "urgent {offset}");
    }
}

#[tokio::test]
async fn prepare_rows_nonmonotonic_horizon_matches_frozen_policy_hashes() {
    let (_dir, pool) = test_pool().await;
    insert_message(&pool, 1, 1, 10, "ann", "user", "prior", 50).await;
    insert_message(&pool, 2, 1, 10, "ann", "user", "old", 10).await;
    insert_message(&pool, 3, 1, 10, "ann", "user", "new", 100).await;
    let horizon = chat_horizon::load_horizon(&pool, 1, 2, 1024 * 1024)
        .await
        .unwrap();
    let horizon_ids: Vec<i64> = horizon.iter().map(|row| row.id).collect();
    assert_eq!(horizon_ids, vec![2, 3]);
    let prepared = chat_selector_index::prepare_rows(&pool, 1, horizon)
        .await
        .unwrap();
    assert_eq!(prepared.len(), 2);
    let full_rows = vec![(1_i64, "prior", 50_i64), (2, "old", 10), (3, "new", 100)];
    let window_rows: Vec<chat_selector_policy::WindowRow> = full_rows
        .iter()
        .map(|(id, text, created_at)| chat_selector_policy::WindowRow {
            id: *id,
            created_at: *created_at,
            text: (*text).to_owned(),
        })
        .collect();
    for row in &prepared {
        let source = window_rows
            .iter()
            .find(|candidate| candidate.id == row.row.id)
            .unwrap();
        let expected = chat_selector_policy::build_window(source, &window_rows);
        assert_eq!(row.singleton, expected.singleton);
        assert_eq!(row.window, expected.window);
        assert_eq!(row.singleton_sha256, sha256_hex(&expected.singleton));
        assert_eq!(row.window_sha256, sha256_hex(&expected.window));
    }
    assert_eq!(prepared[1].window, "prior\nold\nnew");
}

#[tokio::test]
async fn prepare_rows_bounded_prior_scan_fails_closed_on_overflow() {
    let (_dir, pool) = test_pool().await;
    insert_message(&pool, 1, 1, 10, "ann", "user", "valid old", 10).await;
    for id in 2_i64..=65 {
        insert_message(&pool, id, 1, 10, "ann", "user", "future", 200).await;
    }
    let horizon = vec![CanonicalRow {
        id: 100,
        author_id: 10,
        author_name: "ann".to_owned(),
        created_at: 100,
        telegram_message_id: None,
        text: "source".to_owned(),
    }];
    let error = chat_selector_index::prepare_rows(&pool, 1, horizon)
        .await
        .unwrap_err();
    assert_eq!(error, "selector_prior_overflow");
}

#[test]
fn selector_embedding_batch_never_exceeds_configured_bound() {
    assert_eq!(chat_selector_index::selector_rows_per_batch(1), 1);
    assert_eq!(chat_selector_index::selector_rows_per_batch(2), 1);
    assert_eq!(chat_selector_index::selector_rows_per_batch(3), 1);
    assert_eq!(chat_selector_index::selector_rows_per_batch(4), 2);
    assert_eq!(chat_selector_index::selector_rows_per_batch(5), 2);
    assert_eq!(chat_selector_index::selector_rows_per_batch(17), 8);
    assert_eq!(chat_selector_index::selector_rows_per_batch(32), 8);
    assert_eq!(chat_selector_index::selector_rows_per_batch(33), 8);
    assert_eq!(chat_selector_index::selector_rows_per_batch(384), 8);
    for batch in 2..=384_usize {
        let rows = chat_selector_index::selector_rows_per_batch(batch);
        assert!(rows >= 1);
        assert!(rows.saturating_mul(2) <= batch);
        assert!(rows.saturating_mul(2) <= 16);
    }
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn selector_index_embeds_all_rows_in_capped_batches() {
    let (_dir, pool) = test_pool().await;
    for id in 1_i64..=20 {
        insert_message(&pool, id, 1, 10, "ann", "user", &format!("row {id}"), id).await;
    }
    let embed = mock_server(vec![
        embeddings_body(&vec![axis(0); 16]),
        embeddings_body(&vec![axis(0); 16]),
        embeddings_body(&vec![axis(0); 8]),
    ])
    .await;
    let qdrant_server = mock_server(vec!["{}".to_owned(); 3]).await;
    let collection = store::selector_collection_name();
    let qdrant = QdrantClient::new(
        qdrant_server.url.clone(),
        collection,
        Duration::from_secs(2),
        1024 * 1024,
    );
    qdrant.cache_selector_ready(DIM);
    let mut chat = ChatConfig::new(
        embed.url.clone(),
        "key".into(),
        "test".into(),
        embed.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.selector_qdrant = Some(qdrant.clone());
    let outcome = chat_selector_index::index_chat_job(&chat, &pool, &qdrant, 1, "tok", 1000)
        .await
        .unwrap();
    assert_eq!(outcome.changed, 20);
    assert_eq!(outcome.pending, 20);
    assert!(outcome.published);
    let active = store::load_active(&pool, 1).await.unwrap();
    assert_eq!(active.len(), 20);
    {
        let requests = embed.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let sizes: Vec<usize> = requests
            .iter()
            .map(|request| body_of(request)["input"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, vec![16, 16, 8]);
        drop(requests);
    }
    {
        let requests = qdrant_server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let counts: Vec<usize> = requests
            .iter()
            .map(|request| body_of(request)["points"].as_array().unwrap().len())
            .collect();
        assert_eq!(counts, vec![8, 8, 4]);
        drop(requests);
    }
    embed.task.abort();
    qdrant_server.task.abort();
}

/// # Panics
///
/// Panics when a mock request or assertion fails.
#[tokio::test]
async fn selector_index_waits_for_shared_bulk_gate() {
    let (_dir, pool) = test_pool().await;
    insert_message(&pool, 1, 1, 10, "ann", "user", "row", 10).await;
    let embed = timed_mock_server(vec![
        (Duration::from_millis(500), embeddings_body(&[axis(0)])),
        (Duration::ZERO, embeddings_body(&[axis(0), axis(1)])),
    ])
    .await;
    let qdrant_server = mock_server(vec!["{}".to_owned()]).await;
    let collection = store::selector_collection_name();
    let qdrant = QdrantClient::new(
        qdrant_server.url.clone(),
        collection,
        Duration::from_secs(2),
        1024 * 1024,
    );
    qdrant.cache_selector_ready(DIM);
    let mut chat = ChatConfig::new(
        embed.url.clone(),
        "key".into(),
        "test".into(),
        embed.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.selector_qdrant = Some(qdrant.clone());
    let holder_chat = chat.clone();
    let holder =
        tokio::spawn(async move { embed_texts_bulk(&holder_chat, &["held".to_owned()]).await });
    wait_for_requests(&embed, 1).await;
    let job_chat = chat.clone();
    let job_pool = pool.clone();
    let job_qdrant = qdrant.clone();
    let job = tokio::spawn(async move {
        chat_selector_index::index_chat_job(&job_chat, &job_pool, &job_qdrant, 1, "tok", 1000).await
    });
    time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        embed.requests.lock().unwrap().len(),
        1,
        "selector embedding bypassed the shared bulk gate"
    );
    assert_eq!(holder.await.unwrap().unwrap().len(), 1);
    let outcome = job.await.unwrap().unwrap();
    assert!(outcome.published);
    assert_eq!(embed.requests.lock().unwrap().len(), 2);
    assert_eq!(store::load_active(&pool, 1).await.unwrap().len(), 1);
    embed.task.abort();
    qdrant_server.task.abort();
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

#[test]
fn orphan_sweep_page_size_fits_minimum_response_cap() {
    let page = chat_selector_gc::sweep_page_size(64 * 1024);
    assert!((16..=128).contains(&page));
    assert!(page * 600 <= 64 * 1024);
    assert_eq!(chat_selector_gc::sweep_page_size(64 * 1024 * 1024), 128);
}

#[tokio::test]
async fn collection_rebuild_resets_active_mapping_and_retires_allocations() {
    let (_dir, pool) = test_pool().await;
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let chat_id = 900_501;
    let state = store::acquire_lease(
        &pool,
        chat_id,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        "tok",
        10,
    )
    .await
    .unwrap();
    let allocated = store::allocate_pending(&pool, chat_id, &[pending(1, "r1")], 10)
        .await
        .unwrap();
    let hashes = vec![horizon(1, "r1")];
    let request = publish::PublishRequest {
        chat_id,
        token: "tok",
        observed_dirty_generation: state.dirty_generation,
        observed_published_generation: state.published_generation,
        collection: &collection,
        model: &model,
        policy_version: store::SELECTOR_POLICY_VERSION,
        horizon: &hashes,
        pending: &allocated,
        now: 11,
    };
    publish::publish_delta(&pool, &request).await.unwrap();
    let old_point = allocated[0].point_id;
    assert!(!store::load_active(&pool, chat_id).await.unwrap().is_empty());
    let old_status: String =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
            .bind(i64::try_from(old_point).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_status, "active");

    store::mark_all_for_rebuild(&pool, 14).await.unwrap();
    let after = store::load_state(&pool, chat_id).await.unwrap().unwrap();
    assert!(after.dirty);
    assert!(!after.snapshot_ready);
    assert!(after.owner_token.is_empty());
    assert!(store::load_active(&pool, chat_id).await.unwrap().is_empty());
    let retired_status: String =
        sqlx::query_scalar("SELECT status FROM selector_point_alloc WHERE id = ?")
            .bind(i64::try_from(old_point).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retired_status, "retired");
    let fresh = store::allocate_pending(&pool, chat_id, &[pending(1, "r2")], 15)
        .await
        .unwrap();
    assert!(fresh[0].point_id > old_point);
}
