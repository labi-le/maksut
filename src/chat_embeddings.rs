//! Bounded `/embeddings` transport and Qdrant chat-history indexer.
//!
//! Vectors live exclusively in Qdrant (`crate::qdrant_index`). SQLite holds only
//! the raw `chat_messages` log and a per-model `memory_meta` cursor. Only
//! `flags = 0` rows are embedded, matching the memory guarantee that injection
//! and secret messages never reach the model. Retrieval lives in
//! [`crate::chat_search`].

#![expect(
    clippy::float_arithmetic,
    reason = "embedding vectors are approximate floating-point data"
)]

use crate::qdrant::QdrantClient;
use crate::*;
use serde_json::json;

/// Serializes background embedding batch requests against the shared TEI endpoint.
static BULK_EMBED_GATE: Semaphore = Semaphore::const_new(1);

/// Whether a non-empty embedding model is configured.
pub(crate) fn enabled() -> bool {
    !config().memory.embedding_model.trim().is_empty()
}
/// Unit vector for dot-product scoring; `None` for an empty, zero, or
/// non-finite vector, which the provider should never return.
pub(crate) fn unit_vector(vector: Vec<f32>) -> Option<Vec<f32>> {
    if vector.is_empty() || vector.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return None;
    }
    Some(vector.into_iter().map(|value| value / norm).collect())
}

/// Parses the `data` array of an embeddings response.
///
/// Vectors keep request order except where a provider-supplied `index` says
/// otherwise; every vector must match `memory.embedding_dim` when that is set,
/// so a model or provider swap cannot silently store incompatible dimensions.
///
/// # Errors
///
/// Returns an error when the body is not JSON, the count or a dimension does not
/// match, or the provider sends a malformed vector.
fn parse_embeddings(bytes: &[u8], expected: usize) -> Result<Vec<Vec<f32>>, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("embeddings json: {error}"))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "embeddings data".to_owned())?;
    if data.len() != expected {
        return Err("embeddings count mismatch".into());
    }
    let dim = config().memory.embedding_dim;
    let mut vectors = vec![Vec::new(); expected];
    for (position, item) in data.iter().enumerate() {
        let index = match item.get("index").and_then(Value::as_u64) {
            Some(index) => usize::try_from(index)
                .map_err(|error| format!("embeddings index out of range: {error}"))?,
            None => position,
        };
        let slot = vectors
            .get_mut(index)
            .ok_or_else(|| "embeddings index out of range".to_owned())?;
        let raw = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| "embeddings vector".to_owned())?;
        if raw.len() > 8192 {
            return Err("embeddings dimension out of range".into());
        }
        if dim > 0 && raw.len() != dim {
            return Err(format!("embeddings dimension {} != {dim}", raw.len()));
        }
        let mut vector = Vec::with_capacity(raw.len());
        for raw_value in raw {
            let component: f32 = serde_json::from_value(raw_value.clone())
                .map_err(|error| format!("embeddings value: {error}"))?;
            vector.push(component);
        }
        *slot = vector;
    }
    if vectors.iter().any(Vec::is_empty) {
        return Err("embeddings missing vector".into());
    }
    Ok(vectors)
}

