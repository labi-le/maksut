//! Atomic selector publication, forget activation, and GC row helpers.

use crate::chat_selector_store::{
    HorizonHash, PendingPoint, StateRow, db_error, load_active_in_tx, load_state_in_tx,
    placeholders, retire_pending_ids, state_matches,
};
use crate::*;
use sqlx::sqlite::SqliteQueryResult;
use sqlx::{Sqlite, Transaction};
use std::collections::HashSet;

/// Map of horizon hashes by message id.
type HorizonMap<'request> = HashMap<i64, &'request HorizonHash>;
/// Map of pending points by message id.
type PendingMap<'request> = HashMap<i64, &'request PendingPoint>;
/// Validated horizon and pending maps.
type PublishMaps<'request> = (HorizonMap<'request>, PendingMap<'request>);

/// Inputs for one atomic publication.
pub(crate) struct PublishRequest<'request> {
    /// Chat being published.
    pub chat_id: i64,
    /// Job ownership token.
    pub token: &'request str,
    /// Generation observed before embedding.
    pub observed_dirty_generation: i64,
    /// Published generation observed before embedding.
    pub observed_published_generation: i64,
    /// Collection name.
    pub collection: &'request str,
    /// Embedding model.
    pub model: &'request str,
    /// Policy version.
    pub policy_version: &'request str,
    /// Complete horizon hashes.
    pub horizon: &'request [HorizonHash],
    /// Pending points written to Qdrant.
    pub pending: &'request [PendingPoint],
    /// Publication timestamp.
    pub now: i64,
}

/// Validates ownership and generation before publication.
///
/// # Errors
///
/// Returns `"selector_snapshot_changed"` on stale ownership or generation.
fn validate_publish(state: &StateRow, request: &PublishRequest<'_>) -> Result<(), String> {
    if !state_matches(
        state,
        request.collection,
        request.model,
        request.policy_version,
    ) || state.owner_token != request.token
        || state.dirty_generation != request.observed_dirty_generation
        || state.published_generation != request.observed_published_generation
    {
        return Err("selector_snapshot_changed".into());
    }
    Ok(())
}

/// Builds validated horizon and pending maps for publication.
///
/// # Errors
///
/// Returns `"selector_publish_invalid"` on duplicate or mismatched rows.
fn build_publish_maps<'request>(
    request: &'request PublishRequest<'_>,
) -> Result<PublishMaps<'request>, String> {
    let horizon: HashMap<i64, &HorizonHash> = request
        .horizon
        .iter()
        .map(|row| (row.message_id, row))
        .collect();
    if horizon.len() != request.horizon.len() {
        return Err("selector_publish_invalid".into());
    }
    let mut pending: HashMap<i64, &PendingPoint> = HashMap::new();
    for row in request.pending {
        if pending.insert(row.message_id, row).is_some() {
            return Err("selector_publish_invalid".into());
        }
        match horizon.get(&row.message_id) {
            Some(target)
                if target.singleton_sha256 == row.singleton_sha256
                    && target.window_sha256 == row.window_sha256 => {}
            _ => return Err("selector_publish_invalid".into()),
        }
    }
    Ok((horizon, pending))
}

/// Retires replaced or removed active mappings and returns kept row ids.
///
/// # Errors
///
/// Returns a point-id range or database failure string.
async fn retire_changed_active(
    tx: &mut Transaction<'_, Sqlite>,
    request: &PublishRequest<'_>,
    horizon: &HorizonMap<'_>,
    pending: &PendingMap<'_>,
) -> Result<HashSet<i64>, String> {
    let active = load_active_in_tx(tx, request.chat_id).await?;
    let mut satisfied: HashSet<i64> = HashSet::new();
    for old in active {
        let pending_here = pending.contains_key(&old.message_id);
        let unchanged = !pending_here
            && horizon.get(&old.message_id).is_some_and(|target| {
                target.singleton_sha256 == old.singleton_sha256
                    && target.window_sha256 == old.window_sha256
            });
        if unchanged {
            let _: bool = satisfied.insert(old.message_id);
            continue;
        }
        let point_id = i64::try_from(old.point_id).map_err(|_error| "point id range".to_owned())?;
        let _: SqliteQueryResult = sqlx::query(
            "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? \
             WHERE id = ? AND status != 'retired'",
        )
        .bind(request.now)
        .bind(point_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db_error(&error))?;
        let _: SqliteQueryResult =
            sqlx::query("DELETE FROM selector_active WHERE chat_id = ? AND message_id = ?")
                .bind(request.chat_id)
                .bind(old.message_id)
                .execute(&mut **tx)
                .await
                .map_err(|error| db_error(&error))?;
    }
    Ok(satisfied)
}

