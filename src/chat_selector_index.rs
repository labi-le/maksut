//! Per-chat selector delta indexer, publication, and background loop.

use crate::chat_embeddings::{embed_texts_bulk, unit_vector};
use crate::chat_horizon::CanonicalRow;
use crate::chat_selector_policy::{self as policy, WindowRow};
use crate::chat_selector_publish::{PublishRequest, publish_delta};
use crate::chat_selector_store::{
    self as store, HorizonHash, PendingInput, PendingPoint, StateRow,
};
use crate::qdrant::QdrantClient;
use crate::qdrant_selector::SelectorPoint;
use crate::*;
use serde_json::json;

/// Result counts of one selector index job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct JobOutcome {
    /// Changed or new rows allocated for embedding.
    pub changed: usize,
    /// Pending point ids allocated.
    pub pending: usize,
    /// Whether a publication transaction committed.
    pub published: bool,
}

/// Inputs captured for one selector job.
struct JobContext<'job> {
    /// Chat client.
    chat: &'job ChatConfig,
    /// SQLite pool.
    pool: &'job SqlitePool,
    /// Selector collection client.
    client: &'job QdrantClient,
    /// Chat id.
    chat_id: i64,
    /// Ownership token.
    token: &'job str,
    /// State observed before the job.
    state: &'job StateRow,
    /// Collection name.
    collection: String,
    /// Embedding model.
    model: String,
    /// Configured dimension.
    dim: usize,
    /// Job timestamp.
    now: i64,
}

/// One horizon row with both derived inputs and hashes.
#[derive(Debug)]
pub(crate) struct PreparedRow {
    /// Canonical SQLite row.
    pub row: CanonicalRow,
    /// Singleton embedding input.
    pub singleton: String,
    /// Window embedding input.
    pub window: String,
    /// Singleton input hash.
    pub singleton_sha256: String,
    /// Window input hash.
    pub window_sha256: String,
}

/// One computed delta for publication.
struct DeltaPlan {
    /// Changed or new rows needing fresh point ids.
    pending_inputs: Vec<PendingInput>,
    /// Complete horizon hashes.
    horizon_hashes: Vec<HorizonHash>,
    /// Whether the job can skip publication.
    clean_noop: bool,
}

/// Computes the pending delta and whether publication can be skipped.
fn plan_delta(
    prepared: &[PreparedRow],
    active: &[store::ActiveRow],
    state: &StateRow,
) -> DeltaPlan {
    let active_by_id: HashMap<i64, &store::ActiveRow> =
        active.iter().map(|row| (row.message_id, row)).collect();
    let mut pending_inputs = Vec::new();
    for row in prepared {
        let unchanged = active_by_id.get(&row.row.id).is_some_and(|old| {
            old.singleton_sha256 == row.singleton_sha256 && old.window_sha256 == row.window_sha256
        });
        if !unchanged {
            pending_inputs.push(PendingInput {
                message_id: row.row.id,
                singleton_sha256: row.singleton_sha256.clone(),
                window_sha256: row.window_sha256.clone(),
            });
        }
    }
    let horizon_hashes: Vec<HorizonHash> = prepared
        .iter()
        .map(|row| HorizonHash {
            message_id: row.row.id,
            singleton_sha256: row.singleton_sha256.clone(),
            window_sha256: row.window_sha256.clone(),
        })
        .collect();
    let snapshot_min = prepared.first().map(|row| row.row.id);
    let snapshot_max = prepared.last().map(|row| row.row.id);
    let clean_noop = !state.dirty
        && state.snapshot_ready
        && state.snapshot_min_id == snapshot_min
        && state.snapshot_max_id == snapshot_max
        && pending_inputs.is_empty()
        && active.len() == prepared.len();
    DeltaPlan {
        pending_inputs,
        horizon_hashes,
        clean_noop,
    }
}

/// Runs one selector index job under already-held local ownership.
///
/// # Errors
///
/// Returns a lease, embedding, Qdrant, CAS, or database failure reason.
pub(crate) async fn index_chat_job(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
    chat_id: i64,
    token: &str,
    now: i64,
) -> Result<JobOutcome, String> {
    let model = store::selector_embedding_model();
    let collection = store::selector_collection_name();
    let dim = config().memory.embedding_dim;
    if model.is_empty() || dim == 0 {
        return Err("selector_not_configured".into());
    }
    let state = store::acquire_lease(
        pool,
        chat_id,
        &collection,
        &model,
        store::SELECTOR_POLICY_VERSION,
        token,
        now,
    )
    .await?;
    let context = JobContext {
        chat,
        pool,
        client,
        chat_id,
        token,
        state: &state,
        collection,
        model,
        dim,
        now,
    };
    let result = run_owned_job(&context).await;
    if let Err(reason) = store::release_lease(pool, chat_id, token, unix_now()).await {
        tracing::warn!(reason = %reason, "selector lease release failed");
    }
    result
}

