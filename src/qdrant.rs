//! Bounded REST client for the Qdrant vector index.
//!
//! Qdrant is the sole vector store for chat history and code facts; SQLite
//! keeps the raw `chat_messages` log, summaries, and `bot_self_memory` rows.
//! Every request here has a deadline and a response byte cap, so an absent or
//! slow service can only make retrieval fall back to SQLite lexical matching;
//! it cannot stall a turn or grow memory without bound.
//!
//! The collection uses one unnamed cosine vector per point and payload
//! filtering only: indexes on `kind`, `chat_id`, `author_id`, `created_at`,
//! `model`, `topic`, and `source_url` are created on first use.

use crate::prelude::*;
use crate::qdrant_selector;
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

/// Payload fields indexed on first use of a collection.
const PAYLOAD_INDEXES: [(&str, &str); 7] = [
    ("chat_id", "integer"),
    ("author_id", "integer"),
    ("created_at", "integer"),
    ("kind", "keyword"),
    ("model", "keyword"),
    ("topic", "keyword"),
    ("source_url", "keyword"),
];

/// Collections already created by this process, keyed by endpoint and dimension.
static READY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Shared HTTP client with connection pooling.
static CLIENT: LazyLock<reqwest::Client> =
    LazyLock::new(|| reqwest::Client::builder().build().unwrap_or_default());

/// Shared HTTP client for all Qdrant requests.
fn http_client() -> &'static reqwest::Client {
    &CLIENT
}

/// Client bound to one Qdrant endpoint and collection.
#[derive(Clone, Debug)]
pub(crate) struct QdrantClient {
    /// Shared HTTP client.
    http: &'static reqwest::Client,
    /// Server base URL.
    base: Url,
    /// Collection name.
    collection: String,
    /// Per-request deadline.
    timeout: Duration,
    /// Response byte cap.
    max_bytes: usize,
}

/// One point to upsert.
#[derive(Clone, Debug)]
pub(crate) struct Point {
    /// Point id.
    pub id: u64,
    /// Cosine vector.
    pub vector: Vec<f32>,
    /// Point payload.
    pub payload: Value,
}

/// One point returned by a query or scroll.
#[derive(Clone, Debug)]
pub(crate) struct Hit {
    /// Point id.
    pub id: u64,
    /// Similarity score.
    pub score: f32,
    /// Point payload.
    pub payload: Value,
}

/// Stable 63-bit point id from a domain key. Qdrant accepts unsigned integers;
/// keeping the high bit clear avoids any client that reads ids as `i64`.
pub(crate) fn point_id(key: &str) -> u64 {
    let digest = Sha256::digest(key.as_bytes());
    let mut id = 0_u64;
    for byte in digest.iter().take(8) {
        id = (id << 8_u32) | u64::from(*byte);
    }
    id >> 1
}

/// Payload condition matching one exact value.
pub(crate) fn key_match(key: &str, value: Value) -> Value {
    let mut clause = serde_json::Map::new();
    drop(clause.insert("key".to_owned(), Value::String(key.to_owned())));
    let mut match_value = serde_json::Map::new();
    drop(match_value.insert("value".to_owned(), value));
    drop(clause.insert("match".to_owned(), Value::Object(match_value)));
    Value::Object(clause)
}

/// Payload condition matching any of the given values.
pub(crate) fn key_match_any(key: &str, values: &[&str]) -> Value {
    json!({"key": key, "match": {"any": values}})
}

/// Payload condition requiring a point id in the given set.
pub(crate) fn has_id(ids: &[u64]) -> Value {
    json!({"has_id": ids})
}

/// Payload condition bounding a numeric field to `[gte, lte]`.
pub(crate) fn key_range_inclusive(key: &str, gte: Option<i64>, lte: Option<i64>) -> Value {
    let mut range = serde_json::Map::new();
    if let Some(value) = gte {
        drop(range.insert("gte".to_owned(), json!(value)));
    }
    if let Some(value) = lte {
        drop(range.insert("lte".to_owned(), json!(value)));
    }
    json!({"key": key, "range": Value::Object(range)})
}

/// Payload condition bounding a numeric field to `[gte, lt)`.
pub(crate) fn key_range(key: &str, gte: Option<i64>, lt: Option<i64>) -> Value {
    let mut range = serde_json::Map::new();
    if let Some(value) = gte {
        drop(range.insert("gte".to_owned(), json!(value)));
    }
    if let Some(value) = lt {
        drop(range.insert("lt".to_owned(), json!(value)));
    }
    json!({"key": key, "range": Value::Object(range)})
}

/// Filter object combining required and forbidden clauses.
pub(crate) fn filter(must: Vec<Value>, must_not: Vec<Value>) -> Value {
    let mut clauses = serde_json::Map::new();
    if !must.is_empty() {
        drop(clauses.insert("must".to_owned(), Value::Array(must)));
    }
    if !must_not.is_empty() {
        drop(clauses.insert("must_not".to_owned(), Value::Array(must_not)));
    }
    Value::Object(clauses)
}