/// Activates all pending points and adds them to the satisfied set.
///
/// # Errors
///
/// Returns a CAS, point-id range, or database failure string.
async fn activate_pending(
    tx: &mut Transaction<'_, Sqlite>,
    request: &PublishRequest<'_>,
    satisfied: &mut HashSet<i64>,
) -> Result<(), String> {
    for row in request.pending {
        let point_id = i64::try_from(row.point_id).map_err(|_error| "point id range".to_owned())?;
        let updated = sqlx::query(
            "UPDATE selector_point_alloc SET status = 'active', retired_at = NULL \
             WHERE id = ? AND chat_id = ? AND message_id = ? AND status = 'pending'",
        )
        .bind(point_id)
        .bind(request.chat_id)
        .bind(row.message_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db_error(&error))?;
        if updated.rows_affected() != 1 {
            return Err("selector_publish_cas".into());
        }
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO selector_active (chat_id, message_id, point_id) VALUES (?, ?, ?)",
        )
        .bind(request.chat_id)
        .bind(row.message_id)
        .bind(point_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| db_error(&error))?;
        let _: bool = satisfied.insert(row.message_id);
    }
    Ok(())
}

/// Applies selector publication inside one transaction.
///
/// # Errors
///
/// Returns a static CAS/invalid reason or a database failure string.
async fn publish_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    request: &PublishRequest<'_>,
) -> Result<(), String> {
    let Some(state) = load_state_in_tx(tx, request.chat_id).await? else {
        return Err("selector_snapshot_changed".into());
    };
    validate_publish(&state, request)?;
    let (horizon, pending) = build_publish_maps(request)?;
    let mut satisfied = retire_changed_active(tx, request, &horizon, &pending).await?;
    activate_pending(tx, request, &mut satisfied).await?;
    if satisfied.len() != horizon.len() {
        return Err("selector_publish_incomplete".into());
    }
    let snapshot_min = request.horizon.iter().map(|row| row.message_id).min();
    let snapshot_max = request.horizon.iter().map(|row| row.message_id).max();
    let updated = sqlx::query(
        "UPDATE chat_selector_state SET snapshot_min_id = ?, snapshot_max_id = ?, \
         snapshot_ready = 1, dirty = 0, published_generation = published_generation + 1, \
         updated_at = ? \
         WHERE chat_id = ? AND owner_token = ? AND dirty_generation = ?",
    )
    .bind(snapshot_min)
    .bind(snapshot_max)
    .bind(request.now)
    .bind(request.chat_id)
    .bind(request.token)
    .bind(request.observed_dirty_generation)
    .execute(&mut **tx)
    .await
    .map_err(|error| db_error(&error))?;
    if updated.rows_affected() != 1 {
        return Err("selector_snapshot_changed".into());
    }
    Ok(())
}

/// Publishes a delta atomically or retires its pending ids on CAS failure.
///
/// # Errors
///
/// Returns a static CAS/invalid reason or a database failure string.
pub(crate) async fn publish_delta(
    pool: &SqlitePool,
    request: &PublishRequest<'_>,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let result = publish_in_tx(&mut tx, request).await;
    match result {
        Ok(()) => tx.commit().await.map_err(|error| db_error(&error)),
        Err(reason) => {
            drop(tx);
            let ids: Vec<u64> = request.pending.iter().map(|row| row.point_id).collect();
            if let Err(cleanup) = retire_pending_ids(pool, &ids, request.now).await {
                tracing::warn!(reason = %cleanup, "selector publish pending cleanup failed");
            }
            Err(reason)
        }
    }
}