/// Runs one owned job after acquiring the SQLite lease.
///
/// # Errors
///
/// Returns a collection, horizon, embedding, Qdrant, CAS, or database failure.
async fn run_owned_job(context: &JobContext<'_>) -> Result<JobOutcome, String> {
    let JobContext {
        chat,
        pool,
        client,
        chat_id,
        token,
        state: _,
        collection,
        model,
        dim,
        now,
    } = context;
    let current_state = chat_selector_lifecycle::prepare_collection_state(
        pool,
        client,
        *chat_id,
        token,
        *now,
        context.state,
    )
    .await?;
    let horizon = chat_horizon::load_horizon(
        pool,
        *chat_id,
        config().memory.chat_search_window_rows,
        config().memory.chat_search_window_bytes,
    )
    .await?;
    let prepared = prepare_rows(pool, *chat_id, horizon).await?;
    let active = store::load_active(pool, *chat_id).await?;
    let DeltaPlan {
        pending_inputs,
        horizon_hashes,
        clean_noop,
    } = plan_delta(&prepared, &active, &current_state);
    if clean_noop {
        return Ok(JobOutcome::default());
    }
    let pending = store::allocate_pending(pool, *chat_id, &pending_inputs, *now).await?;
    let write_result =
        write_pending(chat, client, *chat_id, model, *dim, &pending, &prepared).await;
    if let Err(reason) = write_result {
        let ids: Vec<u64> = pending.iter().map(|point| point.point_id).collect();
        if let Err(cleanup) = store::retire_pending_ids(pool, &ids, *now).await {
            tracing::warn!(reason = %cleanup, "selector pending cleanup failed");
        }
        return Err(reason);
    }
    let request = PublishRequest {
        chat_id: *chat_id,
        token,
        observed_dirty_generation: current_state.dirty_generation,
        observed_published_generation: current_state.published_generation,
        collection,
        model,
        policy_version: store::SELECTOR_POLICY_VERSION,
        horizon: &horizon_hashes,
        pending: &pending,
        now: *now,
    };
    publish_delta(pool, &request).await?;
    let outcome = JobOutcome {
        changed: pending_inputs.len(),
        pending: pending.len(),
        published: true,
    };
    tracing::debug!(
        chat_id = *chat_id,
        changed = outcome.changed,
        pending = outcome.pending,
        horizon_rows = prepared.len(),
        "selector index published"
    );
    Ok(outcome)
}

/// Builds window inputs and hashes for a canonical horizon.
///
/// Pre-horizon rows are loaded once under an explicit row cap and prefix
/// truncation; if a non-monotonic source needs context beyond that bounded
/// scan, preparation fails closed with `selector_prior_overflow` instead of
/// persisting a divergent window hash.
///
/// # Errors
///
/// Returns a database or prior-overflow failure string.
pub(crate) async fn prepare_rows(
    pool: &SqlitePool,
    chat_id: i64,
    horizon: Vec<CanonicalRow>,
) -> Result<Vec<PreparedRow>, String> {
    let mut all_rows =
        Vec::with_capacity(horizon.len().saturating_add(chat_horizon::PRIOR_SCAN_LIMIT));
    let mut prior_complete = true;
    if let Some(first) = horizon.first() {
        let prior = chat_horizon::load_pre_horizon_scan(
            pool,
            chat_id,
            first.id,
            chat_horizon::PRIOR_SCAN_LIMIT,
        )
        .await?;
        prior_complete = prior.complete;
        all_rows.extend(prior.rows);
    }
    all_rows.extend(horizon.iter().cloned());
    let window_rows: Vec<WindowRow> = all_rows
        .iter()
        .map(|row| WindowRow {
            id: row.id,
            created_at: row.created_at,
            text: row.text.clone(),
        })
        .collect();
    let mut prepared = Vec::with_capacity(horizon.len());
    for row in horizon {
        if !prior_complete && !prior_context_complete(&all_rows, row.id, row.created_at) {
            return Err("selector_prior_overflow".into());
        }
        let window_row = WindowRow {
            id: row.id,
            created_at: row.created_at,
            text: row.text.clone(),
        };
        let inputs = policy::build_window(&window_row, &window_rows);
        let singleton_sha256 = policy::sha256_hex(&inputs.singleton);
        let window_sha256 = policy::sha256_hex(&inputs.window);
        prepared.push(PreparedRow {
            row,
            singleton: inputs.singleton,
            window: inputs.window,
            singleton_sha256,
            window_sha256,
        });
    }
    Ok(prepared)
}

/// Whether frozen context selection for one source is complete within loaded rows.
fn prior_context_complete(all_rows: &[CanonicalRow], source_id: i64, source_created: i64) -> bool {
    let mut chosen = 0_usize;
    let mut used = 0_usize;
    for other in all_rows.iter().rev() {
        if other.id >= source_id {
            continue;
        }
        if other.created_at > source_created {
            continue;
        }
        if chosen >= policy::MAX_CONTEXT_ROWS {
            return true;
        }
        let length = other.text.chars().take(policy::CONTEXT_ROW_CHARS).count();
        if used.saturating_add(length) > policy::CONTEXT_MAX_CHARS {
            return true;
        }
        used = used.saturating_add(length);
        chosen = chosen.saturating_add(1);
    }
    chosen >= policy::MAX_CONTEXT_ROWS
}

