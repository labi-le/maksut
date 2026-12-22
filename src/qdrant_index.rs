//! Direct vector indexing between SQLite and the Qdrant vector store.
//!
//! SQLite holds the raw `chat_messages` log and `bot_self_memory` rows, while
//! all vectors live exclusively in Qdrant. `sync_chat_points` embeds unflagged
//! chat messages in bounded batches and upserts them directly into Qdrant,
//! advancing a per-model `memory_meta` cursor only after Qdrant acknowledges
//! the batch. Self facts are embedded on write and reconciled when missing or
//! stale.

use crate::chat_embeddings::{embed_texts, embed_texts_bulk, unit_vector};
use crate::qdrant::{self, Point, QdrantClient};
use crate::*;
use core::slice;
use serde_json::json;
use std::collections::HashSet;

/// One stored chat message: id, chat, author, name, timestamp, Telegram id, text.
type ChatMessageRow = (i64, i64, i64, String, i64, Option<i64>, String);

/// A self fact mirrored from `bot_self_memory`.
pub(crate) struct SelfFact {
    /// Topic the fact is filed under.
    pub topic: String,
    /// The fact text.
    pub fact: String,
    /// Evidence URL; empty for owner directives, which are never indexed.
    pub source_url: String,
}

/// Configured embedding model name.
fn model() -> String {
    config().memory.embedding_model.trim().to_owned()
}

/// Stable Qdrant point id for one self fact topic.
fn self_point_id(topic: &str) -> u64 {
    qdrant::point_id(&format!("self:{topic}"))
}

/// Filter selecting one model's self facts.
fn self_filter(model: &str) -> Value {
    qdrant::filter(
        vec![
            qdrant::key_match("kind", json!("self")),
            qdrant::key_match("model", json!(model)),
        ],
        Vec::new(),
    )
}

/// Filter selecting self facts across all models.
fn self_kind_filter() -> Value {
    qdrant::filter(vec![qdrant::key_match("kind", json!("self"))], Vec::new())
}

/// Parses a stored cursor (`"<m.id>"`, or the legacy `"<at>:<m.id>"` shape).
fn parse_cursor_id(raw: &str) -> i64 {
    let tail = raw.rsplit_once(':').map_or(raw, |(_, id)| id).trim();
    tail.parse::<i64>().unwrap_or(0)
}

/// Cursor key for one model, scoped to the client identity when there is one.
fn cursor_key_for(client: Option<&QdrantClient>, model: &str) -> String {
    client.map_or_else(
        || format!("qdrant_chat_cursor:{model}"),
        |scoped| format!("qdrant_chat_cursor:{}|{model}", scoped.identity()),
    )
}

/// Current chat cursor for `model`, falling back to the unscoped legacy key.
pub(crate) async fn chat_cursor_id(
    pool: &SqlitePool,
    client: Option<&QdrantClient>,
    model: &str,
) -> i64 {
    let scoped = cursor_key_for(client, model);
    if let Some(raw) = meta_value(pool, &scoped).await {
        return parse_cursor_id(&raw);
    }
    let legacy = format!("qdrant_chat_cursor:{model}");
    parse_cursor_id(meta_value(pool, &legacy).await.as_deref().unwrap_or(""))
}

