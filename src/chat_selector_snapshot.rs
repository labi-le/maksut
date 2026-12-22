//! Consistent selector state, active mapping, and canonical row snapshot.

use crate::chat_horizon::CanonicalRow;
use crate::chat_selector_store as store;
use crate::*;
use core::iter::repeat_n;

/// Maximum active point ids in one selector query.
pub(crate) const MAX_ACTIVE_IDS: usize = 5000;

/// Consistent selector snapshot captured in one SQLite read transaction.
#[derive(Clone, Debug)]
pub(crate) struct SelectorSnapshot {
    /// Captured state row.
    pub state: store::StateRow,
    /// Active mappings ordered by message id.
    pub active: Vec<store::ActiveRow>,
    /// Active point ids passed to both dense queries.
    pub active_ids: Vec<u64>,
    /// Canonical eligible rows left after query exclusions.
    pub rows: Vec<CanonicalRow>,
}

/// Builds a comma-separated SQL placeholder list.
fn placeholders(count: usize) -> String {
    repeat_n("?", count).collect::<Vec<_>>().join(",")
}

/// Reads state, active mapping, and canonical rows in one read transaction.
///
/// # Errors
///
/// Returns a static context, mismatch, overflow, or availability reason.
pub(crate) async fn load_snapshot(
    pool: &SqlitePool,
    chat_id: i64,
    current_message_id: i32,
    replay_ids: &[i64],
    now: i64,
    max_bytes: usize,
) -> Result<SelectorSnapshot, &'static str> {
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let mut tx = pool.begin().await.map_err(|_error| "context_unavailable")?;
    let Some(state) = store::load_state_in_tx(&mut tx, chat_id)
        .await
        .map_err(|_error| "context_unavailable")?
    else {
        return Err("context_not_ready");
    };
    if !store::state_matches(&state, &collection, &model, store::SELECTOR_POLICY_VERSION) {
        return Err("selector_index_mismatch");
    }
    if !state.snapshot_ready || state.dirty {
        return Err("context_not_ready");
    }
    let active = store::load_active_in_tx(&mut tx, chat_id)
        .await
        .map_err(|_error| "context_unavailable")?;
    if active.len() > MAX_ACTIVE_IDS {
        return Err("selector_active_overflow");
    }
    let active_ids: Vec<u64> = active.iter().map(|row| row.point_id).collect();
    let mut sql = String::from(
        "SELECT m.id, CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, \
                m.author_name, m.created_at, m.message_id, m.text \
         FROM selector_active a \
         JOIN chat_messages m ON m.id = a.message_id AND m.chat_id = a.chat_id \
         WHERE a.chat_id = ? AND m.chat_id = ? AND m.flags = 0 AND trim(m.text) <> '' \
           AND m.role IN ('user', 'assistant') AND m.created_at <= ? \
           AND (? = 0 OR m.message_id IS NULL OR m.message_id <> ?)",
    );
    if !replay_ids.is_empty() {
        sql.push_str(" AND m.id NOT IN (");
        sql.push_str(&placeholders(replay_ids.len()));
        sql.push(')');
    }
    sql.push_str(" ORDER BY m.id ASC");
    let current = i64::from(current_message_id);
    let mut query =
        sqlx::query_as::<_, (i64, i64, String, i64, Option<i64>, String)>(sqlx::AssertSqlSafe(sql))
            .bind(chat_id)
            .bind(chat_id)
            .bind(now)
            .bind(current)
            .bind(current);
    for replay_id in replay_ids {
        query = query.bind(*replay_id);
    }
    let raw_rows = query
        .fetch_all(&mut *tx)
        .await
        .map_err(|_error| "context_unavailable")?;
    let mut rows = Vec::with_capacity(raw_rows.len());
    let mut bytes = 0_usize;
    for (id, author_id, author_name, created_at, telegram_message_id, text) in raw_rows {
        bytes = bytes.saturating_add(text.len());
        if bytes > max_bytes {
            return Err("selector_horizon_overflow");
        }
        rows.push(CanonicalRow {
            id,
            author_id,
            author_name,
            created_at,
            telegram_message_id,
            text,
        });
    }
    drop(tx);
    Ok(SelectorSnapshot {
        state,
        active,
        active_ids,
        rows,
    })
}

/// Re-reads state and active mapping before returning rendered output.
///
/// # Errors
///
/// Returns `"snapshot_changed"` on any generation, state, or mapping drift.
pub(crate) async fn verify_snapshot(
    pool: &SqlitePool,
    chat_id: i64,
    snapshot: &SelectorSnapshot,
) -> Result<(), &'static str> {
    let collection = store::selector_collection_name();
    let model = store::selector_embedding_model();
    let mut tx = pool.begin().await.map_err(|_error| "snapshot_changed")?;
    let state = store::load_state_in_tx(&mut tx, chat_id)
        .await
        .map_err(|_error| "snapshot_changed")?
        .ok_or("snapshot_changed")?;
    if !store::state_matches(&state, &collection, &model, store::SELECTOR_POLICY_VERSION)
        || state.dirty
        || !state.snapshot_ready
        || state.dirty_generation != snapshot.state.dirty_generation
        || state.published_generation != snapshot.state.published_generation
        || state.snapshot_min_id != snapshot.state.snapshot_min_id
        || state.snapshot_max_id != snapshot.state.snapshot_max_id
    {
        return Err("snapshot_changed");
    }
    let active = store::load_active_in_tx(&mut tx, chat_id)
        .await
        .map_err(|_error| "snapshot_changed")?;
    let captured: Vec<(i64, u64)> = snapshot
        .active
        .iter()
        .map(|row| (row.message_id, row.point_id))
        .collect();
    let current: Vec<(i64, u64)> = active
        .iter()
        .map(|row| (row.message_id, row.point_id))
        .collect();
    if current != captured {
        return Err("snapshot_changed");
    }
    drop(tx);
    Ok(())
}
