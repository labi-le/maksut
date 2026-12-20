//! `/api/chats` endpoints: inventory, router/group settings, and per-chat memory.

use crate::chat_admin::ChatMemoryView;
use crate::web::WebState;
use crate::web_api::error;
use crate::*;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use std::sync::LazyLock;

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
    /// Stored scheduled tasks for this chat.
    scheduled_tasks: i64,
}

impl ChatSettingsItem {
    /// Projects a stored overview into the wire shape.
    fn from_overview(row: chat_admin::ChatOverview, scheduled_tasks: i64) -> Self {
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
            scheduled_tasks,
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
    let rows = match chat_admin::list_chat_overviews(&state.settings.database).await {
        Ok(rows) => rows,
        Err(failure) => {
            tracing::warn!(%failure, "chat list read failed");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать чаты",
            );
        }
    };
    let counts = match scheduled_tasks::counts_by_chat(&state.settings.database).await {
        Ok(counts) => counts,
        Err(failure) => {
            tracing::warn!(reason = %failure.message(), "chat task counts read failed");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать задачи чатов",
            );
        }
    };
    let global = ChatRouterSettings::global();
    Json(ChatSettingsList {
        defaults: ChatDefaults {
            router_mode: global.mode.as_str(),
            router_min_confidence: global.min_confidence,
        },
        chats: rows
            .into_iter()
            .map(|row| {
                let count = counts.get(&row.chat_id).copied().unwrap_or(0);
                ChatSettingsItem::from_overview(row, count)
            })
            .collect(),
    })
    .into_response()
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
/// The summary (on the first page) and one page of messages for one chat.
struct ChatMemoryWire {
    /// Chat identifier.
    chat_id: i64,
    /// Stored summary, when the chat has one.
    summary: Option<SummaryWire>,
    /// Newest messages first.
    messages: Vec<ChatMessageWire>,
    /// Whether older messages remain before the last returned message.
    has_more: bool,
}

#[derive(serde::Serialize)]
/// Media bound to one message, as the UI renders it.
struct MediaWire {
    /// `chat_media.kind`.
    kind: String,
    /// MIME type stored with the blob; empty when unknown.
    mime: String,
    /// Description stored with the blob.
    description: String,
    /// Blob size in bytes.
    bytes: i64,
    /// Whether the bytes can be served.
    available: bool,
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
    /// Media bound to this message, when it has any.
    media: Option<MediaWire>,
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
            media: row.media.map(|media| MediaWire {
                kind: media.kind,
                mime: media.mime,
                description: media.description,
                bytes: media.bytes,
                available: media.available,
            }),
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
            has_more: view.has_more,
        }
    }
}

#[derive(serde::Deserialize)]
/// Optional cursor and page size for `GET /api/chats/{chat_id}/memory`.
pub(crate) struct ChatMemoryQuery {
    /// Return only messages older than this `chat_messages.id`.
    #[serde(default)]
    before_id: Option<i64>,
    /// Positive page size; values above `MESSAGE_LIMIT` are clamped.
    #[serde(default)]
    limit: Option<i64>,
}