/// Reads one `memory_meta` value, treating storage errors as absent.
async fn meta_value(pool: &SqlitePool, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Best-effort `memory_meta` write; a lost cursor only causes a re-scan.
async fn set_meta(pool: &SqlitePool, key: &str, value: &str) {
    let _stored: Result<_, _> = sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await;
}

/// Embeds unflagged chat messages and upserts their vectors directly into Qdrant.
///
/// Each call is bounded by `memory.embedding_passes` batches of
/// `memory.embedding_batch` rows; the per-model cursor in `memory_meta`
/// advances only after Qdrant acknowledges the upsert.
///
/// # Errors
///
/// Returns the Qdrant or storage error that stopped the pass.
pub(crate) async fn sync_chat_points(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
) -> Result<usize, String> {
    sync_chat_points_passes(chat, pool, client, config().memory.embedding_passes)
        .await
        .map_err(|(_, reason)| reason)
}

/// Resets the per-model cursor when the collection was recreated or is empty.
///
/// # Errors
///
/// Returns the Qdrant error that prevented checking the collection.
async fn prepare_chat_cursor(
    pool: &SqlitePool,
    client: &QdrantClient,
    model: &str,
) -> Result<(String, i64), String> {
    let cursor_key = cursor_key_for(Some(client), model);
    let mut cursor_id = chat_cursor_id(pool, Some(client), model).await;
    let dim = config().memory.embedding_dim;
    if dim > 0 && client.ensure(dim).await? {
        cursor_id = 0;
        set_meta(pool, &cursor_key, "0").await;
    }
    if cursor_id > 0 {
        let check_filter = qdrant::filter(
            vec![
                qdrant::key_match("kind", json!("chat")),
                qdrant::key_match("model", json!(model)),
            ],
            Vec::new(),
        );
        let missing_or_empty = match client.scroll(check_filter, 1).await {
            Ok(hits) => hits.is_empty(),
            Err(reason) if reason == "qdrant HTTP 404" => true,
            Err(reason) => return Err(reason),
        };
        if missing_or_empty {
            cursor_id = 0;
            set_meta(pool, &cursor_key, "0").await;
        }
    }
    Ok((cursor_key, cursor_id))
}

/// Embeds one batch of chat rows and builds their Qdrant points.
///
/// # Errors
///
/// Returns the embedding failure together with the number of rows already synced.
async fn embed_chat_rows(
    chat: &ChatConfig,
    rows: Vec<ChatMessageRow>,
    model: &str,
    max_chars: usize,
    synced: usize,
) -> Result<Vec<Point>, (usize, String)> {
    let scanned = rows.len();
    let mut truncated = Vec::with_capacity(scanned);
    let mut texts = Vec::with_capacity(scanned);
    for (id, chat_id, author_id, author_name, created_at, telegram_id, text) in rows {
        let chunk = truncate_text(&text, max_chars);
        texts.push(chunk.clone());
        truncated.push((
            id,
            chat_id,
            author_id,
            author_name,
            created_at,
            telegram_id,
            chunk,
        ));
    }
    let vectors = embed_texts_bulk(chat, &texts)
        .await
        .map_err(|reason| (synced, reason))?;
    if vectors.len() != truncated.len() {
        return Err((synced, "embedding count mismatch".into()));
    }
    let mut points = Vec::with_capacity(scanned);
    for ((id, chat_id, author_id, author_name, created_at, telegram_id, text), vector) in
        truncated.into_iter().zip(vectors)
    {
        let unit = unit_vector(vector).ok_or_else(|| (synced, "empty embedding vector".into()))?;
        points.push(Point {
            id: qdrant::point_id(&format!("chat:{model}:{chat_id}:{id}")),
            vector: unit,
            payload: json!({
                "kind": "chat",
                "chat_id": chat_id,
                "author_id": author_id,
                "author_name": author_name,
                "created_at": created_at,
                "message_id": id,
                "telegram_message_id": telegram_id,
                "text": text,
                "model": model,
            }),
        });
    }
    Ok(points)
}

/// Syncs one bounded set of chat passes for the configured embedding model.
///
/// # Errors
///
/// Returns the failure reason together with the number of rows synced before it.
pub(crate) async fn sync_chat_points_passes(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
    passes: usize,
) -> Result<usize, (usize, String)> {
    let model = model();
    if model.is_empty() {
        return Ok(0);
    }
    let batch = config().memory.embedding_batch.max(1);
    let bounded_passes = passes.max(1);
    let max_chars = config().memory.embedding_max_chars;
    let (cursor_key, mut cursor_id) = prepare_chat_cursor(pool, client, &model)
        .await
        .map_err(|reason| (0, reason))?;
    let mut synced = 0_usize;
    let mut inferred_checked = config().memory.embedding_dim > 0;
    let batch_limit = i64::try_from(batch)
        .map_err(|error| (synced, format!("batch size out of range: {error}")))?;
    for _ in 0..bounded_passes {
        let rows: Vec<ChatMessageRow> = sqlx::query_as(
            "SELECT m.id, m.chat_id, \
                    CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, \
                    m.author_name, m.created_at, m.message_id, m.text \
             FROM chat_messages m \
             WHERE m.flags = 0 AND trim(m.text) <> '' AND m.id > ? \
             ORDER BY m.id LIMIT ?",
        )
        .bind(cursor_id)
        .bind(batch_limit)
        .fetch_all(pool)
        .await
        .map_err(|error| (synced, format!("database: {error}")))?;
        let Some(last_id) = rows.last().map(|row| row.0) else {
            break;
        };
        let scanned = rows.len();
        let points = embed_chat_rows(chat, rows, &model, max_chars, synced).await?;
        if !points.is_empty() {
            if !inferred_checked {
                let inferred = points.first().map_or(0, |point| point.vector.len());
                let recreated = client
                    .ensure(inferred)
                    .await
                    .map_err(|reason| (synced, reason))?;
                inferred_checked = true;
                if recreated && cursor_id > 0 {
                    cursor_id = 0;
                    set_meta(pool, &cursor_key, "0").await;
                    continue;
                }
            }
            client
                .upsert(&points)
                .await
                .map_err(|reason| (synced, reason))?;
            synced = synced.saturating_add(points.len());
        }
        cursor_id = last_id;
        set_meta(pool, &cursor_key, &cursor_id.to_string()).await;
        if scanned < batch {
            break;
        }
    }
    Ok(synced)
}

/// Qdrant payload for one self fact, stamped with the embedding model.
fn self_payload(topic: &str, fact: &str, source_url: &str, model: &str) -> Value {
    json!({
        "kind": "self",
        "topic": topic,
        "fact": fact,
        "source_url": source_url,
        "updated_at": unix_now(),
        "model": model,
    })
}

/// Writes one code-verified fact through to Qdrant.
///
/// Owner directives (`source_url` empty) are deliberately never indexed: they
/// must stay fully injected on every turn, and a relevance threshold must never
/// drop them.
///
/// # Errors
///
/// Returns the embedding or Qdrant error that stopped the write.
pub(crate) async fn index_self_fact(
    chat: &ChatConfig,
    client: &QdrantClient,
    topic: &str,
    fact: &str,
    source_url: &str,
) -> Result<(), String> {
    if source_url.trim().is_empty() {
        return Ok(());
    }
    let model = model();
    if model.is_empty() {
        return Ok(());
    }
    let vector = embed_self_fact(chat, topic, fact).await?;
    let _: bool = client.ensure(vector.len()).await?;
    client
        .upsert(&[Point {
            id: self_point_id(topic),
            vector,
            payload: self_payload(topic, fact, source_url, &model),
        }])
        .await
}

/// Embeds one self fact as a unit vector.
///
/// # Errors
///
/// Returns the embedding error, or a message for an empty vector.
async fn embed_self_fact(chat: &ChatConfig, topic: &str, fact: &str) -> Result<Vec<f32>, String> {
    let text = truncate_text(
        &format!("{topic}: {fact}"),
        config().memory.embedding_max_chars,
    );
    embed_texts(chat, slice::from_ref(&text))
        .await?
        .into_iter()
        .next()
        .and_then(unit_vector)
        .ok_or_else(|| "empty embedding vector".to_owned())
}

/// Deletes the points of self-fact topics that disappeared from SQLite.
///
/// # Errors
///
/// Returns the Qdrant deletion error.
pub(crate) async fn delete_self_points(
    client: &QdrantClient,
    topics: &[String],
) -> Result<(), String> {
    let ids: Vec<u64> = topics.iter().map(|topic| self_point_id(topic)).collect();
    client.delete(&ids).await
}

/// Whether a mirrored payload still matches the current fact, source, and model.
fn self_payload_matches(payload: &Value, model: &str, fact: &str, source_url: &str) -> bool {
    payload.get("model").and_then(Value::as_str) == Some(model)
        && payload.get("fact").and_then(Value::as_str) == Some(fact)
        && payload
            .get("source_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            == source_url
}

/// Ensures the self-fact collection exists and pre-embeds rows when needed.
///
/// With a zero `embedding_dim` the provider decides the dimension, so every row
/// is embedded first and the collection is created from the learned size.
/// Returns `None` when there is nothing to mirror.
///
/// # Errors
///
/// Returns the embedding or Qdrant error that stopped preparation.
async fn prepare_self_collection(
    chat: &ChatConfig,
    client: &QdrantClient,
    rows: &[(String, String, String)],
    batch: usize,
    dim: usize,
) -> Result<Option<HashMap<String, Vec<f32>>>, String> {
    if dim != 0 {
        let _: bool = client.ensure(dim).await?;
        return Ok(Some(HashMap::new()));
    }
    let mut precomputed: HashMap<String, Vec<f32>> = HashMap::new();
    for chunk in rows.chunks(batch) {
        let texts: Vec<String> = chunk
            .iter()
            .map(|(topic, fact, _)| {
                truncate_text(
                    &format!("{topic}: {fact}"),
                    config().memory.embedding_max_chars,
                )
            })
            .collect();
        let vectors = embed_texts_bulk(chat, &texts).await?;
        if vectors.len() != chunk.len() {
            return Err("embedding count mismatch".into());
        }
        for ((topic, _, _), vector) in chunk.iter().zip(vectors) {
            if let Some(unit) = unit_vector(vector) {
                let _previous = precomputed.insert(topic.clone(), unit);
            }
        }
    }
    match precomputed.values().next() {
        Some(first) => {
            let _: bool = client.ensure(first.len()).await?;
        }
        None => return Ok(None),
    }
    Ok(Some(precomputed))
}

/// Reconciles Qdrant with `bot_self_memory`.
///
/// One bounded scroll returns the mirrored points with payload, so a fact whose
/// text, source, or embedding model changed is re-embedded even when its point
/// id already exists. Points whose topic disappeared from SQLite are deleted.
///
/// # Errors
///
/// Returns the embedding, database, or Qdrant error that stopped the pass.
pub(crate) async fn sync_self_points(
    chat: &ChatConfig,
    pool: &SqlitePool,
    client: &QdrantClient,
) -> Result<usize, String> {
    let model = model();
    if model.is_empty() {
        return Ok(0);
    }
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT topic, fact, source_url FROM bot_self_memory \
         WHERE trim(source_url) <> '' ORDER BY updated_at DESC, topic ASC LIMIT ?",
    )
    .bind(config().code.memory_max_rows)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("database: {error}"))?;
    let batch = config().memory.embedding_batch.max(1);
    let dim = config().memory.embedding_dim;
    let Some(precomputed) = prepare_self_collection(chat, client, &rows, batch, dim).await? else {
        return Ok(0);
    };
    let remote: HashMap<u64, Value> = client
        .scroll(self_kind_filter(), 512)
        .await?
        .into_iter()
        .map(|hit| (hit.id, hit.payload))
        .collect();
    let current: HashSet<u64> = rows
        .iter()
        .map(|(topic, _, _)| self_point_id(topic))
        .collect();
    let stale: Vec<u64> = remote
        .keys()
        .filter(|id| !current.contains(id))
        .copied()
        .collect();
    let missing: Vec<&(String, String, String)> = rows
        .iter()
        .filter(|(topic, fact, source_url)| {
            remote
                .get(&self_point_id(topic))
                .is_none_or(|payload| !self_payload_matches(payload, &model, fact, source_url))
        })
        .collect();
    let mut synced = 0_usize;
    for chunk in missing.chunks(batch) {
        let vectors: Vec<Vec<f32>> = if dim == 0 {
            chunk
                .iter()
                .filter_map(|(topic, _, _)| precomputed.get(topic).cloned())
                .collect()
        } else {
            let texts: Vec<String> = chunk
                .iter()
                .map(|(topic, fact, _)| {
                    truncate_text(
                        &format!("{topic}: {fact}"),
                        config().memory.embedding_max_chars,
                    )
                })
                .collect();
            let vectors = embed_texts_bulk(chat, &texts).await?;
            if vectors.len() != chunk.len() {
                return Err("embedding count mismatch".into());
            }
            vectors.into_iter().filter_map(unit_vector).collect()
        };
        let mut points = Vec::with_capacity(vectors.len());
        for ((topic, fact, source_url), vector) in chunk.iter().zip(vectors) {
            points.push(Point {
                id: self_point_id(topic),
                vector,
                payload: self_payload(topic, fact, source_url, &model),
            });
        }
        client.upsert(&points).await?;
        synced = synced.saturating_add(points.len());
    }
    client.delete(&stale).await?;
    Ok(synced)
}

