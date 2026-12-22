//! Strict Qdrant operations for the dedicated selector collection.
//!
//! Queries here are read-only; only the indexer calls `ensure_selector` and
//! writes named-vector points.

use crate::qdrant::{Hit, QdrantClient, parse_hits};
use crate::*;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

/// Maximum serialized selector query body.
pub(crate) const SELECTOR_QUERY_MAX_BYTES: usize = 0x0002_0000;

/// Payload fields indexed on selector collections.
const SELECTOR_PAYLOAD_INDEXES: [(&str, &str); 8] = [
    ("kind", "keyword"),
    ("chat_id", "integer"),
    ("model", "keyword"),
    ("index_version", "keyword"),
    ("policy_version", "keyword"),
    ("message_id", "integer"),
    ("created_at", "integer"),
    ("author_id", "integer"),
];

/// Selector collections already verified by this process.
static SELECTOR_READY: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Clears cached selector readiness for one identity after a 404 response.
pub(crate) fn clear_selector_ready(identity: &str) {
    let prefix = format!("{identity}|selector|");
    if let Ok(mut ready) = SELECTOR_READY.lock() {
        ready.retain(|key| !key.starts_with(&prefix));
    }
}

/// One selector point carrying both named vectors.
#[derive(Clone, Debug)]
pub(crate) struct SelectorPoint {
    /// Allocated monotonic point id.
    pub id: u64,
    /// Vector for the source-only text.
    pub singleton: Vec<f32>,
    /// Vector for the contextual window.
    pub context: Vec<f32>,
    /// Selector payload.
    pub payload: Value,
}

/// One bounded selector scroll page.
#[derive(Clone, Debug)]
pub(crate) struct SelectorScrollPage {
    /// Points returned on this page.
    pub hits: Vec<Hit>,
    /// Opaque offset for the next page, when more points exist.
    pub next_offset: Option<Value>,
}

/// Whether an existing collection has the required named vectors.
fn selector_vectors_match(vectors: &Value, dim: usize) -> bool {
    ["singleton", "context"].into_iter().all(|name| {
        let Some(vector) = vectors.get(name) else {
            return false;
        };
        vector
            .get("size")
            .and_then(Value::as_u64)
            .and_then(|size| usize::try_from(size).ok().filter(|parsed| *parsed == dim))
            .is_some()
            && vector.get("distance").and_then(Value::as_str) == Some("Cosine")
    })
}

/// Builds the selector query body without a score threshold.
pub(crate) fn selector_query_body(
    vector: &[f32],
    using: &str,
    filter: &Value,
    limit: usize,
) -> Value {
    json!({
        "query": vector,
        "using": using,
        "filter": filter,
        "limit": limit.max(1),
        "with_payload": true,
        "params": {"exact": true},
    })
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "selector-only operations live in their own module"
)]
impl QdrantClient {
    /// Returns whether this process has already verified selector readiness.
    pub(crate) fn selector_ready_cached(&self, dim: usize) -> bool {
        let ready_key = format!("{}|selector|{dim}", self.identity());
        SELECTOR_READY
            .lock()
            .is_ok_and(|ready| ready.contains(&ready_key))
    }

    /// Caches verified selector readiness for this endpoint/collection/dimension.
    pub(crate) fn cache_selector_ready(&self, dim: usize) {
        let ready_key = format!("{}|selector|{dim}", self.identity());
        if let Ok(mut ready) = SELECTOR_READY.lock() {
            let _: bool = ready.insert(ready_key);
        }
    }

    /// Checks and verifies an existing selector collection without creating it.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failure or any collection shape mismatch.
    pub(crate) async fn selector_collection_exists(&self, dim: usize) -> Result<bool, String> {
        if dim == 0 || dim > 8192 {
            return Err("qdrant dimension".into());
        }
        if self.selector_ready_cached(dim) {
            return Ok(true);
        }
        let path = format!("/collections/{}", self.collection_name());
        let info = self
            .send(reqwest::Method::GET, &path, None, &[200, 404], false)
            .await?;
        let Some(result) = info.get("result") else {
            return Ok(false);
        };
        let vectors = result
            .pointer("/config/params/vectors")
            .unwrap_or(&Value::Null);
        if !selector_vectors_match(vectors, dim) {
            return Err("selector_index_mismatch".into());
        }
        self.cache_selector_ready(dim);
        Ok(true)
    }

