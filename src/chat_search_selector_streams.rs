//! Dense and BM25 selector stream helpers with bounded recheck and union.

use crate::chat_bm25::{Bm25Row, score_rows as score_bm25};
use crate::chat_search_selector::SelectorInput;
use crate::chat_search_selector_policy::CandidateBlock;
use crate::chat_selector_snapshot::SelectorSnapshot;
use crate::chat_selector_store as store;
use crate::qdrant::{self, Hit, QdrantClient};
use crate::*;
use core::sync::atomic::{AtomicBool, Ordering};
use serde_json::json;
use std::collections::HashSet;
use tokio::task::spawn_blocking;

/// Per-stream dense overfetch bound.
const DENSE_OVERFETCH: usize = 40;
/// Per-stream dense result bound.
const DENSE_STREAM_LIMIT: usize = 20;
/// BM25 result bound.
const BM25_STREAM_LIMIT: usize = 20;
/// Maximum union candidates.
const UNION_LIMIT: usize = 60;

/// Shared state for one dense selector stream.
struct DenseContext<'ctx> {
    /// Selector collection client.
    client: &'ctx QdrantClient,
    /// Query embedding vector.
    vector: &'ctx [f32],
    /// Shared query filter.
    filter: &'ctx Value,
    /// Active point-id set.
    active_ids: &'ctx HashSet<u64>,
    /// Active point id to message id mapping.
    active_by_point: &'ctx HashMap<u64, i64>,
    /// Eligible canonical row ids.
    eligible_ids: &'ctx HashSet<i64>,
    /// Current chat id.
    chat_id: i64,
    /// Shared local deadline.
    deadline: time::Instant,
}

/// Result of one dense selector stream.
struct DenseResult {
    /// Raw Qdrant hit count.
    raw_hits: usize,
    /// Canonical row ids after recheck.
    ids: Vec<i64>,
    /// Stream elapsed milliseconds.
    elapsed_ms: u64,
}

/// Both dense selector streams and their accounting.
pub(crate) struct DenseStreams {
    /// Singleton stream canonical ids.
    pub singleton: Vec<i64>,
    /// Context stream canonical ids.
    pub context: Vec<i64>,
    /// Raw singleton hit count.
    pub singleton_hits: usize,
    /// Raw context hit count.
    pub context_hits: usize,
    /// Combined stream elapsed milliseconds.
    pub qdrant_ms: u64,
}

/// Returns the remaining local deadline budget.
///
/// # Errors
///
/// Returns `"selector_timeout"` when the local deadline is exhausted.
fn remaining(deadline: time::Instant) -> Result<Duration, &'static str> {
    let left = deadline.saturating_duration_since(time::Instant::now());
    if left.is_zero() {
        Err("selector_timeout")
    } else {
        Ok(left)
    }
}

/// Builds the shared selector Qdrant filter.
fn selector_filter(chat_id: i64, model: &str, snapshot: &SelectorSnapshot, now: i64) -> Value {
    qdrant::filter(
        vec![
            qdrant::has_id(&snapshot.active_ids),
            qdrant::key_match("kind", json!(store::SELECTOR_KIND)),
            qdrant::key_match("chat_id", json!(chat_id)),
            qdrant::key_match("model", json!(model)),
            qdrant::key_match("index_version", json!(store::SELECTOR_INDEX_VERSION)),
            qdrant::key_match("policy_version", json!(store::SELECTOR_POLICY_VERSION)),
            qdrant::key_range_inclusive("created_at", None, Some(now)),
        ],
        Vec::new(),
    )
}

/// Runs both dense selector streams against the captured active set.
///
/// # Errors
///
/// Returns a static dense timeout or Qdrant failure.
pub(crate) async fn run_dense_streams(
    input: &SelectorInput<'_>,
    client: &QdrantClient,
    snapshot: &SelectorSnapshot,
    vector: &[f32],
    embedding_model: &str,
    deadline: time::Instant,
) -> Result<DenseStreams, &'static str> {
    if snapshot.active_ids.is_empty() {
        return Ok(DenseStreams {
            singleton: Vec::new(),
            context: Vec::new(),
            singleton_hits: 0,
            context_hits: 0,
            qdrant_ms: 0,
        });
    }
    let active_ids: HashSet<u64> = snapshot.active_ids.iter().copied().collect();
    let active_by_point: HashMap<u64, i64> = snapshot
        .active
        .iter()
        .map(|row| (row.point_id, row.message_id))
        .collect();
    let eligible_ids: HashSet<i64> = snapshot.rows.iter().map(|row| row.id).collect();
    let filter = selector_filter(input.chat_id.0, embedding_model, snapshot, unix_now());
    let dense = DenseContext {
        client,
        vector,
        filter: &filter,
        active_ids: &active_ids,
        active_by_point: &active_by_point,
        eligible_ids: &eligible_ids,
        chat_id: input.chat_id.0,
        deadline,
    };
    let singleton = dense_stream(&dense, "singleton").await?;
    let context = dense_stream(&dense, "context").await?;
    Ok(DenseStreams {
        singleton: singleton.ids,
        context: context.ids,
        singleton_hits: singleton.raw_hits,
        context_hits: context.raw_hits,
        qdrant_ms: singleton.elapsed_ms.saturating_add(context.elapsed_ms),
    })
}

