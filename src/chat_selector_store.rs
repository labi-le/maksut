//! SQLite mapping, allocation, CAS publication, and recovery for selector points.

use crate::qdrant::QdrantClient;
use crate::*;
use core::iter::repeat_n;
use sqlx::sqlite::SqliteQueryResult;
use sqlx::{Sqlite, Transaction};

/// Payload kind for selector points.
pub(crate) const SELECTOR_KIND: &str = "chat_selector";
/// Default per-chat index lease duration in seconds.
pub(crate) const LEASE_SECS: i64 = 60;
/// Selector payload/index version.
pub(crate) const SELECTOR_INDEX_VERSION: &str = "chat-selector-v1";
/// Selector window policy version.
pub(crate) const SELECTOR_POLICY_VERSION: &str = "window-context-v1";

/// Configured selector collection, deriving the default when unset.
pub(crate) fn selector_collection_name() -> String {
    let configured = config().memory.selector_collection.trim();
    if !configured.is_empty() {
        return configured.to_owned();
    }
    format!(
        "{}_chat_selector_v1_{}",
        config().memory.qdrant_collection.trim(),
        config().memory.embedding_dim
    )
}

/// Configured embedding model shared by both selector vectors.
pub(crate) fn selector_embedding_model() -> String {
    config().memory.embedding_model.trim().to_owned()
}

/// Builds the selector collection client from current configuration.
pub(crate) fn selector_client_from_config() -> Option<QdrantClient> {
    let raw = config().memory.qdrant_url.trim();
    if raw.is_empty() {
        return None;
    }
    let base = Url::parse(raw).ok()?;
    Some(QdrantClient::new(
        base,
        selector_collection_name(),
        Duration::from_secs(config().memory.qdrant_timeout_secs.max(1)),
        config().memory.qdrant_max_response_bytes.max(64 * 1024),
    ))
}

/// One persisted selector state row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StateRow {
    /// Chat id.
    pub chat_id: i64,
    /// Collection name.
    pub collection: String,
    /// Embedding model name.
    pub model: String,
    /// Window policy version.
    pub policy_version: String,
    /// Oldest mapped row id.
    pub snapshot_min_id: Option<i64>,
    /// Newest mapped row id.
    pub snapshot_max_id: Option<i64>,
    /// Whether a snapshot has been published.
    pub snapshot_ready: bool,
    /// Whether a reconcile is pending.
    pub dirty: bool,
    /// Generation incremented by eligibility mutations.
    pub dirty_generation: i64,
    /// Generation incremented by publications.
    pub published_generation: i64,
    /// Current lease owner.
    pub owner_token: String,
    /// Lease expiry in unix seconds.
    pub lease_until: i64,
    /// Last state update.
    pub updated_at: i64,
}

/// Active mapping joined with allocation hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveRow {
    /// SQLite message id.
    pub message_id: i64,
    /// Qdrant point id.
    pub point_id: u64,
    /// Hash of the singleton input.
    pub singleton_sha256: String,
    /// Hash of the window input.
    pub window_sha256: String,
}

/// New pending allocation input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingInput {
    /// SQLite message id.
    pub message_id: i64,
    /// Hash of the singleton input.
    pub singleton_sha256: String,
    /// Hash of the window input.
    pub window_sha256: String,
}

/// Allocated pending point ready for a Qdrant write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPoint {
    /// SQLite message id.
    pub message_id: i64,
    /// Allocated monotonic point id.
    pub point_id: u64,
    /// Hash of the singleton input.
    pub singleton_sha256: String,
    /// Hash of the window input.
    pub window_sha256: String,
}

/// Hash snapshot for one horizon row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HorizonHash {
    /// SQLite message id.
    pub message_id: i64,
    /// Hash of the singleton input.
    pub singleton_sha256: String,
    /// Hash of the window input.
    pub window_sha256: String,
}

/// Tuple representation of one persisted state row.
type StateTuple = (
    i64,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
    i64,
    i64,
    i64,
    i64,
    String,
    i64,
    i64,
);

/// Formats a database failure string.
pub(crate) fn db_error(error: &sqlx::Error) -> String {
    format!("database: {error}")
}

/// Builds a comma-separated SQL placeholder list.
pub(crate) fn placeholders(count: usize) -> String {
    repeat_n("?", count).collect::<Vec<_>>().join(",")
}

/// Converts a persisted state tuple into a state row.
fn state_from_tuple(
    (
        chat_id,
        collection,
        model,
        policy_version,
        snapshot_min_id,
        snapshot_max_id,
        snapshot_ready,
        dirty,
        dirty_generation,
        published_generation,
        owner_token,
        lease_until,
        updated_at,
    ): StateTuple,
) -> StateRow {
    StateRow {
        chat_id,
        collection,
        model,
        policy_version,
        snapshot_min_id,
        snapshot_max_id,
        snapshot_ready: snapshot_ready != 0,
        dirty: dirty != 0,
        dirty_generation,
        published_generation,
        owner_token,
        lease_until,
        updated_at,
    }
}

