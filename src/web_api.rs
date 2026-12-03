//! JSON endpoints behind `Authorization: tma <initData>`.
//!
//! Authorization is the first statement in every handler; nothing in this
//! module writes SQL against `bot_self_memory` directly, because the chat tool
//! and the UI must share one write path (safety filters, eviction, Qdrant
//! write-through).

use crate::web::WebState;
use crate::web_config::{EditKind, EditValue};
use crate::*;
use axum::Json;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, put};

/// The `/api/*` surface, closed by one authorization layer.
///
/// The layer runs before any body extractor, so an unauthenticated peer is
/// rejected from the headers alone instead of streaming up to
/// `web.max_body_bytes` first.
pub(crate) fn router(state: WebState) -> Router<WebState> {
    Router::new()
        .route("/memory", get(list_memory))
        .route("/memory/{topic}", put(update_memory).delete(delete_memory))
        .route("/config", get(get_config).put(put_config))
        .route("/chats", get(list_chats))
        .route("/chats/{chat_id}", put(update_chat).delete(delete_chat))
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
fn error(status: StatusCode, message: impl Into<String>) -> Response {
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
    /// Source URL the fact was derived from.
    source_url: String,
    /// Unix timestamp of the last update.
    updated_at: i64,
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
            fact_max_chars: config().code.fact_max_chars,
        }
    }
}

/// Lists stored global memory rows.
pub(crate) async fn list_memory(State(state): State<WebState>) -> Response {
    self_memory::list_self_facts(&state.settings.database, config().code.memory_max_rows)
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
/// Replacement fact submitted for one memory topic.
pub(crate) struct MemoryEdit {
    /// New fact text.
    pub fact: String,
}

/// Rewrites the fact of one owner-sourced memory row.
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
    if existing.source_url.trim().is_empty() {
        return error(
            StatusCode::CONFLICT,
            "записи владельца правятся только через remember_self",
        );
    }
    if edit.fact.trim().is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "пустой факт; для удаления есть DELETE",
        );
    }
    if let Err(reason) = self_memory::record_self_fact(
        chat,
        &state.settings.database,
        &chat.code_dir,
        key,
        &edit.fact,
        &existing.source_url,
    )
    .await
    {
        // `record_self_fact` has no error type: its two storage failures are
        // fixed strings, everything else is a rejected value.
        let status = match reason.as_str() {
            self_memory::STORE_FACT_FAILURE | self_memory::MEMORY_UPDATE_FAILURE => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            _ => StatusCode::BAD_REQUEST,
        };
        return error(status, reason);
    }
    match self_memory::get_self_fact(&state.settings.database, key).await {
        Ok(Some(row)) => Json(MemoryItem::from_fact(row)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось прочитать память",
        ),
    }
}

/// Deletes one owner-sourced memory row.
pub(crate) async fn delete_memory(
    State(state): State<WebState>,
    Path(topic): Path<String>,
) -> Response {
    let Some(key) = topic_key(&topic) else {
        return error(StatusCode::NOT_FOUND, "запись не найдена");
    };
    match self_memory::get_self_fact(&state.settings.database, key).await {
        Ok(Some(row)) if !row.source_url.trim().is_empty() => {}
        Ok(Some(_)) => {
            return error(
                StatusCode::CONFLICT,
                "записи владельца удаляются только через remember_self",
            );
        }
        Ok(None) => return error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать память",
            );
        }
    }
    match self_memory::delete_self_topic(&state.settings.database, topic.as_str()).await {
        Ok(true) => Json(serde_json::json!({ "deleted": true, "topic": topic })).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "запись не найдена"),
        Err(reason) => error(StatusCode::INTERNAL_SERVER_ERROR, reason.as_str()),
    }
}

/// Returns every editable config key with its current value.
pub(crate) async fn get_config() -> Response {
    Json(web_config::ConfigEditor::resolve().describe(config())).into_response()
}

#[derive(serde::Deserialize)]
/// One config key update submitted by the Mini App.
pub(crate) struct ConfigEdit {
    /// Editable key name.
    pub key: String,
    /// New value, validated against the key's kind.
    pub value: Value,
}

