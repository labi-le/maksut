//! Bounded retired-id GC and orphan reconciliation for selector points.

use crate::chat_selector_ownership as ownership;
use crate::chat_selector_publish as publish;
use crate::chat_selector_store as store;
use crate::qdrant::{self, QdrantClient};
use crate::*;
use serde_json::json;
use std::sync::{LazyLock, Mutex};

/// Retired ids deleted in one GC pass.
const RETIRED_GC_BATCH: usize = 64;
/// Maximum scroll page size for the orphan sweep.
const SWEEP_MAX_PAGE_SIZE: usize = 128;

/// Derives a bounded scroll page size from the Qdrant response byte cap.
pub(crate) fn sweep_page_size(max_response_bytes: usize) -> usize {
    (max_response_bytes >> 10).clamp(16, SWEEP_MAX_PAGE_SIZE)
}
/// Maximum scroll pages read per sweep tick.
const SWEEP_MAX_PAGES: usize = 4;
/// Maximum explicit orphan deletes per sweep tick.
const SWEEP_MAX_DELETES: usize = 4;

/// Persistent scroll offset for bounded orphan sweeps.
static SWEEP_CURSOR: LazyLock<Mutex<Option<Value>>> = LazyLock::new(|| Mutex::new(None));

/// Whether Qdrant reported the selector collection missing.
fn is_missing_collection(reason: &str) -> bool {
    reason == "qdrant HTTP 404"
}

/// Deletes explicit retired point ids after Qdrant acknowledgement.
///
/// # Errors
///
/// Returns a Qdrant or database failure string.
pub(crate) async fn gc_retired(pool: &SqlitePool, client: &QdrantClient) -> Result<usize, String> {
    let ids = publish::retired_batch(pool, RETIRED_GC_BATCH).await?;
    if ids.is_empty() {
        return Ok(0);
    }
    match client.delete(&ids).await {
        Ok(()) => {}
        Err(reason) if is_missing_collection(&reason) => {}
        Err(reason) => return Err(reason),
    }
    publish::ack_retired_rows(pool, &ids).await?;
    Ok(ids.len())
}

/// Collects bounded orphan candidates over scroll pages.
///
/// # Errors
///
/// Returns a Qdrant or database failure string.
async fn collect_orphans(
    pool: &SqlitePool,
    client: &QdrantClient,
) -> Result<Vec<(u64, i64)>, String> {
    let filter = qdrant::filter(
        vec![qdrant::key_match("kind", json!(store::SELECTOR_KIND))],
        Vec::new(),
    );
    let page_size = sweep_page_size(client.max_response_bytes());
    let mut candidates: Vec<(u64, i64)> = Vec::new();
    for _page in 0..SWEEP_MAX_PAGES {
        let offset = SWEEP_CURSOR
            .lock()
            .ok()
            .and_then(|cursor| cursor.as_ref().cloned());
        let page = client
            .scroll_selector_page(filter.clone(), page_size, offset, false)
            .await?;
        let ids: Vec<u64> = page.hits.iter().map(|hit| hit.id).collect();
        let whitelisted = publish::whitelisted_ids(pool, &ids).await?;
        for hit in &page.hits {
            if whitelisted.contains(&hit.id) {
                continue;
            }
            let Some(chat_id) = hit.payload.get("chat_id").and_then(Value::as_i64) else {
                continue;
            };
            candidates.push((hit.id, chat_id));
            if candidates.len() >= SWEEP_MAX_DELETES {
                break;
            }
        }
        let next = page.next_offset.clone();
        if let Ok(mut cursor) = SWEEP_CURSOR.lock() {
            cursor.clone_from(&next);
        }
        if next.is_none() || candidates.len() >= SWEEP_MAX_DELETES {
            break;
        }
    }
    Ok(candidates)
}

/// Rechecks and deletes one orphan point id under per-chat ownership.
///
/// # Errors
///
/// Returns a Qdrant or database failure string.
async fn delete_orphan(
    pool: &SqlitePool,
    client: &QdrantClient,
    point_id: u64,
    chat_id: i64,
    now: i64,
) -> Result<bool, String> {
    if ownership::is_owned(chat_id) {
        return Ok(false);
    }
    let Some(guard) = ownership::try_acquire(chat_id) else {
        return Ok(false);
    };
    let state = store::load_state(pool, chat_id).await?;
    if state.is_some_and(|row| row.lease_until > now && !row.owner_token.is_empty()) {
        return Ok(false);
    }
    if publish::orphan_whitelisted(pool, point_id).await? {
        return Ok(false);
    }
    let deleted = match client.delete(&[point_id]).await {
        Ok(()) => true,
        Err(reason) if is_missing_collection(&reason) => false,
        Err(reason) => return Err(reason),
    };
    drop(guard);
    Ok(deleted)
}

/// Runs one bounded orphan sweep page window and deletes at most four orphans.
///
/// # Errors
///
/// Returns a Qdrant or database failure string.
pub(crate) async fn sweep_orphans(
    pool: &SqlitePool,
    client: &QdrantClient,
    now: i64,
) -> Result<usize, String> {
    let candidates = collect_orphans(pool, client).await?;
    let mut deletes = 0_usize;
    for (point_id, chat_id) in candidates {
        if deletes >= SWEEP_MAX_DELETES {
            break;
        }
        if delete_orphan(pool, client, point_id, chat_id, now).await? {
            deletes = deletes.saturating_add(1);
        }
    }
    Ok(deletes)
}

/// Runs one retired GC pass and logs its outcome.
async fn retired_tick(cfg: &Settings, client: &QdrantClient) {
    match gc_retired(&cfg.database, client).await {
        Ok(0) => {}
        Ok(count) => tracing::debug!(count, "selector retired points deleted"),
        Err(reason) => tracing::warn!(reason = %reason, "selector retired GC failed"),
    }
}

/// Runs one orphan sweep pass and logs its outcome.
async fn orphan_tick(cfg: &Settings, client: &QdrantClient, now: i64) {
    match sweep_orphans(&cfg.database, client, now).await {
        Ok(0) => {}
        Ok(count) => tracing::debug!(count, "selector orphan points deleted"),
        Err(reason) => tracing::warn!(reason = %reason, "selector orphan sweep failed"),
    }
}

/// Runs retired GC and one bounded orphan sweep tick.
pub(crate) async fn maintenance_tick(cfg: &Settings, client: &QdrantClient, now: i64) {
    retired_tick(cfg, client).await;
    orphan_tick(cfg, client, now).await;
}