/// Point id from a JSON value in either unsigned or signed form.
fn id_of(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| u64::try_from(value.as_i64()?).ok())
}

impl QdrantClient {
    /// Builds a client bound to one collection from the current config.
    pub(crate) fn from_config() -> Option<Self> {
        let raw = config().memory.qdrant_url.trim();
        if raw.is_empty() {
            return None;
        }
        let base = Url::parse(raw).ok()?;
        Some(Self::new(
            base,
            config().memory.qdrant_collection.clone(),
            Duration::from_secs(config().memory.qdrant_timeout_secs.max(1)),
            config().memory.qdrant_max_response_bytes.max(64 * 1024),
        ))
    }

    /// Builds a client from explicit connection settings.
    pub(crate) fn new(base: Url, collection: String, timeout: Duration, max_bytes: usize) -> Self {
        Self {
            http: http_client(),
            base,
            collection,
            timeout,
            max_bytes,
        }
    }
    /// Endpoint and collection pair used as a ready-cache prefix.
    pub(crate) fn identity(&self) -> String {
        format!("{}|{}", self.base, self.collection)
    }

    /// Ready-cache key for one vector dimension.
    fn ready_key(&self, dim: usize) -> String {
        format!("{}|{}|{dim}", self.base, self.collection)
    }

    /// Full URL for an API path under the configured base.
    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        let prefix = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("{prefix}{path}"));
        url.set_query(None);
        url.set_fragment(None);
        url
    }

    /// Reads a response body under the byte cap and per-chunk deadline.
    ///
    /// # Errors
    ///
    /// Returns an error on timeout, transport failure, or an oversized body.
    async fn read_bounded(&self, mut response: reqwest::Response) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        loop {
            let next = time::timeout(self.timeout, response.chunk())
                .await
                .map_err(|error| format!("qdrant timeout: {error}"))?
                .map_err(|error| format!("qdrant transport: {error}"))?;
            let Some(chunk) = next else {
                break;
            };
            if body.len().saturating_add(chunk.len()) > self.max_bytes {
                return Err("qdrant response too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Sends one JSON request and decodes the response body.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failure, timeout, oversized body, an
    /// unexpected status, or invalid JSON.
    pub(crate) async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        accept: &[u16],
        wait: bool,
    ) -> Result<Value, String> {
        self.send_serialized(
            method,
            path,
            body.map(|payload| payload.to_string()),
            accept,
            wait,
        )
        .await
    }

    /// Sends an already serialized JSON body under the same bounds as `send`.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failure, timeout, oversized body, an
    /// unexpected status, or invalid JSON.
    pub(crate) async fn send_serialized(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<String>,
        accept: &[u16],
        wait: bool,
    ) -> Result<Value, String> {
        let mut url = self.url(path);
        if wait {
            // Acknowledge only after the operation is applied: the SQLite
            // cursor must never advance past a point the server has not stored.
            url.set_query(Some("wait=true"));
        }
        let mut request = self.http.request(method, url).timeout(self.timeout);
        if let Some(payload) = body {
            request = request
                .header("content-type", "application/json")
                .body(payload);
        }
        let response = time::timeout(self.timeout, request.send())
            .await
            .map_err(|error| format!("qdrant timeout: {error}"))?
            .map_err(|error| format!("qdrant transport: {error}"))?;
        let status = response.status().as_u16();
        let bytes = self.read_bounded(response).await?;
        if !accept.contains(&status) {
            if status == 404 {
                if let Ok(mut ready) = READY.lock() {
                    let prefix = format!("{}|", self.identity());
                    ready.retain(|key| !key.starts_with(&prefix));
                }
                qdrant_selector::clear_selector_ready(&self.identity());
            }
            return Err(format!("qdrant HTTP {status}"));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|error| format!("qdrant json: {error}"))
    }

    /// Creates the collection and its payload indexes once per endpoint,
    /// collection and dimension.
    ///
    /// A collection created with a different vector size is dropped and
    /// recreated so a dimension upgrade never sticks on HTTP 400.
    ///
    /// # Errors
    ///
    /// Returns an error when the dimension is out of bounds or any request fails.
    pub(crate) async fn ensure(&self, dim: usize) -> Result<bool, String> {
        if dim == 0 || dim > 8192 {
            return Err("qdrant dimension".into());
        }
        let key = self.ready_key(dim);
        if READY.lock().is_ok_and(|ready| ready.contains(&key)) {
            return Ok(false);
        }
        let create = json!({
            "vectors": {"size": dim, "distance": "Cosine"},
            "on_disk_payload": true,
        });
        let path = format!("/collections/{}", self.collection);
        let response = self
            .send(
                reqwest::Method::PUT,
                &path,
                Some(create.clone()),
                &[200, 400, 409],
                true,
            )
            .await?;
        let mut existing = response
            .pointer("/result/config/params/vectors/size")
            .and_then(Value::as_u64);
        if existing.is_none() && response.pointer("/status/error").is_some() {
            let info = self
                .send(reqwest::Method::GET, &path, None, &[200, 404], false)
                .await?;
            existing = info
                .pointer("/result/config/params/vectors/size")
                .and_then(Value::as_u64);
        }
        let recreated = existing
            .is_some_and(|existing_dim| usize::try_from(existing_dim).unwrap_or_default() != dim);
        if recreated {
            self.recreate(create).await?;
        }
        for (field, schema) in PAYLOAD_INDEXES {
            let body = json!({"field_name": field, "field_schema": schema});
            drop(
                self.send(
                    reqwest::Method::PUT,
                    &format!("/collections/{}/index", self.collection),
                    Some(body),
                    &[200, 400, 409],
                    true,
                )
                .await?,
            );
        }
        if let Ok(mut ready) = READY.lock() {
            let prefix = format!("{}|", self.identity());
            ready.retain(|entry| !entry.starts_with(&prefix));
            let _: bool = ready.insert(key);
        }
        Ok(recreated)
    }

    /// Drops the collection and creates it again with `create`.
    ///
    /// # Errors
    ///
    /// Returns an error when the delete or the create request fails.
    async fn recreate(&self, create: Value) -> Result<(), String> {
        let path = format!("/collections/{}", self.collection);
        drop(
            self.send(reqwest::Method::DELETE, &path, None, &[200, 404], true)
                .await?,
        );
        drop(
            self.send(
                reqwest::Method::PUT,
                &path,
                Some(create),
                &[200, 400, 409],
                true,
            )
            .await?,
        );
        Ok(())
    }

    /// Upserts points, waiting for the server to apply them.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub(crate) async fn upsert(&self, points: &[Point]) -> Result<(), String> {
        if points.is_empty() {
            return Ok(());
        }
        let body = json!({
            "points": points
                .iter()
                .map(|point| json!({
                    "id": point.id,
                    "vector": point.vector,
                    "payload": point.payload,
                }))
                .collect::<Vec<_>>(),
        });
        self.send(
            reqwest::Method::PUT,
            &format!("/collections/{}/points", self.collection),
            Some(body),
            &[200],
            true,
        )
        .await
        .map(|_| ())
    }

    /// Searches the collection by vector under `filter`.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails or the response shape is wrong.
    pub(crate) async fn query(
        &self,
        vector: &[f32],
        filter: Value,
        limit: usize,
        min_score: f32,
    ) -> Result<Vec<Hit>, String> {
        let body = json!({
            "query": vector,
            "filter": filter,
            "limit": limit.max(1),
            "with_payload": true,
            "score_threshold": min_score,
        });
        let value = self
            .send(
                reqwest::Method::POST,
                &format!("/collections/{}/points/query", self.collection),
                Some(body),
                &[200],
                false,
            )
            .await?;
        let points = value
            .get("result")
            .and_then(|result| result.get("points"))
            .and_then(Value::as_array)
            .ok_or_else(|| "qdrant query shape".to_owned())?;
        Ok(parse_hits(points, limit))
    }

    /// Returns the collection name bound to this client.
    pub(crate) fn collection_name(&self) -> &str {
        &self.collection
    }

    /// Returns the configured response byte cap.
    pub(crate) const fn max_response_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Deletes points by id, waiting for the server to apply it.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub(crate) async fn delete(&self, ids: &[u64]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let body = json!({"points": ids});
        self.send(
            reqwest::Method::POST,
            &format!("/collections/{}/points/delete", self.collection),
            Some(body),
            &[200],
            true,
        )
        .await
        .map(|_| ())
    }

    /// Lists points matching `filter` without vectors.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails or the response shape is wrong.
    pub(crate) async fn scroll(&self, filter: Value, limit: usize) -> Result<Vec<Hit>, String> {
        let body = json!({
            "filter": filter,
            "limit": limit.max(1),
            "with_payload": true,
            "with_vector": false,
        });
        let value = self
            .send(
                reqwest::Method::POST,
                &format!("/collections/{}/points/scroll", self.collection),
                Some(body),
                &[200],
                false,
            )
            .await?;
        let points = value
            .get("result")
            .and_then(|result| result.get("points"))
            .and_then(Value::as_array)
            .ok_or_else(|| "qdrant scroll shape".to_owned())?;
        Ok(parse_hits(points, limit))
    }
}

/// Converts a points array into hits, skipping malformed entries.
pub(crate) fn parse_hits(points: &[Value], limit: usize) -> Vec<Hit> {
    let mut hits = Vec::with_capacity(points.len().min(limit));
    for point in points {
        let Some(id) = point.get("id").and_then(id_of) else {
            continue;
        };
        let score = point
            .get("score")
            .and_then(|value| serde_json::from_value::<f32>(value.clone()).ok())
            .unwrap_or(0.0);
        let payload = point.get("payload").cloned().unwrap_or(Value::Null);
        hits.push(Hit { id, score, payload });
    }
    hits
}