/// One single-attempt query embedding bounded by the local selector deadline.
///
/// # Errors
///
/// Returns a static reason when the embedding request fails or is malformed.
pub(crate) async fn embed_query_once(
    chat: &ChatConfig,
    query: &str,
    deadline: time::Instant,
) -> Result<Vec<f32>, &'static str> {
    let model = config().memory.embedding_model.trim();
    if model.is_empty() {
        return Err("embedding_disabled");
    }
    let configured = config().memory.embedding_url.trim();
    let mut url = if configured.is_empty() {
        chat.base_url.clone()
    } else {
        Url::parse(configured).map_err(|_error| "embedding_url")?
    };
    url.set_path(&format!("{}/embeddings", url.path().trim_end_matches('/')));
    let payload = json!({"model": model, "input": [query]}).to_string();
    let remaining = deadline.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err("embedding_timeout");
    }
    let timeout = remaining.min(Duration::from_secs(20));
    let call_deadline = time::Instant::now()
        .checked_add(timeout)
        .map_or(deadline, |value| value.min(deadline));
    let request = chat
        .http
        .post(url)
        .bearer_auth(&chat.api_key)
        .header("content-type", "application/json")
        .timeout(timeout)
        .body(payload);
    let mut response = match time::timeout(timeout, request.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(_error)) => return Err("embedding_transport"),
        Err(_error) => return Err("embedding_timeout"),
    };
    if !response.status().is_success() {
        return Err("embedding_status");
    }
    let mut bytes = Vec::new();
    let max_bytes = config().memory.embedding_max_response_bytes;
    loop {
        let left = call_deadline.saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            return Err("embedding_timeout");
        }
        let chunk = match time::timeout(left, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(_error)) => return Err("embedding_transport"),
            Err(_error) => return Err("embedding_timeout"),
        };
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err("embedding_too_large");
        }
        bytes.extend_from_slice(&chunk);
    }
    let vectors = parse_embeddings(&bytes, 1).map_err(|_error| "embedding_parse")?;
    vectors
        .into_iter()
        .next()
        .and_then(unit_vector)
        .ok_or("embedding_vector")
}

/// One OpenAI-compatible `/embeddings` call under the shared LLM retry policy.
///
/// Transport errors and `config().retry.llm.retry_statuses` get exponential
/// backoff until `attempts` or the deadline runs out. The response body is
/// capped by `memory.embedding_max_response_bytes`, separately from
/// `llm.max_response_bytes`, because a batch of vectors is far larger than a
/// completion.
///
/// # Errors
///
/// Returns an error when embeddings are disabled, the configured URL is
/// invalid, or the provider call fails.
pub(crate) async fn embed_texts(
    chat: &ChatConfig,
    inputs: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let model = config().memory.embedding_model.trim();
    if model.is_empty() {
        return Err("embeddings disabled".into());
    }
    let configured = config().memory.embedding_url.trim();
    let mut url = if configured.is_empty() {
        chat.base_url.clone()
    } else {
        Url::parse(configured).map_err(|error| format!("embeddings url: {error}"))?
    };
    url.set_path(&format!("{}/embeddings", url.path().trim_end_matches('/')));
    let payload = json!({"model": model, "input": inputs}).to_string();
    let attempts = config().retry.llm.attempts;
    let max_bytes = config().memory.embedding_max_response_bytes;
    let deadline = time::Instant::now()
        .checked_add(
            Duration::from_secs(config().llm.request_timeout_secs).saturating_mul(attempts),
        )
        .unwrap_or_else(time::Instant::now);
    embedding_once(deadline, chat, &url, &payload, inputs.len(), max_bytes)
        .await
        .map_err(|failure| failure.error)
}

/// Embeds a background batch through the process-wide single-flight gate.
///
/// Foreground callers use [`embed_texts`] directly; the gate wait precedes the
/// provider retry budget and drops on cancellation.
///
/// # Errors
///
/// Returns an embedding transport, provider, or parse error.
pub(crate) async fn embed_texts_bulk(
    chat: &ChatConfig,
    inputs: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let _permit = BULK_EMBED_GATE
        .acquire()
        .await
        .map_err(|_error| "embeddings gate".to_owned())?;
    embed_texts(chat, inputs).await
}