/// Embeds pending rows and upserts both named vectors in bounded chunks.
///
/// # Errors
///
/// Returns an embedding, dimension, or Qdrant failure string.
async fn write_pending(
    chat: &ChatConfig,
    client: &QdrantClient,
    chat_id: i64,
    model: &str,
    dim: usize,
    pending: &[PendingPoint],
    prepared: &[PreparedRow],
) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }
    let prepared_by_id: HashMap<i64, &PreparedRow> =
        prepared.iter().map(|row| (row.row.id, row)).collect();
    let batch = config().memory.embedding_batch.max(1);
    if batch == 1 {
        for point in pending {
            let row = prepared_by_id
                .get(&point.message_id)
                .ok_or_else(|| "selector_prepare_missing".to_owned())?;
            let singleton = embed_single(chat, &row.singleton, dim).await?;
            let context = embed_single(chat, &row.window, dim).await?;
            let built = selector_point(point, row, chat_id, model, singleton, context);
            client.upsert_selector(&[built]).await?;
        }
        return Ok(());
    }
    let chunk_rows = selector_rows_per_batch(batch);
    for chunk in pending.chunks(chunk_rows) {
        let mut texts = Vec::with_capacity(chunk.len().saturating_mul(2));
        for point in chunk {
            let row = prepared_by_id
                .get(&point.message_id)
                .ok_or_else(|| "selector_prepare_missing".to_owned())?;
            texts.push(row.singleton.clone());
            texts.push(row.window.clone());
        }
        let vectors = embed_texts_bulk(chat, &texts).await?;
        if vectors.len() != chunk.len().saturating_mul(2) {
            return Err("selector_embedding_count".into());
        }
        let mut points = Vec::with_capacity(chunk.len());
        for (point, pair) in chunk.iter().zip(vectors.chunks(2)) {
            let row = prepared_by_id
                .get(&point.message_id)
                .ok_or_else(|| "selector_prepare_missing".to_owned())?;
            let Some(singleton) = pair.first().cloned().and_then(unit_vector) else {
                return Err("selector_embedding_vector".into());
            };
            let Some(context) = pair.get(1).cloned().and_then(unit_vector) else {
                return Err("selector_embedding_vector".into());
            };
            if singleton.len() != dim || context.len() != dim {
                return Err("selector_embedding_dimension".into());
            }
            points.push(selector_point(
                point, row, chat_id, model, singleton, context,
            ));
        }
        client.upsert_selector(&points).await?;
    }
    Ok(())
}

/// Maximum selector rows embedded together, at two texts per row.
pub(crate) const SELECTOR_MAX_BATCH_ROWS: usize = 8;

/// Number of selector rows embedded together for a configured batch size.
pub(crate) const fn selector_rows_per_batch(batch: usize) -> usize {
    let rows = if batch <= 2 {
        1
    } else {
        match batch.checked_shr(1) {
            Some(value) => value,
            None => 1,
        }
    };
    if rows > SELECTOR_MAX_BATCH_ROWS {
        SELECTOR_MAX_BATCH_ROWS
    } else {
        rows
    }
}

/// Embeds one selector text and validates the single unit vector.
///
/// # Errors
///
/// Returns an embedding, count, vector, or dimension failure string.
async fn embed_single(chat: &ChatConfig, text: &str, dim: usize) -> Result<Vec<f32>, String> {
    let vectors = embed_texts_bulk(chat, &[text.to_owned()]).await?;
    if vectors.len() != 1 {
        return Err("selector_embedding_count".into());
    }
    let vector = vectors
        .into_iter()
        .next()
        .and_then(unit_vector)
        .ok_or_else(|| "selector_embedding_vector".to_owned())?;
    if vector.len() != dim {
        return Err("selector_embedding_dimension".into());
    }
    Ok(vector)
}

/// Builds one named-vector selector point payload.
fn selector_point(
    point: &PendingPoint,
    row: &PreparedRow,
    chat_id: i64,
    model: &str,
    singleton: Vec<f32>,
    context: Vec<f32>,
) -> SelectorPoint {
    SelectorPoint {
        id: point.point_id,
        singleton,
        context,
        payload: json!({
            "kind": store::SELECTOR_KIND,
            "index_version": store::SELECTOR_INDEX_VERSION,
            "policy_version": store::SELECTOR_POLICY_VERSION,
            "model": model,
            "chat_id": chat_id,
            "message_id": row.row.id,
            "telegram_message_id": row.row.telegram_message_id,
            "author_id": row.row.author_id,
            "created_at": row.row.created_at,
            "singleton_sha256": point.singleton_sha256,
            "window_sha256": point.window_sha256,
        }),
    }
}

/// Finds bounded chats with missing, dirty, or tail rows.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn chats_needing_index(pool: &SqlitePool) -> Result<Vec<i64>, String> {
    chat_selector_discovery::chats_needing_index(pool).await
}