/// Marks a forgotten row retired inside the forget transaction.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn mark_forgotten_tx(
    tx: &mut Transaction<'_, Sqlite>,
    chat_id: i64,
    message_id: i64,
    now: i64,
) -> Result<bool, String> {
    let state = load_state_in_tx(tx, chat_id).await?;
    if state.is_none() {
        return Ok(false);
    }
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET dirty = 1, dirty_generation = dirty_generation + 1, \
         updated_at = ? WHERE chat_id = ?",
    )
    .bind(now)
    .bind(chat_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM selector_active WHERE chat_id = ? AND message_id = ?")
            .bind(chat_id)
            .bind(message_id)
            .execute(&mut **tx)
            .await
            .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? \
         WHERE chat_id = ? AND message_id = ? AND status IN ('pending', 'active')",
    )
    .bind(now)
    .bind(chat_id)
    .bind(message_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| db_error(&error))?;
    Ok(true)
}

/// Selects retired allocation ids for explicit GC.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn retired_batch(pool: &SqlitePool, limit: usize) -> Result<Vec<u64>, String> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM selector_point_alloc WHERE status = 'retired' ORDER BY id LIMIT ?",
    )
    .bind(i64::try_from(limit).map_err(|_error| "gc limit".to_owned())?)
    .fetch_all(pool)
    .await
    .map_err(|error| db_error(&error))?;
    rows.into_iter()
        .map(|id| u64::try_from(id).map_err(|_error| "point id range".to_owned()))
        .collect()
}

/// Removes acknowledged retired allocation rows without touching active/pending rows.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn ack_retired_rows(pool: &SqlitePool, ids: &[u64]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    for id in ids {
        let point_id = i64::try_from(*id).map_err(|_error| "point id range".to_owned())?;
        let _: SqliteQueryResult =
            sqlx::query("DELETE FROM selector_point_alloc WHERE id = ? AND status = 'retired'")
                .bind(point_id)
                .execute(&mut *tx)
                .await
                .map_err(|error| db_error(&error))?;
    }
    tx.commit().await.map_err(|error| db_error(&error))
}

/// Returns which of the given point ids are active or pending.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn whitelisted_ids(
    pool: &SqlitePool,
    ids: &[u64],
) -> Result<HashSet<u64>, String> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let placeholders = placeholders(ids.len());
    let sql = format!(
        "SELECT point_id FROM selector_active WHERE point_id IN ({placeholders}) \
         UNION \
         SELECT id FROM selector_point_alloc \
         WHERE status IN ('pending', 'active') AND id IN ({placeholders})"
    );
    let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql));
    for id in ids {
        query = query.bind(i64::try_from(*id).map_err(|_error| "point id range".to_owned())?);
    }
    for id in ids {
        query = query.bind(i64::try_from(*id).map_err(|_error| "point id range".to_owned())?);
    }
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|error| db_error(&error))?;
    rows.into_iter()
        .map(|id| u64::try_from(id).map_err(|_error| "point id range".to_owned()))
        .collect()
}

/// Rechecks inside one transaction whether a point id is active or pending.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn orphan_whitelisted(pool: &SqlitePool, point_id: u64) -> Result<bool, String> {
    let point = i64::try_from(point_id).map_err(|_error| "point id range".to_owned())?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let mapped: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM selector_active WHERE point_id = ? LIMIT 1")
            .bind(point)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| db_error(&error))?;
    if mapped.is_some() {
        return Ok(true);
    }
    let allocated: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM selector_point_alloc \
         WHERE id = ? AND status IN ('pending', 'active') LIMIT 1",
    )
    .bind(point)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| db_error(&error))?;
    Ok(allocated.is_some())
}