    /// Strictly creates the selector collection and payload indexes.
    ///
    /// Callers must durably mark selector chats for rebuild before calling
    /// this method, then cache readiness only after creation succeeds.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failure or any collection shape mismatch.
    pub(crate) async fn create_selector_collection(&self, dim: usize) -> Result<(), String> {
        if dim == 0 || dim > 8192 {
            return Err("qdrant dimension".into());
        }
        let path = format!("/collections/{}", self.collection_name());
        let create = json!({
            "vectors": {
                "singleton": {"size": dim, "distance": "Cosine"},
                "context": {"size": dim, "distance": "Cosine"},
            },
            "on_disk_payload": true,
        });
        drop(
            self.send(reqwest::Method::PUT, &path, Some(create), &[200, 409], true)
                .await?,
        );
        let verify = self
            .send(reqwest::Method::GET, &path, None, &[200], false)
            .await?;
        let vectors = verify
            .pointer("/result/config/params/vectors")
            .unwrap_or(&Value::Null);
        if !selector_vectors_match(vectors, dim) {
            return Err("selector_index_mismatch".into());
        }
        for (field, schema) in SELECTOR_PAYLOAD_INDEXES {
            let body = json!({"field_name": field, "field_schema": schema});
            drop(
                self.send(
                    reqwest::Method::PUT,
                    &format!("/collections/{}/index", self.collection_name()),
                    Some(body),
                    &[200, 400, 409],
                    true,
                )
                .await?,
            );
        }
        Ok(())
    }

    /// Upserts selector points with both named vectors and waits for ack.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub(crate) async fn upsert_selector(&self, points: &[SelectorPoint]) -> Result<(), String> {
        if points.is_empty() {
            return Ok(());
        }
        let body = json!({
            "points": points
                .iter()
                .map(|point| json!({
                    "id": point.id,
                    "vector": {"singleton": point.singleton, "context": point.context},
                    "payload": point.payload,
                }))
                .collect::<Vec<_>>(),
        });
        self.send(
            reqwest::Method::PUT,
            &format!("/collections/{}/points", self.collection_name()),
            Some(body),
            &[200],
            true,
        )
        .await
        .map(|_value| ())
    }

    /// Queries one named selector vector under the shared active-id filter.
    ///
    /// # Errors
    ///
    /// Returns an error when the serialized body exceeds the cap or the request fails.
    pub(crate) async fn query_selector(
        &self,
        vector: &[f32],
        using: &str,
        filter: Value,
        limit: usize,
    ) -> Result<Vec<Hit>, String> {
        let body = selector_query_body(vector, using, &filter, limit);
        let serialized = body.to_string();
        if serialized.len() > SELECTOR_QUERY_MAX_BYTES {
            return Err("selector_query_too_large".into());
        }
        let value = self
            .send_serialized(
                reqwest::Method::POST,
                &format!("/collections/{}/points/query", self.collection_name()),
                Some(serialized),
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

    /// Scrolls one bounded selector page with an optional offset.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails or the response shape is wrong.
    pub(crate) async fn scroll_selector_page(
        &self,
        filter: Value,
        limit: usize,
        offset: Option<Value>,
        with_vector: bool,
    ) -> Result<SelectorScrollPage, String> {
        let mut body = serde_json::Map::new();
        drop(body.insert("filter".to_owned(), filter));
        drop(body.insert("limit".to_owned(), json!(limit.max(1))));
        drop(body.insert("with_payload".to_owned(), json!(true)));
        drop(body.insert("with_vector".to_owned(), json!(with_vector)));
        if let Some(offset_value) = offset {
            drop(body.insert("offset".to_owned(), offset_value));
        }
        let value = self
            .send(
                reqwest::Method::POST,
                &format!("/collections/{}/points/scroll", self.collection_name()),
                Some(Value::Object(body)),
                &[200],
                false,
            )
            .await?;
        let result = value
            .get("result")
            .ok_or_else(|| "qdrant scroll shape".to_owned())?;
        let points = result
            .get("points")
            .and_then(Value::as_array)
            .ok_or_else(|| "qdrant scroll shape".to_owned())?;
        let next_offset = result
            .get("next_page_offset")
            .filter(|candidate| !candidate.is_null())
            .cloned();
        Ok(SelectorScrollPage {
            hits: parse_hits(points, limit),
            next_offset,
        })
    }
}
