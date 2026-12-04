//! JSON endpoints behind `Authorization: tma <initData>`.
//!
//! Authorization is the first statement in every handler; nothing in this
//! module writes SQL against `bot_self_memory` or the chat memory tables
//! directly, because the chat tools and the UI must share one write path
//! (safety filters, eviction, Qdrant write-through, soft-delete).

use crate::web::WebState;
use crate::*;
use axum::Json;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post, put};

/// Upper bound on the global memory listing; rows stay in the table until
/// eviction, so the editor must not inherit `code.memory_max_rows`.
const MEMORY_LIMIT: i64 = 1000;

/// The `/api/*` surface, closed by one authorization layer.
///
/// The layer runs before any body extractor, so an unauthenticated peer is
/// rejected from the headers alone instead of streaming up to
/// `web.max_body_bytes` first.
pub(crate) fn router(state: WebState) -> Router<WebState> {
    Router::new()
        .route("/memory", get(list_memory).post(create_memory))
        .route("/memory/{topic}", put(update_memory).delete(delete_memory))
        .route(
            "/config",
            get(web_api_config::get_config).put(web_api_config::put_config),
        )
        .route("/chats", get(web_api_chats::list_chats))
        .route(
            "/chats/{chat_id}",
            put(web_api_chats::update_chat).delete(web_api_chats::delete_chat),
        )
        .route(
            "/chats/{chat_id}/memory",
            get(web_api_chats::get_chat_memory)
                .put(web_api_chats::put_chat_memory)
                .delete(web_api_chats::delete_chat_memory),
        )
        .route(
            "/chats/{chat_id}/forget",
            post(web_api_chats::forget_chat_message),
        )
        .route_layer(middleware::from_fn_with_state(state, require_owner))
}

/// Rejects requests that fail owner authentication and forwards the rest.
async fn require_owner(State(state): State<WebState>, request: Request, next: Next) -> Response {
    match authenticate(&state, request.headers()) {
        Some(response) => response,
        None => next.run(request).await,
    }
}

#[derive(serde::Serialize)]
/// JSON body carrying one human-readable error message.
struct ErrorBody {
    /// Message shown to the Mini App.
    error: String,
}

/// Builds a JSON error response with the given status.
pub(crate) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: message.into(),
        }),
    )
        .into_response()
}

/// Returns the rejection response when the headers carry no valid owner auth.
fn authenticate(state: &WebState, headers: &HeaderMap) -> Option<Response> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let Some(init_data) = web_auth::init_data_from_authorization(header) else {
        return Some(error(
            StatusCode::UNAUTHORIZED,
            "нужна авторизация Telegram",
        ));
    };
    match web_auth::verify(
        init_data,
        &state.bot_token,
        state.settings.owner_id,
        config().web.auth_max_age_secs,
    ) {
        Ok(_) => None,
        Err(web_auth::AuthError::NotOwner { user_id }) => {
            // A valid signed payload for another user cannot be forged, so this
            // is the one rejection worth a warning.
            tracing::warn!(user_id, "mini app auth rejected: not owner");
            Some(error(StatusCode::FORBIDDEN, "доступ только владельцу бота"))
        }
        Err(reason) => {
            // Anyone who can reach the listener can produce these, and every
            // formatted event lands in the bounded ring behind `read_logs`:
            // warn-level here would let a prober flush the owner's diagnostics.
            // The payload itself is never logged: it is a bearer credential.
            tracing::debug!(reason = ?reason, "mini app auth rejected");
            Some(error(
                StatusCode::UNAUTHORIZED,
                "нужна авторизация Telegram",
            ))
        }
    }
}

#[derive(serde::Serialize)]
/// One global memory row as rendered by the Mini App.
struct MemoryItem {
    /// Memory topic used as the row key.
    topic: String,
    /// Stored fact text.
    fact: String,
    /// Source URL the fact was derived from; empty for an owner directive.
    source_url: String,
    /// Unix timestamp of the last update.
    updated_at: i64,
    /// Maximum topic length the editor accepts.
    topic_max_chars: usize,
    /// Maximum fact length the editor accepts.
    fact_max_chars: usize,
}

impl MemoryItem {
    /// Converts a stored fact into its wire representation.
    fn from_fact(fact: self_memory::SelfFact) -> Self {
        Self {
            topic: fact.topic,
            fact: fact.fact,
            source_url: fact.source_url,
            updated_at: fact.updated_at,
            topic_max_chars: config().code.topic_max_chars,
            fact_max_chars: config().code.fact_max_chars,
        }
    }
}

/// Lists every stored global memory row.
pub(crate) async fn list_memory(State(state): State<WebState>) -> Response {
    self_memory::list_self_facts(&state.settings.database, MEMORY_LIMIT)
        .await
        .map_or_else(
            |_| {
                tracing::warn!(stage = "web-memory-list", "memory read failed");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "не удалось прочитать память",
                )
            },
            |rows| {
                let items: Vec<MemoryItem> = rows.into_iter().map(MemoryItem::from_fact).collect();
                Json(items).into_response()
            },
        )
}