/// Validates and writes one config key update.
pub(crate) async fn put_config(
    State(state): State<WebState>,
    Json(edit): Json<ConfigEdit>,
) -> Response {
    let Some(entry) = web_config::EDITABLE
        .iter()
        .find(|entry| entry.key == edit.key)
    else {
        return error(StatusCode::BAD_REQUEST, "неизвестный ключ");
    };
    let value = match entry.kind {
        EditKind::Int => match edit.value.as_i64() {
            Some(number) if number >= 0 => EditValue::Int(number),
            _ => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("{} ожидает неотрицательное целое число", entry.key),
                );
            }
        },
        EditKind::Str => match edit.value.as_str() {
            Some(text) => EditValue::Str(text.to_owned()),
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("{} ожидает строку", entry.key),
                );
            }
        },
    };
    let _guard = state.config_lock.lock().await;
    let editor = web_config::ConfigEditor::resolve();
    match editor.write(entry.key, &value).await {
        Ok(()) => {
            tracing::info!(key = entry.key, "config.toml edited from mini app");
            Json(serde_json::json!({
                "key": entry.key,
                "value": value,
                "restart_required": true,
            }))
            .into_response()
        }
        Err(failure) => {
            let internal = failure.is_internal();
            if internal {
                tracing::error!(
                    key = entry.key,
                    reason = failure.message(),
                    "config.toml write failed"
                );
            }
            let status = if internal {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::BAD_REQUEST
            };
            error(status, failure.message().to_owned())
        }
    }
}

#[derive(serde::Serialize)]
/// Effective router settings of one chat.
struct ChatSettingsItem {
    /// Chat identifier.
    chat_id: i64,
    /// Effective router mode name.
    router_mode: &'static str,
    /// Effective minimum confidence.
    router_min_confidence: f64,
}

#[derive(serde::Serialize)]
/// Global router defaults used when a chat has no row.
struct ChatDefaults {
    /// Global router mode name.
    router_mode: &'static str,
    /// Global minimum confidence.
    router_min_confidence: f64,
}

#[derive(serde::Serialize)]
/// Listing returned by the chat settings endpoint.
struct ChatSettingsList {
    /// Values applied to chats without stored overrides.
    defaults: ChatDefaults,
    /// Per-chat effective values.
    chats: Vec<ChatSettingsItem>,
}

/// Projects effective router settings into the wire shape.
const fn chat_item(chat_id: i64, settings: ChatRouterSettings) -> ChatSettingsItem {
    ChatSettingsItem {
        chat_id,
        router_mode: settings.mode.as_str(),
        router_min_confidence: settings.min_confidence,
    }
}

/// Lists effective router settings for every stored chat row.
pub(crate) async fn list_chats(State(state): State<WebState>) -> Response {
    match list(&state.settings.database).await {
        Ok(rows) => {
            let global = ChatRouterSettings::global();
            Json(ChatSettingsList {
                defaults: ChatDefaults {
                    router_mode: global.mode.as_str(),
                    router_min_confidence: global.min_confidence,
                },
                chats: rows
                    .into_iter()
                    .map(|row| chat_item(row.chat_id, row.effective))
                    .collect(),
            })
            .into_response()
        }
        Err(failure) => {
            tracing::warn!(stage = "web-chats-list", "chat settings read failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, failure.message())
        }
    }
}

#[derive(serde::Deserialize)]
/// Partial router settings update for one chat.
pub(crate) struct ChatEdit {
    /// New router mode name; absent leaves the value unchanged.
    #[serde(default)]
    pub router_mode: Option<String>,
    /// New minimum confidence; absent leaves the value unchanged.
    #[serde(default)]
    pub router_min_confidence: Option<f64>,
}

/// Validates a submitted chat update into the storage shape.
///
/// # Errors
///
/// Returns the rejection message when `router_mode` names no supported mode.
fn chat_update(edit: &ChatEdit) -> Result<RouterSettingsUpdate, String> {
    let mode = match edit.router_mode.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(name) => Some(RouterMode::from_name(name).ok_or_else(|| {
            format!(
                "router_mode должен быть одним из: {}",
                RouterMode::names().join(", ")
            )
        })?),
    };
    Ok(RouterSettingsUpdate {
        mode,
        min_confidence: edit.router_min_confidence,
    })
}

/// Applies a partial router settings update to one chat.
pub(crate) async fn update_chat(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
    Json(edit): Json<ChatEdit>,
) -> Response {
    let update = match chat_update(&edit) {
        Ok(update) => update,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    match set(&state.settings.database, ChatId(chat_id), update).await {
        Ok(settings) => Json(chat_item(chat_id, settings)).into_response(),
        Err(SettingsError::Refused(reason)) => error(StatusCode::BAD_REQUEST, reason),
        Err(failure) => error(StatusCode::INTERNAL_SERVER_ERROR, failure.message()),
    }
}

/// Resets one chat to the global router defaults.
pub(crate) async fn delete_chat(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
) -> Response {
    match reset(&state.settings.database, ChatId(chat_id)).await {
        Ok(deleted) => {
            Json(serde_json::json!({ "chat_id": chat_id, "deleted": deleted })).into_response()
        }
        Err(failure) => error(StatusCode::INTERNAL_SERVER_ERROR, failure.message()),
    }
}

/// Existing rows have at most `code.topic_max_chars` characters, so anything
/// longer cannot be a row and must not reach the database.
fn topic_key(raw: &str) -> Option<&str> {
    let topic = raw.trim();
    (!topic.is_empty() && topic.chars().count() <= config().code.topic_max_chars).then_some(topic)
}