/// Runs one dense selector stream and canonical recheck.
///
/// # Errors
///
/// Returns a static timeout or Qdrant failure.
async fn dense_stream(
    context: &DenseContext<'_>,
    using: &'static str,
) -> Result<DenseResult, &'static str> {
    let left = remaining(context.deadline)?;
    let started = time::Instant::now();
    let query = time::timeout(
        left,
        context.client.query_selector(
            context.vector,
            using,
            context.filter.clone(),
            DENSE_OVERFETCH,
        ),
    )
    .await;
    let hits = match query {
        Ok(Ok(hits)) => hits,
        Ok(Err(reason)) if reason == "selector_query_too_large" => {
            return Err("selector_query_too_large");
        }
        Ok(Err(_)) => return Err("selector_qdrant_failed"),
        Err(_) => return Err("selector_timeout"),
    };
    let elapsed = elapsed_ms(started);
    let raw_hits = hits.len();
    let ids = recheck_hits(&hits, context);
    Ok(DenseResult {
        raw_hits,
        ids,
        elapsed_ms: elapsed,
    })
}

/// Rechecks dense hits against active mapping and canonical eligibility.
fn recheck_hits(hits: &[Hit], context: &DenseContext<'_>) -> Vec<i64> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for hit in hits {
        if !context.active_ids.contains(&hit.id) {
            continue;
        }
        let Some(expected) = context.active_by_point.get(&hit.id) else {
            continue;
        };
        let Some(payload_id) = hit.payload.get("message_id").and_then(Value::as_i64) else {
            continue;
        };
        if payload_id != *expected
            || hit.payload.get("chat_id").and_then(Value::as_i64) != Some(context.chat_id)
            || !context.eligible_ids.contains(expected)
            || !seen.insert(*expected)
        {
            continue;
        }
        ids.push(*expected);
        if ids.len() >= DENSE_STREAM_LIMIT {
            break;
        }
    }
    ids
}

/// Runs BM25 in a blocking task with cooperative cancellation.
///
/// # Errors
///
/// Returns a static timeout, cancellation, or worker failure.
pub(crate) async fn bm25_stream(
    snapshot: &SelectorSnapshot,
    query: &str,
    deadline: time::Instant,
) -> Result<(usize, Vec<i64>, u64), &'static str> {
    let left = remaining(deadline)?;
    let owned_rows: Vec<(i64, String)> = snapshot
        .rows
        .iter()
        .map(|row| (row.id, row.text.clone()))
        .collect();
    let query_owned = query.to_owned();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_job = Arc::clone(&cancel);
    let started = time::Instant::now();
    let handle = spawn_blocking(move || {
        let rows: Vec<Bm25Row<'_>> = owned_rows
            .iter()
            .map(|(id, text)| Bm25Row {
                id: *id,
                text: text.as_str(),
            })
            .collect();
        score_bm25(
            &rows,
            &query_owned,
            BM25_STREAM_LIMIT,
            Some(&cancel_job),
            Some(deadline),
        )
    });
    let result = match time::timeout(left, handle).await {
        Ok(Ok(Ok(hits))) => hits,
        Ok(Ok(Err(reason))) => return Err(reason),
        Ok(Err(_)) => return Err("selector_bm25_failed"),
        Err(_) => {
            cancel.store(true, Ordering::Relaxed);
            return Err("selector_timeout");
        }
    };
    let raw = result.len();
    Ok((
        raw,
        result.into_iter().map(|hit| hit.row_id).collect(),
        elapsed_ms(started),
    ))
}

/// Concatenates streams and deduplicates row ids preserving first occurrence.
pub(crate) fn union_ids(streams: &[&[i64]]) -> Vec<i64> {
    let mut seen = HashSet::new();
    let mut union = Vec::new();
    for stream in streams {
        for id in *stream {
            if union.len() >= UNION_LIMIT {
                break;
            }
            if seen.insert(*id) {
                union.push(*id);
            }
        }
    }
    union
}

/// Counts unique neighbor row ids across candidate blocks.
pub(crate) fn unique_neighbor_count(candidates: &[CandidateBlock]) -> usize {
    let mut ids = HashSet::new();
    for candidate in candidates {
        for context in candidate
            .context_previous
            .iter()
            .chain(candidate.context_following.iter())
        {
            let _: bool = ids.insert(context.message_id);
        }
    }
    ids.len()
}