#[derive(serde::Deserialize)]
/// A new memory row submitted by the Mini App.
pub(crate) struct MemoryCreate {
    /// Memory topic used as the row key.
    pub topic: String,
    /// Fact text.
    pub fact: String,
    /// Source URL; empty creates an owner directive.
    #[serde(default)]
    pub source_url: String,
}

/// Creates one memory row through the shared write path.
pub(crate) async fn create_memory(
    State(state): State<WebState>,
    Json(edit): Json<MemoryCreate>,
) -> Response {
    let Some(key) = topic_key(&edit.topic) else {
        return error(
            StatusCode::BAD_REQUEST,
            "topic пустой или длиннее допустимого",
        );
    };
    if edit.fact.trim().is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "пустой факт; для удаления есть DELETE",
        );
    }
    let Some(chat) = state.settings.chat.as_ref() else {
        return error(
            StatusCode::CONFLICT,
            "правка памяти недоступна: LLM не настроен",
        );
    };
    if let Err(reason) = self_memory::record_self_fact(
        chat,
        &state.settings.database,
        &chat.code_dir,
        key,
        &edit.fact,
        &edit.source_url,
    )
    .await
    {
        return memory_failure(reason);
    }
    memory_item(
        &state.settings.database,
        &self_memory::normalized_topic(key),
    )
    .await
}

#[derive(serde::Deserialize)]
/// Replacement submitted for one memory row.
pub(crate) struct MemoryEdit {
    /// New fact text.
    pub fact: String,
    /// New source URL; absent keeps the stored one.
    #[serde(default)]
    pub source_url: Option<String>,
    /// New topic key; absent keeps the stored one.
    #[serde(default)]
    pub new_topic: Option<String>,
}

/// Rewrites one stored memory row, owner directives included.
pub(crate) async fn update_memory(
    State(state): State<WebState>,
    Path(topic): Path<String>,
    Json(edit): Json<MemoryEdit>,
) -> Response {
    let Some(key) = topic_key(&topic) else {
        return error(StatusCode::NOT_FOUND, "запись не найдена");
    };
    let Some(chat) = state.settings.chat.as_ref() else {
        return error(
            StatusCode::CONFLICT,
            "правка памяти недоступна: LLM не настроен",
        );
    };
    let existing = match self_memory::get_self_fact(&state.settings.database, key).await {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать память",
            );
        }
    };
    let source_url = edit
        .source_url
        .as_deref()
        .map_or(existing.source_url.as_str(), str::trim);
    let new_topic = match edit.new_topic.as_deref() {
        None => key,
        Some(raw) => match topic_key(raw) {
            Some(candidate) => candidate,
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "topic пустой или длиннее допустимого",
                );
            }
        },
    };
    match self_memory::update_self_fact(
        chat,
        &state.settings.database,
        &chat.code_dir,
        key,
        new_topic,
        &edit.fact,
        source_url,
    )
    .await
    {
        Ok(()) => {
            memory_item(
                &state.settings.database,
                &self_memory::normalized_topic(new_topic),
            )
            .await
        }
        Err(self_memory::MemoryWriteError::NotFound) => {
            error(StatusCode::NOT_FOUND, "запись не найдена")
        }
        Err(self_memory::MemoryWriteError::Conflict(reason)) => error(StatusCode::CONFLICT, reason),
        Err(self_memory::MemoryWriteError::Rejected(reason)) => {
            error(StatusCode::BAD_REQUEST, reason)
        }
        Err(self_memory::MemoryWriteError::Storage(reason)) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, reason)
        }
    }
}

/// Deletes any exact memory topic, owner directives included.
pub(crate) async fn delete_memory(
    State(state): State<WebState>,
    Path(topic): Path<String>,
) -> Response {
    let Some(key) = topic_key(&topic) else {
        return error(StatusCode::NOT_FOUND, "запись не найдена");
    };
    match self_memory::delete_self_topic_any(&state.settings.database, key).await {
        Ok(true) => Json(serde_json::json!({ "deleted": true, "topic": key })).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(reason) => error(StatusCode::INTERNAL_SERVER_ERROR, reason),
    }
}

/// Reads one row after a write and renders it, or reports the missing row.
async fn memory_item(pool: &SqlitePool, topic: &str) -> Response {
    match self_memory::get_self_fact(pool, topic).await {
        Ok(Some(row)) => Json(MemoryItem::from_fact(row)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось прочитать память",
        ),
    }
}

/// Maps a `record_self_fact` failure to its HTTP status.
fn memory_failure(reason: String) -> Response {
    let status = match reason.as_str() {
        self_memory::STORE_FACT_FAILURE | self_memory::MEMORY_UPDATE_FAILURE => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
        _ => StatusCode::BAD_REQUEST,
    };
    error(status, reason)
}

/// Existing rows have at most `code.topic_max_chars` characters, so anything
/// longer cannot be a row and must not reach the database.
fn topic_key(raw: &str) -> Option<&str> {
    let topic = raw.trim();
    (!topic.is_empty() && topic.chars().count() <= config().code.topic_max_chars).then_some(topic)
}