/// Column list used by state selects.
const STATE_COLUMNS: &str = "chat_id, collection, model, policy_version, \
    snapshot_min_id, snapshot_max_id, snapshot_ready, dirty, \
    dirty_generation, published_generation, owner_token, lease_until, updated_at";

/// Reads one chat state row.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_state(
    pool: &SqlitePool,
    chat_id: i64,
) -> Result<Option<StateRow>, String> {
    let sql = format!("SELECT {STATE_COLUMNS} FROM chat_selector_state WHERE chat_id = ?");
    sqlx::query_as::<_, StateTuple>(sqlx::AssertSqlSafe(sql))
        .bind(chat_id)
        .fetch_optional(pool)
        .await
        .map(|row| row.map(state_from_tuple))
        .map_err(|error| db_error(&error))
}

/// Reads one chat state row inside a transaction.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_state_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    chat_id: i64,
) -> Result<Option<StateRow>, String> {
    let sql = format!("SELECT {STATE_COLUMNS} FROM chat_selector_state WHERE chat_id = ?");
    sqlx::query_as::<_, StateTuple>(sqlx::AssertSqlSafe(sql))
        .bind(chat_id)
        .fetch_optional(&mut **tx)
        .await
        .map(|row| row.map(state_from_tuple))
        .map_err(|error| db_error(&error))
}

/// Checks that a state row matches the current selector context.
pub(crate) fn state_matches(state: &StateRow, collection: &str, model: &str, policy: &str) -> bool {
    state.collection == collection && state.model == model && state.policy_version == policy
}

/// Acquires or creates the per-chat state and lease under a job token.
///
/// # Errors
///
/// Returns a static mismatch/busy reason or a database failure string.
pub(crate) async fn acquire_lease(
    pool: &SqlitePool,
    chat_id: i64,
    collection: &str,
    model: &str,
    policy: &str,
    token: &str,
    now: i64,
) -> Result<StateRow, String> {
    let lease_until = now.saturating_add(LEASE_SECS);
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let existing = load_state_in_tx(&mut tx, chat_id).await?;
    let state = if let Some(state) = existing {
        if !state_matches(&state, collection, model, policy) {
            return Err("selector_index_mismatch".into());
        }
        if state.lease_until > now && state.owner_token != token && !state.owner_token.is_empty() {
            return Err("selector_lease_busy".into());
        }
        let _: SqliteQueryResult = sqlx::query(
            "UPDATE chat_selector_state SET owner_token = ?, lease_until = ?, updated_at = ? WHERE chat_id = ?",
        )
        .bind(token)
        .bind(lease_until)
        .bind(now)
        .bind(chat_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| db_error(&error))?;
        StateRow {
            owner_token: token.to_owned(),
            lease_until,
            updated_at: now,
            ..state
        }
    } else {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_selector_state \
             (chat_id, collection, model, policy_version, snapshot_min_id, snapshot_max_id, \
              snapshot_ready, dirty, dirty_generation, published_generation, owner_token, lease_until, updated_at) \
             VALUES (?, ?, ?, ?, NULL, NULL, 0, 1, 0, 0, ?, ?, ?)",
        )
        .bind(chat_id)
        .bind(collection)
        .bind(model)
        .bind(policy)
        .bind(token)
        .bind(lease_until)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|error| db_error(&error))?;
        StateRow {
            chat_id,
            collection: collection.to_owned(),
            model: model.to_owned(),
            policy_version: policy.to_owned(),
            snapshot_min_id: None,
            snapshot_max_id: None,
            snapshot_ready: false,
            dirty: true,
            dirty_generation: 0,
            published_generation: 0,
            owner_token: token.to_owned(),
            lease_until,
            updated_at: now,
        }
    };
    tx.commit().await.map_err(|error| db_error(&error))?;
    Ok(state)
}

/// Releases a job lease when the token still owns it.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn release_lease(
    pool: &SqlitePool,
    chat_id: i64,
    token: &str,
    now: i64,
) -> Result<(), String> {
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET owner_token = '', lease_until = 0, updated_at = ? \
         WHERE chat_id = ? AND owner_token = ?",
    )
    .bind(now)
    .bind(chat_id)
    .bind(token)
    .execute(pool)
    .await
    .map_err(|error| db_error(&error))?;
    Ok(())
}

