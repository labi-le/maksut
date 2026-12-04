//! JSON endpoints behind `Authorization: tma <initData>`.
//!
//! Authorization is the first statement in every handler; nothing in this
//! module writes SQL against `bot_self_memory` or the chat memory tables
//! directly, because the chat tools and the UI must share one write path
//! (safety filters, eviction, Qdrant write-through, soft-delete).

use crate::chat_admin::ChatMemoryView;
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
        .route("/config", get(get_config).put(put_config))
        .route("/chats", get(list_chats))
        .route("/chats/{chat_id}", put(update_chat).delete(delete_chat))
        .route(
            "/chats/{chat_id}/memory",
            get(get_chat_memory)
                .put(put_chat_memory)
                .delete(delete_chat_memory),
        )
        .route("/chats/{chat_id}/forget", post(forget_chat_message))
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
    let new_topic = edit.new_topic.as_deref().map_or(key, str::trim);
    if new_topic.is_empty() {
        return error(StatusCode::BAD_REQUEST, "пустой topic");
    }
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

/// Returns the whole config tree with current values and defaults.
pub(crate) async fn get_config() -> Response {
    let editor = web_config::ConfigEditor::resolve();
    let file = editor.current().await;
    match editor.describe(config(), &file) {
        Ok(sections) => Json(sections).into_response(),
        Err(failure) => {
            tracing::warn!(reason = failure.message(), "config describe failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, failure.message())
        }
    }
}

#[derive(serde::Deserialize)]
/// One config key update submitted by the Mini App.
pub(crate) struct ConfigEdit {
    /// Dotted key path.
    pub key: String,
    /// New value, validated against the key's kind; absent for a reset.
    #[serde(default)]
    pub value: Option<Value>,
    /// Remove the key from the file so the default applies.
    #[serde(default)]
    pub reset: bool,
}

/// Validates and writes one config key update.
pub(crate) async fn put_config(
    State(state): State<WebState>,
    Json(edit): Json<ConfigEdit>,
) -> Response {
    let _guard = state.config_lock.lock().await;
    let editor = web_config::ConfigEditor::resolve();
    match editor
        .write(&edit.key, edit.value.as_ref(), edit.reset)
        .await
    {
        Ok(value) => {
            tracing::info!(key = edit.key, "config.toml edited from mini app");
            Json(serde_json::json!({
                "key": edit.key,
                "value": value,
                "reset": edit.reset,
                "restart_required": true,
            }))
            .into_response()
        }
        Err(failure) => {
            if failure.is_internal() {
                tracing::error!(
                    key = edit.key,
                    reason = failure.message(),
                    "config.toml write failed"
                );
            }
            let status = if failure.is_internal() {
                StatusCode::INTERNAL_SERVER_ERROR
            } else if failure.is_conflict() {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            error(status, failure.message().to_owned())
        }
    }
}

#[derive(serde::Serialize)]
/// Effective router settings and memory counters of one chat.
struct ChatSettingsItem {
    /// Chat identifier.
    chat_id: i64,
    /// Last seen chat title.
    title: String,
    /// `private`, `group`, `supergroup`, or `channel`.
    kind: String,
    /// Effective group toggle; `None` for a private chat.
    enabled: Option<bool>,
    /// Effective router mode name.
    router_mode: &'static str,
    /// Effective minimum confidence.
    router_min_confidence: f64,
    /// Stored messages, compacted ones included.
    messages_total: i64,
    /// Messages still replayed into the prompt.
    messages_active: i64,
    /// When the chat summary was last written.
    summary_updated_at: Option<i64>,
    /// Characters in the stored summary.
    summary_chars: i64,
}

impl ChatSettingsItem {
    /// Projects a stored overview into the wire shape.
    fn from_overview(row: chat_admin::ChatOverview) -> Self {
        Self {
            chat_id: row.chat_id,
            title: row.title,
            kind: row.kind,
            enabled: row.enabled,
            router_mode: row.router.mode.as_str(),
            router_min_confidence: row.router.min_confidence,
            messages_total: row.messages_total,
            messages_active: row.messages_active,
            summary_updated_at: row.summary_updated_at,
            summary_chars: row.summary_chars,
        }
    }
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
    /// Every known chat.
    chats: Vec<ChatSettingsItem>,
}

/// Lists every known chat with its memory counters and effective settings.
pub(crate) async fn list_chats(State(state): State<WebState>) -> Response {
    match chat_admin::list_chat_overviews(&state.settings.database).await {
        Ok(rows) => {
            let global = ChatRouterSettings::global();
            Json(ChatSettingsList {
                defaults: ChatDefaults {
                    router_mode: global.mode.as_str(),
                    router_min_confidence: global.min_confidence,
                },
                chats: rows
                    .into_iter()
                    .map(ChatSettingsItem::from_overview)
                    .collect(),
            })
            .into_response()
        }
        Err(failure) => {
            tracing::warn!(%failure, "chat list read failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать чаты",
            )
        }
    }
}

#[derive(serde::Deserialize)]
/// Partial router settings and group toggle update for one chat.
pub(crate) struct ChatEdit {
    /// New router mode name; absent leaves the value unchanged.
    #[serde(default)]
    pub router_mode: Option<String>,
    /// New minimum confidence; absent leaves the value unchanged.
    #[serde(default)]
    pub router_min_confidence: Option<f64>,
    /// New group toggle; absent leaves the value unchanged.
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(serde::Serialize)]
/// Result of one chat settings update.
struct ChatUpdateReply {
    /// Chat identifier.
    chat_id: i64,
    /// Effective router mode name after the update.
    router_mode: &'static str,
    /// Effective minimum confidence after the update.
    router_min_confidence: f64,
    /// Group toggle carried by this request, if any.
    enabled: Option<bool>,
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
    let update = RouterSettingsUpdate {
        mode,
        min_confidence: edit.router_min_confidence,
    };
    // Validate before any write: a rejected router value must not leave the
    // group toggle changed by a request that answered 400.
    update.validate(jev_available())?;
    Ok(update)
}

/// Applies a partial router settings and group toggle update to one chat.
pub(crate) async fn update_chat(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
    Json(edit): Json<ChatEdit>,
) -> Response {
    let update = match chat_update(&edit) {
        Ok(update) => update,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    let chat = ChatId(chat_id);
    let settings = if update.is_empty() {
        router_settings(&state.settings.database, chat).await
    } else {
        match chat_settings::set(&state.settings.database, chat, update).await {
            Ok(settings) => settings,
            Err(SettingsError::Refused(reason)) => {
                return error(StatusCode::BAD_REQUEST, reason);
            }
            Err(failure) => {
                return error(StatusCode::INTERNAL_SERVER_ERROR, failure.message());
            }
        }
    };
    if let Some(enabled) = edit.enabled
        && let Err(failure) = set_group_enabled(&state.settings.database, chat, enabled).await
    {
        tracing::warn!(%failure, "group toggle write failed");
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось записать настройки чата",
        );
    }
    Json(ChatUpdateReply {
        chat_id,
        router_mode: settings.mode.as_str(),
        router_min_confidence: settings.min_confidence,
        enabled: edit.enabled,
    })
    .into_response()
}

/// Resets one chat to the global router defaults.
pub(crate) async fn delete_chat(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
) -> Response {
    match chat_settings::reset(&state.settings.database, ChatId(chat_id)).await {
        Ok(deleted) => {
            Json(serde_json::json!({ "chat_id": chat_id, "deleted": deleted })).into_response()
        }
        Err(failure) => error(StatusCode::INTERNAL_SERVER_ERROR, failure.message()),
    }
}

#[derive(serde::Serialize)]
/// One stored summary rendered for the Mini App.
struct SummaryWire {
    /// Plain text reconstructed from the archive or legacy text.
    text: String,
    /// Unix timestamp of the last write.
    updated_at: i64,
    /// Characters in the stored value.
    chars: i64,
}

#[derive(serde::Serialize)]
/// The summary and recent messages of one chat.
struct ChatMemoryWire {
    /// Chat identifier.
    chat_id: i64,
    /// Stored summary, when the chat has one.
    summary: Option<SummaryWire>,
    /// Newest messages, oldest first.
    messages: Vec<ChatMessageWire>,
}

#[derive(serde::Serialize)]
/// One stored message with its flags expanded for the UI.
struct ChatMessageWire {
    /// `chat_messages.id`, accepted by `forget`.
    id: i64,
    /// Telegram id of the author, `0` for assistant turns.
    author_id: i64,
    /// Display name of the author.
    author_name: String,
    /// `user` or `assistant`.
    role: String,
    /// Stored body.
    text: String,
    /// Raw `chat_messages.flags` bitmask; the UI expands the badges.
    flags: i64,
    /// The owner manually forgot this message.
    forgotten: bool,
    /// Compaction or a manual forget hides this row from replay.
    compacted: bool,
    /// Unix timestamp of the message.
    created_at: i64,
    /// Unix timestamp of compaction or a manual forget.
    compacted_at: Option<i64>,
}

impl ChatMessageWire {
    /// Expands one stored row and its flag bitmask.
    fn from_row(row: chat_admin::ChatMessageView) -> Self {
        Self {
            flags: row.flags,
            forgotten: row.flags & FLAG_FORGOTTEN != 0,
            compacted: row.compacted_at.is_some(),
            id: row.id,
            author_id: row.author_id,
            author_name: row.author_name,
            role: row.role,
            text: row.text,
            created_at: row.created_at,
            compacted_at: row.compacted_at,
        }
    }
}

impl ChatMemoryWire {
    /// Projects the stored view into the wire shape.
    fn from_view(chat_id: i64, view: ChatMemoryView) -> Self {
        Self {
            chat_id,
            summary: view.summary.map(|summary| SummaryWire {
                text: summary.text,
                updated_at: summary.updated_at,
                chars: summary.chars,
            }),
            messages: view
                .messages
                .into_iter()
                .map(ChatMessageWire::from_row)
                .collect(),
        }
    }
}

/// Returns the summary and newest messages of one chat.
pub(crate) async fn get_chat_memory(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
) -> Response {
    match chat_admin::chat_memory(&state.settings.database, chat_id).await {
        Ok(view) => Json(ChatMemoryWire::from_view(chat_id, view)).into_response(),
        Err(failure) => {
            tracing::warn!(%failure, "chat memory read failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать память чата",
            )
        }
    }
}

#[derive(serde::Deserialize)]
/// Replacement summary submitted for one chat.
pub(crate) struct SummaryEdit {
    /// New summary as plain text.
    pub summary: String,
}

/// Replaces the summary of one chat with validated plain text.
pub(crate) async fn put_chat_memory(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
    Json(edit): Json<SummaryEdit>,
) -> Response {
    match chat_admin::replace_chat_summary(&state.settings.database, chat_id, &edit.summary).await {
        Ok(text) => {
            Json(serde_json::json!({ "chat_id": chat_id, "summary": text })).into_response()
        }
        Err(failure) => {
            let status = if failure.is_internal() {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::BAD_REQUEST
            };
            error(status, failure.message().to_owned())
        }
    }
}

/// Deletes the stored summary of one chat.
pub(crate) async fn delete_chat_memory(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
) -> Response {
    match chat_admin::delete_chat_summary(&state.settings.database, chat_id).await {
        Ok(deleted) => {
            Json(serde_json::json!({ "chat_id": chat_id, "deleted": deleted })).into_response()
        }
        Err(failure) => {
            tracing::warn!(%failure, "chat summary delete failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось удалить сводку",
            )
        }
    }
}

#[derive(serde::Deserialize)]
/// One stored message the owner wants hidden from replay.
pub(crate) struct ForgetRequest {
    /// `chat_messages.id` of the row.
    pub id: i64,
}

/// Soft-deletes one message: sets `FLAG_FORGOTTEN` and marks it compacted.
pub(crate) async fn forget_chat_message(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
    Json(edit): Json<ForgetRequest>,
) -> Response {
    match chat_admin::forget_chat_message(&state.settings.database, chat_id, edit.id).await {
        Ok(chat_admin::ForgetOutcome::Forgotten | chat_admin::ForgetOutcome::AlreadyForgotten) => {
            Json(serde_json::json!({
                "chat_id": chat_id,
                "id": edit.id,
                "forgotten": true,
            }))
            .into_response()
        }
        Ok(chat_admin::ForgetOutcome::InSummary) => error(
            StatusCode::CONFLICT,
            "сообщение уже в сводке чата; правьте сводку, а не сообщение",
        ),
        Ok(chat_admin::ForgetOutcome::Missing) => {
            error(StatusCode::NOT_FOUND, "сообщение не найдено")
        }
        Err(failure) => {
            tracing::warn!(%failure, "chat message forget failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось забыть сообщение",
            )
        }
    }
}

/// Existing rows have at most `code.topic_max_chars` characters, so anything
/// longer cannot be a row and must not reach the database.
fn topic_key(raw: &str) -> Option<&str> {
    let topic = raw.trim();
    (!topic.is_empty() && topic.chars().count() <= config().code.topic_max_chars).then_some(topic)
}