/// Returns the summary and one page of messages of one chat.
pub(crate) async fn get_chat_memory(
    State(state): State<WebState>,
    Path(chat_id): Path<i64>,
    raw_query: Result<Query<ChatMemoryQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = raw_query else {
        return error(StatusCode::BAD_REQUEST, "некорректные параметры запроса");
    };
    if let Some(before_id) = query.before_id
        && before_id <= 0
    {
        return error(
            StatusCode::BAD_REQUEST,
            "before_id должен быть положительным числом",
        );
    }
    if let Some(limit) = query.limit
        && limit <= 0
    {
        return error(
            StatusCode::BAD_REQUEST,
            "limit должен быть положительным числом",
        );
    }
    let limit = query.limit.unwrap_or(chat_admin::MESSAGE_LIMIT);
    match chat_admin::chat_memory_page(&state.settings.database, chat_id, query.before_id, limit)
        .await
    {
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

/// Shared Garage client for media responses, built once on first use.
static MEDIA_GARAGE: LazyLock<Option<garage::GarageClient>> =
    LazyLock::new(garage::GarageClient::from_config);

/// Streams the stored bytes of one message attachment.
pub(crate) async fn get_chat_media(
    State(state): State<WebState>,
    Path((chat_id, message_id)): Path<(i64, i64)>,
    request_headers: HeaderMap,
) -> Response {
    let binding = match media_binding(&state.settings.database, chat_id, message_id).await {
        Ok(binding) => binding,
        Err(failure) => {
            tracing::warn!(%failure, "chat media binding read failed");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать медиа",
            );
        }
    };
    let Some((storage_key, kind)) = binding else {
        return error(StatusCode::NOT_FOUND, "медиа не найдено");
    };
    let Some(garage) = MEDIA_GARAGE.as_ref() else {
        return error(StatusCode::NOT_FOUND, "медиа не найдено");
    };
    let bytes = match garage.get(&storage_key).await {
        Ok(bytes) => bytes,
        Err(failure) => {
            tracing::warn!(?failure, "chat media fetch failed");
            return error(StatusCode::NOT_FOUND, "медиа не найдено");
        }
    };
    // Attachments are untrusted same-origin content: only sniffed media keeps
    // its inline type, everything else downloads as opaque bytes.
    let inline_type = inline_content_type(&bytes);
    // `Bytes` slices the blob without copying, so a browser's range probes for
    // video seek and playback stay cheap.
    let total = bytes.len();
    let body = Bytes::from(bytes);
    let requested = request_headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let (status, payload, content_range) = match requested.map(|raw| parse_byte_range(raw, total)) {
        None => (StatusCode::OK, body, None),
        Some(Some((start, end))) => (
            StatusCode::PARTIAL_CONTENT,
            body.slice(start..=end),
            Some(format!("bytes {start}-{end}/{total}")),
        ),
        Some(None) => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            Bytes::new(),
            Some(format!("bytes */{total}")),
        ),
    };
    let length = payload.len().to_string();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    let content_type = inline_type.unwrap_or("application/octet-stream");
    let _previous_type: Option<HeaderValue> =
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    let _previous_sniff: Option<HeaderValue> = headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    let _previous_cache: Option<HeaderValue> = headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    let _previous_ranges: Option<HeaderValue> =
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(value) = content_range
        && let Ok(header_value) = HeaderValue::from_str(&value)
    {
        let _previous_range: Option<HeaderValue> =
            headers.insert(header::CONTENT_RANGE, header_value);
    }
    if inline_type.is_none()
        && let Ok(value) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            attachment_name(&kind, &storage_key, extension_for(inline_type))
        ))
    {
        let _previous_disposition: Option<HeaderValue> =
            headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = length.parse::<HeaderValue>() {
        let _previous_length: Option<HeaderValue> = headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

/// Parses one `bytes=` range; `None` means the range is unsatisfiable.
fn parse_byte_range(raw: &str, total: usize) -> Option<(usize, usize)> {
    let spec = raw.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_raw, end_raw) = spec.split_once('-')?;
    let last = total.checked_sub(1)?;
    let (start, end) = if start_raw.is_empty() {
        let suffix: usize = end_raw.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        (total.saturating_sub(suffix), last)
    } else {
        let start: usize = start_raw.parse().ok()?;
        let end = if end_raw.is_empty() {
            last
        } else {
            end_raw.parse::<usize>().ok()?.min(last)
        };
        (start, end)
    };
    (start <= end && start < total).then_some((start, end))
}

/// Names a non-inline attachment without trusting stored text.
fn attachment_name(kind: &str, storage_key: &str, extension: &str) -> String {
    let safe: String = kind
        .chars()
        .filter(|value| value.is_ascii_alphanumeric() || *value == '_')
        .take(16)
        .collect();
    let label = if safe.is_empty() {
        "media".to_owned()
    } else {
        safe
    };
    let prefix = storage_key.get(..12).unwrap_or("000000000000");
    format!("{label}-{prefix}{extension}")
}

/// Finds the stored object behind a Telegram message id or a `chat_messages.id`.
///
/// # Errors
///
/// Returns the SQLite error when either lookup fails.
async fn media_binding(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i64,
) -> Result<Option<(String, String)>, sqlx::Error> {
    let direct: Option<(String, String)> = sqlx::query_as(
        "SELECT c.storage_key, c.kind FROM chat_media c \
         WHERE c.chat_id = ? AND c.message_id = ? AND c.storage_key <> ''",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    if let Some(binding) = direct {
        return Ok(Some(binding));
    }
    let fallback: Option<(String, String)> = sqlx::query_as(
        "SELECT c.storage_key, c.kind FROM chat_messages m \
         JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         WHERE m.chat_id = ? AND m.id = ? AND c.storage_key <> ''",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(fallback)
}

/// Returns an inline type only for sniffed media; everything else stays opaque
/// so a stored SVG/HTML can never run on this origin.
fn inline_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        Some("image/png")
    } else if bytes.get(..4).is_some_and(|head| head == b"RIFF")
        && bytes.get(8..12).is_some_and(|head| head == b"WEBP")
    {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.get(4..8).is_some_and(|head| head == b"ftyp") {
        Some("video/mp4")
    } else if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("video/webm")
    } else if bytes.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if bytes.starts_with(b"ID3") || bytes.starts_with(&[0xFF, 0xFB]) {
        Some("audio/mpeg")
    } else {
        None
    }
}

/// Maps a sniffed type to the extension used for a download name.
fn extension_for(content_type: Option<&str>) -> &'static str {
    match content_type {
        Some("video/mp4") => ".mp4",
        Some("video/webm") => ".webm",
        Some("audio/ogg") => ".ogg",
        Some("audio/mpeg") => ".mp3",
        Some("image/jpeg") => ".jpg",
        Some("image/png") => ".png",
        Some("image/webp") => ".webp",
        Some("image/gif") => ".gif",
        _ => ".bin",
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
