//! Embedded web settings assets.
//!
//! The page is public so the login form can load; every `/api/*` path except
//! auth is gated in `src/web_api.rs`.

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};

/// Settings page markup.
const INDEX: &str = include_str!("web_assets/index.html");
/// Client bootstrap and tab wiring.
const APP_JS: &str = include_str!("web_assets/app.js");
/// Shared helpers: API calls, status line, DOM builders.
const COMMON_JS: &str = include_str!("web_assets/common.js");
/// Global memory CRUD and the chat-memory scope.
const MEMORY_JS: &str = include_str!("web_assets/memory.js");
/// Config tree editor.
const CONFIG_JS: &str = include_str!("web_assets/config.js");
/// Chat list, router and group controls.
const CHATS_JS: &str = include_str!("web_assets/chats.js");
/// Scheduled task list, editor, history and manual runs.
const TASKS_JS: &str = include_str!("web_assets/tasks.js");
/// Shared chat list cache and chat-memory renderer.
const CHAT_VIEW_JS: &str = include_str!("web_assets/chat-view.js");
/// Message list state, cursor pagination, and polling.
const CHAT_MESSAGES_JS: &str = include_str!("web_assets/chat-messages.js");
/// Message row and media attachment renderer.
const CHAT_MESSAGE_ROW_JS: &str = include_str!("web_assets/chat-message-row.js");
/// Inline code and link rendering for stored message text.
const MESSAGE_TEXT_JS: &str = include_str!("web_assets/message-text.js");
/// Full-screen media overlay.
const MEDIA_LIGHTBOX_JS: &str = include_str!("web_assets/media-lightbox.js");
/// Settings page stylesheet.
const STYLE: &str = include_str!("web_assets/style.css");

/// Content security policy sent with every embedded asset.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
connect-src 'self'; img-src 'self' data:; media-src 'self'; \
base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Serves the settings page.
pub(crate) async fn index() -> Response {
    asset(INDEX, "text/html; charset=utf-8")
}

/// Serves the client script.
pub(crate) async fn app_js() -> Response {
    asset(APP_JS, "text/javascript; charset=utf-8")
}

/// Serves the shared client helpers.
pub(crate) async fn common_js() -> Response {
    asset(COMMON_JS, "text/javascript; charset=utf-8")
}

/// Serves the memory editor module.
pub(crate) async fn memory_js() -> Response {
    asset(MEMORY_JS, "text/javascript; charset=utf-8")
}

/// Serves the config editor module.
pub(crate) async fn config_js() -> Response {
    asset(CONFIG_JS, "text/javascript; charset=utf-8")
}

/// Serves the chat list module.
pub(crate) async fn chats_js() -> Response {
    asset(CHATS_JS, "text/javascript; charset=utf-8")
}

/// Serves the scheduled task module.
pub(crate) async fn tasks_js() -> Response {
    asset(TASKS_JS, "text/javascript; charset=utf-8")
}

/// Serves the shared chat-memory view module.
pub(crate) async fn chat_view_js() -> Response {
    asset(CHAT_VIEW_JS, "text/javascript; charset=utf-8")
}

/// Serves the chat messages pagination module.
pub(crate) async fn chat_messages_js() -> Response {
    asset(CHAT_MESSAGES_JS, "text/javascript; charset=utf-8")
}

/// Serves the chat message row renderer module.
pub(crate) async fn chat_message_row_js() -> Response {
    asset(CHAT_MESSAGE_ROW_JS, "text/javascript; charset=utf-8")
}

/// Serves the message text renderer module.
pub(crate) async fn message_text_js() -> Response {
    asset(MESSAGE_TEXT_JS, "text/javascript; charset=utf-8")
}

/// Serves the media lightbox module.
pub(crate) async fn media_lightbox_js() -> Response {
    asset(MEDIA_LIGHTBOX_JS, "text/javascript; charset=utf-8")
}

/// Serves the settings page stylesheet.
pub(crate) async fn style_css() -> Response {
    asset(STYLE, "text/css; charset=utf-8")
}

/// Builds an immutable asset response with the shared security headers.
fn asset(body: &'static str, content_type: &'static str) -> Response {
    let mut response = (StatusCode::OK, Body::from(body)).into_response();
    let headers = response.headers_mut();
    drop(headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type)));
    drop(headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(CSP),
    ));
    drop(headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    ));
    drop(headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    ));
    drop(headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store")));
    response
}
