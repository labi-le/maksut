//! Embedded Mini App assets.
//!
//! The page is public because Telegram opens it before any JavaScript can read
//! `initData`; every `/api/*` path is gated in `src/web_api.rs`. The CSP allows
//! the Telegram SDK script from `telegram.org` and forbids inline script;
//! inline style is permitted only because the SDK injects its own stylesheet
//! when the app runs inside Telegram Web.

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};

/// Mini App page markup.
const INDEX: &str = include_str!("web_assets/index.html");
/// Mini App client bootstrap and tab wiring.
const APP_JS: &str = include_str!("web_assets/app.js");
/// Shared Mini App helpers: auth header, status line, DOM builders.
const COMMON_JS: &str = include_str!("web_assets/common.js");
/// Global memory CRUD and the chat-memory scope.
const MEMORY_JS: &str = include_str!("web_assets/memory.js");
/// Config tree editor.
const CONFIG_JS: &str = include_str!("web_assets/config.js");
/// Chat list, router and group controls.
const CHATS_JS: &str = include_str!("web_assets/chats.js");
/// Shared chat list cache and chat-memory renderer.
const CHAT_VIEW_JS: &str = include_str!("web_assets/chat-view.js");
/// Mini App stylesheet.
const STYLE: &str = include_str!("web_assets/style.css");

// `style-src` allows inline style because the Telegram Web SDK injects its
// iframe stylesheet on web.telegram.org; our own markup carries no inline style,
// and script stays limited to our file and the SDK.
/// Content security policy sent with every embedded asset.
const CSP: &str = "default-src 'none'; script-src 'self' https://telegram.org; \
style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; \
base-uri 'none'; form-action 'none'; frame-ancestors 'self' \
https://web.telegram.org https://*.telegram.org";

/// Serves the Mini App page.
pub(crate) async fn index() -> Response {
    asset(INDEX, "text/html; charset=utf-8")
}

/// Serves the Mini App client script.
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

/// Serves the shared chat-memory view module.
pub(crate) async fn chat_view_js() -> Response {
    asset(CHAT_VIEW_JS, "text/javascript; charset=utf-8")
}

/// Serves the Mini App stylesheet.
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
