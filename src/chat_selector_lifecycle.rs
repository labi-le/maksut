//! Background selector lifecycle, collection recovery, and cancellation.

use crate::chat_selector_index::{chats_needing_index, index_chat_job};
use crate::chat_selector_ownership as ownership;
use crate::chat_selector_store as store;
use crate::qdrant::QdrantClient;
use crate::*;

/// Ensures the selector collection exists with durable rebuild before creation.
///
/// When the collection is absent, every selector chat is durably marked for
/// rebuild before Qdrant creates the collection. A failed mark leaves the
/// collection absent so the obligation retries on the next tick/job; readiness
/// is cached only after the mark and creation both succeed.
///
/// # Errors
///
/// Returns a collection, dimension, or database failure string.
pub(crate) async fn ensure_selector_collection(
    pool: &SqlitePool,
    client: &QdrantClient,
    dim: usize,
    now: i64,
) -> Result<bool, String> {
    let effective_dim = if dim != 0 {
        dim
    } else {
        config().memory.embedding_dim
    };
    if client.selector_ready_cached(effective_dim) {
        return Ok(false);
    }
    if client.selector_collection_exists(effective_dim).await? {
        return Ok(false);
    }
    store::mark_all_for_rebuild(pool, now).await?;
    client.create_selector_collection(effective_dim).await?;
    client.cache_selector_ready(effective_dim);
    Ok(true)
}

/// Runs one owned job after acquiring the SQLite lease.
///
/// # Errors
///
/// Returns a collection, lease, or database failure string.
pub(crate) async fn prepare_collection_state(
    pool: &SqlitePool,
    client: &QdrantClient,
    chat_id: i64,
    token: &str,
    now: i64,
    state: &store::StateRow,
) -> Result<store::StateRow, String> {
    let dim = config().memory.embedding_dim;
    if ensure_selector_collection(pool, client, dim, now).await? {
        let model = store::selector_embedding_model();
        let collection = store::selector_collection_name();
        store::acquire_lease(
            pool,
            chat_id,
            &collection,
            &model,
            store::SELECTOR_POLICY_VERSION,
            token,
            now,
        )
        .await
    } else {
        Ok(state.clone())
    }
}

/// Cancels and joins every locally owned selector job with lease cleanup.
async fn cancel_owned_jobs(cfg: &Settings) {
    for chat_id in ownership::owned_chats() {
        let cleanup_pool = cfg.database.clone();
        let cleanup_now = unix_now();
        let _cancelled: bool = ownership::cancel_and_join_with(chat_id, async move {
            if let Err(reason) = store::cancel_chat_work(&cleanup_pool, chat_id, cleanup_now).await
            {
                tracing::warn!(reason = %reason, "selector cancellation cleanup failed");
            }
        })
        .await;
    }
}

/// Ensures the selector collection exists and marks rebuilds after recreation.
pub(crate) async fn ensure_collection_for_tick(cfg: &Settings, client: &QdrantClient) -> bool {
    match ensure_selector_collection(
        &cfg.database,
        client,
        config().memory.embedding_dim,
        unix_now(),
    )
    .await
    {
        Ok(_created) => true,
        Err(reason) => {
            tracing::warn!(reason = %reason, "selector collection ensure failed");
            false
        }
    }
}

/// Background selector maintenance loop.
pub(crate) async fn selector_indexer(cfg: Arc<Settings>) -> ! {
    if let Err(reason) = store::recover_pending(&cfg.database, unix_now()).await {
        tracing::warn!(reason = %reason, "selector pending recovery failed");
    }
    loop {
        selector_index_tick(&cfg).await;
        time::sleep(Duration::from_secs(
            config().memory.embedding_interval_secs.max(10),
        ))
        .await;
    }
}

/// Runs one bounded background selector tick.
pub(crate) async fn selector_index_tick(cfg: &Settings) {
    if !config().memory.chat_search_selector {
        cancel_owned_jobs(cfg).await;
        return;
    }
    let Some(chat) = cfg.chat.as_ref() else {
        return;
    };
    if !chat_embeddings::enabled() || config().memory.embedding_dim == 0 {
        return;
    }
    let Some(client) = chat
        .selector_qdrant
        .clone()
        .or_else(store::selector_client_from_config)
    else {
        return;
    };
    if !ensure_collection_for_tick(cfg, &client).await {
        return;
    }
    let chat_ids = match chats_needing_index(&cfg.database).await {
        Ok(ids) => ids,
        Err(reason) => {
            tracing::warn!(reason = %reason, "selector chat discovery failed");
            return;
        }
    };
    for chat_id in chat_ids {
        let job_chat = chat.clone();
        let job_pool = cfg.database.clone();
        let job_client = client.clone();
        let _spawned: bool = ownership::spawn_job(chat_id, move |token| {
            run_spawned_job(job_chat, job_pool, job_client, chat_id, token)
        });
    }
    chat_selector_gc::maintenance_tick(cfg, &client, unix_now()).await;
}

/// Runs one spawned job and logs only its static failure reason.
async fn run_spawned_job(
    chat: ChatConfig,
    pool: SqlitePool,
    client: QdrantClient,
    chat_id: i64,
    token: String,
) {
    if let Err(reason) = index_chat_job(&chat, &pool, &client, chat_id, &token, unix_now()).await {
        tracing::warn!(chat_id, reason = %reason, "selector index job failed");
    }
}