#[retryable(plan = Llm, at_least_once)]
async fn embedding_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    chat: &ChatConfig,
    url: &Url,
    payload: &str,
    inputs_len: usize,
    max_bytes: usize,
) -> Result<Vec<Vec<f32>>, AttemptFailure<String>> {
    let _: time::Instant = deadline;
    let policy = &config().retry.llm;
    let budget = ctx.deadline;
    let remaining = budget.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop(
            "embeddings timeout".into(),
            "deadline",
        ));
    }
    let request = chat
        .http
        .post(url.clone())
        .bearer_auth(&chat.api_key)
        .header("content-type", "application/json")
        .body(payload.to_owned());
    let response = match time::timeout(remaining, request.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            return Err(if policy.retry_transport {
                AttemptFailure::retry("embeddings transport".into(), "transport")
            } else {
                AttemptFailure::stop("embeddings transport".into(), "transport")
            });
        }
        Err(_) => {
            return Err(if policy.retry_transport {
                AttemptFailure::retry("embeddings timeout".into(), "timeout")
            } else {
                AttemptFailure::stop("embeddings timeout".into(), "timeout")
            });
        }
    };
    let status = response.status();
    if !status.is_success() {
        let failure = format!("embeddings HTTP {}", status.as_u16());
        return Err(if policy.retry_statuses.contains(&status.as_u16()) {
            AttemptFailure::retry(failure, "status")
        } else {
            AttemptFailure::stop(failure, "status")
        });
    }
    let body_remaining = budget.saturating_duration_since(time::Instant::now());
    if body_remaining.is_zero() {
        return Err(AttemptFailure::stop(
            "embeddings timeout".into(),
            "deadline",
        ));
    }
    let Ok(Ok(bytes)) = time::timeout(body_remaining, response.bytes()).await else {
        return Err(if policy.retry_transport {
            AttemptFailure::retry("embeddings transport".into(), "body")
        } else {
            AttemptFailure::stop("embeddings transport".into(), "body")
        });
    };
    if bytes.len() > max_bytes {
        return Err(AttemptFailure::stop(
            "embeddings response too large".into(),
            "too_large",
        ));
    }
    parse_embeddings(&bytes, inputs_len).map_err(|reason| AttemptFailure::stop(reason, "parse"))
}

/// Indexes unflagged messages directly into Qdrant through `qdrant_index::sync_chat_points`.
///
/// # Errors
///
/// Returns the embeddings, Qdrant, or database error from the sync.
pub(crate) async fn index_pending(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
) -> Result<usize, String> {
    qdrant_index::sync_chat_points(chat, pool, client).await
}

/// `(indexed, pending)` counts over unflagged non-empty messages for `model`
/// relative to the Qdrant cursor stored in `memory_meta`.
///
/// # Errors
///
/// Returns the database error when a coverage query fails.
pub(crate) async fn coverage(
    pool: &SqlitePool,
    client: Option<&QdrantClient>,
    model: &str,
) -> Result<(i64, i64), String> {
    let cursor = qdrant_index::chat_cursor_id(pool, client, model).await;
    let indexed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages \
         WHERE flags = 0 AND trim(text) <> '' AND id <= ?",
    )
    .bind(cursor)
    .fetch_one(pool)
    .await
    .map_err(|error| format!("database: {error}"))?;
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages \
         WHERE flags = 0 AND trim(text) <> '' AND id > ?",
    )
    .bind(cursor)
    .fetch_one(pool)
    .await
    .map_err(|error| format!("database: {error}"))?;
    Ok((indexed, pending))
}

/// Owner maintenance: bounded reindex passes into Qdrant plus a coverage report.
pub(crate) async fn reindex(chat: &ChatConfig, pool: &SqlitePool, passes: usize) -> String {
    let model = config().memory.embedding_model.trim().to_owned();
    if model.is_empty() {
        return "поиск по истории выключен: memory.embedding_model пуст".to_owned();
    }
    let Some(client) = QdrantClient::from_config() else {
        return "векторный индекс выключен: memory.qdrant_url пуст".to_owned();
    };
    reindex_with(chat, pool, &client, passes).await
}

