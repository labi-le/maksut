//! HTTP surface for the owner-only Telegram Mini App.
//!
//! Router, state, startup, and the `/settings` chat button live here; parsing
//! and signing live in `src/web_auth.rs`, the JSON endpoints in `src/web_api.rs`,
//! the config file in `src/web_config.rs`, and the page in `src/web_static.rs`.

use crate::*;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use teloxide::types::{
    InlineKeyboardButton, InlineKeyboardButtonKind, InlineKeyboardMarkup, WebAppInfo,
};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

/// Upper bound on one endpoint's work.
///
/// Every endpoint answers from SQLite, one small file, or a bounded memory
/// write, so ten seconds only bounds a wedged handler.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Shared state of the Mini App router.
#[derive(Clone)]
pub(crate) struct WebState {
    /// Runtime settings.
    pub settings: Arc<Settings>,
    /// Telegram bot token used to verify init data.
    pub bot_token: Arc<str>,
    /// Serializes `config.toml` rewrites so two tabs cannot interleave a
    /// backup and a rename.
    pub config_lock: Arc<Mutex<()>>,
}

/// Builds the Mini App router with its middleware layers.
pub(crate) fn router(state: WebState) -> Router {
    let limit = config().web.max_body_bytes;
    Router::new()
        .route("/", get(web_static::index))
        .route("/app.js", get(web_static::app_js))
        .route("/common.js", get(web_static::common_js))
        .route("/memory.js", get(web_static::memory_js))
        .route("/config.js", get(web_static::config_js))
        .route("/chats.js", get(web_static::chats_js))
        .route("/chat-view.js", get(web_static::chat_view_js))
        .route("/style.css", get(web_static::style_css))
        .route(
            "/favicon.ico",
            get(async || StatusCode::NO_CONTENT.into_response()),
        )
        .nest("/api", web_api::router(state.clone()))
        .layer(middleware::from_fn(request_timeout))
        .layer(DefaultBodyLimit::max(limit))
        .with_state(state)
}

/// Bounds every request with [`REQUEST_TIMEOUT`].
async fn request_timeout(request: Request, next: Next) -> Response {
    time::timeout(REQUEST_TIMEOUT, next.run(request))
        .await
        .unwrap_or_else(|_| {
            // Debug level keeps an unauthenticated stall out of the log ring.
            tracing::debug!(stage = "web-timeout", "mini app request timed out");
            (StatusCode::GATEWAY_TIMEOUT, "request timed out").into_response()
        })
}

/// Starts the listener when `web.enabled`; a failure leaves the bot running
/// without the Mini App instead of crashing the process.
pub(crate) fn start(settings: Arc<Settings>, bot_token: String) {
    if !config().web.enabled {
        return;
    }
    let Ok(address) = config().web.listen.parse::<SocketAddr>() else {
        tracing::error!(stage = "web-listen", "web.listen is not a socket address");
        return;
    };
    let state = WebState {
        settings,
        bot_token: Arc::from(bot_token),
        config_lock: Arc::new(Mutex::new(())),
    };
    let app = router(state);
    drop(tokio::spawn(async move {
        let Ok(listener) = TcpListener::bind(address).await else {
            tracing::error!(stage = "web-bind", address = %address, "unable to bind mini app listener");
            return;
        };
        tracing::info!(address = %address, "mini app listening");
        if axum::serve(listener, app).await.is_err() {
            tracing::error!(stage = "web-serve", "mini app server stopped");
        }
    }));
}

/// The `/settings` answer: a button or a configuration hint.
pub(crate) enum SettingsReply {
    /// Web App button to open the Mini App.
    Button(InlineKeyboardMarkup),
    /// Hint shown when the Mini App cannot be opened.
    Text(&'static str),
}

/// Builds the `/settings` answer from the web config.
pub(crate) fn settings_reply(web: &WebSettings) -> SettingsReply {
    if !web.enabled {
        return SettingsReply::Text(
            "Мини-апп выключен: включите секцию [web] (enabled = true) в config.toml и перезапустите бота.",
        );
    }
    let Some(raw) = web.public_url.as_deref() else {
        return SettingsReply::Text(
            "Задайте web.public_url (https-адрес мини-аппа) в config.toml и перезапустите бота.",
        );
    };
    let Ok(url) = Url::parse(raw) else {
        return SettingsReply::Text("web.public_url в config.toml некорректен.");
    };
    SettingsReply::Button(InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::new(
            "Открыть настройки",
            InlineKeyboardButtonKind::WebApp(WebAppInfo { url }),
        ),
    ]]))
}

/// Owner-only `/settings` in a private chat: reply with a `web_app` button.
/// Every other sender, chat kind, or command is left alone.
pub(crate) async fn handle_settings_command(bot: &Bot, message: &Message, cfg: &Settings) -> bool {
    let Some(text) = message.text() else {
        return false;
    };
    if !is_settings_command(text, &cfg.bot_username) {
        return false;
    }
    let owner = message
        .from
        .as_ref()
        .is_some_and(|user| user.id == cfg.owner_id);
    if !owner || !message.chat.is_private() {
        return true;
    }
    match settings_reply(&config().web) {
        SettingsReply::Button(keyboard) => {
            if bot
                .send_message(message.chat.id, "Настройки Максута:")
                .reply_markup(keyboard)
                .disable_notification(true)
                .await
                .is_err()
            {
                tracing::warn!(stage = "web-button", "unable to send web app button");
            }
        }
        SettingsReply::Text(notice) => send_text(bot, message, notice).await,
    }
    true
}

/// Sends the Mini App hint as a quiet reply.
async fn send_text(bot: &Bot, message: &Message, text: &str) {
    if !rich_message::send_quiet_message(bot, message.chat.id, text).await {
        tracing::warn!(stage = "web-button", "unable to send mini app notice");
    }
}

/// Whether the message text is the `/settings` command.
pub(crate) fn is_settings_command(text: &str, username: &str) -> bool {
    let Some(name) = text.split_whitespace().next() else {
        return false;
    };
    name == "/settings"
        || name
            .strip_prefix("/settings@")
            .is_some_and(|target| !target.is_empty() && target.eq_ignore_ascii_case(username))
}