/// Allocates a fresh pending point id for each changed row.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn allocate_pending(
    pool: &SqlitePool,
    chat_id: i64,
    inputs: &[PendingInput],
    now: i64,
) -> Result<Vec<PendingPoint>, String> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let mut allocated = Vec::with_capacity(inputs.len());
    for input in inputs {
        let result = sqlx::query(
            "INSERT INTO selector_point_alloc \
             (chat_id, message_id, status, singleton_sha256, window_sha256, allocated_at) \
             VALUES (?, ?, 'pending', ?, ?, ?)",
        )
        .bind(chat_id)
        .bind(input.message_id)
        .bind(&input.singleton_sha256)
        .bind(&input.window_sha256)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|error| db_error(&error))?;
        let point_id = u64::try_from(result.last_insert_rowid())
            .map_err(|_error| "selector allocator overflow".to_owned())?;
        allocated.push(PendingPoint {
            message_id: input.message_id,
            point_id,
            singleton_sha256: input.singleton_sha256.clone(),
            window_sha256: input.window_sha256.clone(),
        });
    }
    tx.commit().await.map_err(|error| db_error(&error))?;
    Ok(allocated)
}

/// Marks pending ids retired without touching active ids.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn retire_pending_ids(
    pool: &SqlitePool,
    ids: &[u64],
    now: i64,
) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = placeholders(ids.len());
    let sql = format!(
        "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? \
         WHERE status = 'pending' AND id IN ({placeholders})"
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(now);
    for id in ids {
        query = query.bind(i64::try_from(*id).map_err(|_error| "point id range".to_owned())?);
    }
    let _: SqliteQueryResult = query
        .execute(pool)
        .await
        .map_err(|error| db_error(&error))?;
    Ok(())
}

/// Marks every interrupted pending allocation retired after restart.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn recover_pending(pool: &SqlitePool, now: i64) -> Result<u64, String> {
    let result = sqlx::query(
        "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? WHERE status = 'pending'",
    )
    .bind(now)
    .execute(pool)
    .await
    .map_err(|error| db_error(&error))?;
    Ok(result.rows_affected())
}

/// Releases a cancelled job's lease and retires its pending allocations.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn cancel_chat_work(
    pool: &SqlitePool,
    chat_id: i64,
    now: i64,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET owner_token = '', lease_until = 0, updated_at = ? \
         WHERE chat_id = ?",
    )
    .bind(now)
    .bind(chat_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? \
         WHERE chat_id = ? AND status = 'pending'",
    )
    .bind(now)
    .bind(chat_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| db_error(&error))?;
    tx.commit().await.map_err(|error| db_error(&error))
}

/// Marks every selector chat for a full rebuild after collection recreation.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn mark_all_for_rebuild(pool: &SqlitePool, now: i64) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE selector_point_alloc SET status = 'retired', retired_at = ? \
         WHERE status IN ('pending', 'active')",
    )
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query("DELETE FROM selector_active")
        .execute(&mut *tx)
        .await
        .map_err(|error| db_error(&error))?;
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_selector_state SET snapshot_min_id = NULL, snapshot_max_id = NULL, \
         snapshot_ready = 0, dirty = 1, dirty_generation = dirty_generation + 1, \
         owner_token = '', lease_until = 0, updated_at = ?",
    )
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(|error| db_error(&error))?;
    tx.commit().await.map_err(|error| db_error(&error))
}

/// Loads active mappings and their allocation hashes.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_active_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    chat_id: i64,
) -> Result<Vec<ActiveRow>, String> {
    let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT a.message_id, a.point_id, COALESCE(p.singleton_sha256, ''), \
                COALESCE(p.window_sha256, '') \
         FROM selector_active a \
         LEFT JOIN selector_point_alloc p ON p.id = a.point_id \
         WHERE a.chat_id = ? ORDER BY a.message_id",
    )
    .bind(chat_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| db_error(&error))?;
    let mut active = Vec::with_capacity(rows.len());
    for (message_id, point_id, singleton_sha256, window_sha256) in rows {
        active.push(ActiveRow {
            message_id,
            point_id: u64::try_from(point_id).map_err(|_error| "point id range".to_owned())?,
            singleton_sha256,
            window_sha256,
        });
    }
    Ok(active)
}

/// Loads active mappings outside a transaction.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn load_active(pool: &SqlitePool, chat_id: i64) -> Result<Vec<ActiveRow>, String> {
    let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT a.message_id, a.point_id, COALESCE(p.singleton_sha256, ''), \
                COALESCE(p.window_sha256, '') \
         FROM selector_active a \
         LEFT JOIN selector_point_alloc p ON p.id = a.point_id \
         WHERE a.chat_id = ? ORDER BY a.message_id",
    )
    .bind(chat_id)
    .fetch_all(pool)
    .await
    .map_err(|error| db_error(&error))?;
    let mut active = Vec::with_capacity(rows.len());
    for (message_id, point_id, singleton_sha256, window_sha256) in rows {
        active.push(ActiveRow {
            message_id,
            point_id: u64::try_from(point_id).map_err(|_error| "point id range".to_owned())?,
            singleton_sha256,
            window_sha256,
        });
    }
    Ok(active)
}