/// Reindexes into `client` for `passes` passes and returns the JSON coverage report.
pub(crate) async fn reindex_with(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
    passes: usize,
) -> String {
    let model = config().memory.embedding_model.trim().to_owned();
    if model.is_empty() {
        return "поиск по истории выключен: memory.embedding_model пуст".to_owned();
    }
    let indexed = match qdrant_index::sync_chat_points_passes(chat, pool, client, passes).await {
        Ok(count) => count,
        Err((partial, reason)) => {
            return json!({
                "note": "индексация остановлена",
                "indexed_now": partial,
                "error": reason,
                "model": model,
            })
            .to_string();
        }
    };
    if let Some(garage) = garage::GarageClient::from_config() {
        let _: usize = media_describe::backfill_blob_descriptions(chat, pool, &garage, 8).await;
    }
    drop(media_describe::sync_media_points(chat, pool, client).await);
    match coverage(pool, Some(client), &model).await {
        Ok((done, pending)) => json!({
            "note": "отчёт по покрытию индекса",
            "indexed_now": indexed,
            "indexed": done,
            "pending": pending,
            "model": model,
        })
        .to_string(),
        Err(reason) => json!({
            "note": "индексация выполнена, отчёт недоступен",
            "indexed_now": indexed,
            "error": reason,
        })
        .to_string(),
    }
}

/// Background Qdrant backfill. Idempotent, bounded, and silent when embeddings
/// or Qdrant are not configured; a failed batch leaves the cursor unchanged for
/// the next tick.
pub(crate) async fn chat_indexer(cfg: Arc<Settings>) -> ! {
    let mut auth_failed = false;
    loop {
        auth_failed = index_tick(&cfg, auth_failed).await;
        time::sleep(Duration::from_secs(config().memory.embedding_interval_secs)).await;
    }
}

/// One backfill pass; returns the updated authentication-failure latch.
async fn index_tick(cfg: &Settings, auth_failed: bool) -> bool {
    let Some(chat) = cfg.chat.as_ref() else {
        return auth_failed;
    };
    if !enabled() || auth_failed {
        return auth_failed;
    }
    let Some(client) = QdrantClient::from_config() else {
        return auth_failed;
    };
    let auth_rejected = index_chat_pass(chat, cfg, &client).await;
    if !auth_rejected {
        sync_self_pass(chat, cfg, &client).await;
    }
    backfill_garage(chat, cfg).await;
    sync_media_pass(chat, cfg, &client).await;
    auth_rejected
}

/// Indexes pending chat messages; returns whether the provider rejected auth.
async fn index_chat_pass(chat: &ChatConfig, cfg: &Settings, client: &QdrantClient) -> bool {
    match index_pending(chat, &cfg.database, client).await {
        Ok(0) => false,
        Ok(count) => {
            tracing::debug!(count, "chat vectors indexed in qdrant");
            false
        }
        Err(reason) => {
            let auth_failed = matches!(
                reason.as_str(),
                "embeddings HTTP 400"
                    | "embeddings HTTP 401"
                    | "embeddings HTTP 403"
                    | "embeddings HTTP 404"
            );
            tracing::warn!("Qdrant chat index failed: {reason}");
            auth_failed
        }
    }
}

/// Syncs self facts; a failure only warns until the next tick.
async fn sync_self_pass(chat: &ChatConfig, cfg: &Settings, client: &QdrantClient) {
    match qdrant_index::sync_self_points(chat, &cfg.database, client).await {
        Ok(0) => {}
        Ok(count) => tracing::debug!(count, "self facts synced to qdrant"),
        Err(reason) => tracing::warn!("Qdrant self memory sync failed: {reason}"),
    }
}

/// Backfills blob descriptions when garage is configured.
async fn backfill_garage(chat: &ChatConfig, cfg: &Settings) {
    if let Some(garage) = cfg.garage.as_deref() {
        let count =
            media_describe::backfill_blob_descriptions(chat, &cfg.database, garage, 4).await;
        if count > 0 {
            tracing::debug!(count, "backfilled blob descriptions from garage");
        }
    }
}

/// Syncs media vectors; a failure only warns until the next tick.
async fn sync_media_pass(chat: &ChatConfig, cfg: &Settings, client: &QdrantClient) {
    match media_describe::sync_media_points(chat, &cfg.database, client).await {
        Ok(0) => {}
        Ok(count) => tracing::debug!(count, "media vectors indexed in qdrant"),
        Err(reason) => tracing::warn!("Qdrant media index failed: {reason}"),
    }
}