/// Top facts for one turn, ordered by semantic score.
///
/// Returns an empty vector when the index has no fact for the current model;
/// callers then keep the full SQLite injection so no fact is lost.
///
/// # Errors
///
/// Returns the embedding or Qdrant error that stopped the query.
pub(crate) async fn search_self_facts(
    chat: &ChatConfig,
    client: &QdrantClient,
    query: &str,
    limit: usize,
) -> Result<Vec<SelfFact>, String> {
    let model = model();
    if model.is_empty() {
        return Ok(Vec::new());
    }
    let text = truncate_text(query, config().memory.embedding_max_chars);
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let vector = embed_texts(chat, slice::from_ref(&text))
        .await?
        .into_iter()
        .next()
        .and_then(unit_vector)
        .ok_or_else(|| "empty embedding vector".to_owned())?;
    let _: bool = client.ensure(vector.len()).await?;
    let hits = client
        .query(&vector, self_filter(&model), limit, 0.0)
        .await?;
    Ok(hits
        .into_iter()
        .filter_map(|hit| {
            let topic = hit.payload.get("topic")?.as_str()?.to_owned();
            let fact = hit.payload.get("fact")?.as_str()?.to_owned();
            let source_url = hit
                .payload
                .get("source_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            Some(SelfFact {
                topic,
                fact,
                source_url,
            })
        })
        .collect())
}
