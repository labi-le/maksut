//! JSON endpoints for the password-protected settings page.
//!
//! Every handler reaches memory only through `self_memory`, so the UI and the
//! chat tools share one write path (safety filters, eviction, Qdrant, soft
//! delete).

use crate::self_memory::SELF_MEMORY_DUMP_LIMIT;
use crate::web::WebState;
use crate::web_auth::PasswordError;
use crate::*;
use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post, put};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Name of the browser session cookie.
const SESSION_COOKIE: &str = "maksut_web";
/// Failed logins one address may produce inside [`LOGIN_WINDOW`].
const LOGIN_MAX_FAILURES: u32 = 5;
/// How long one failed-login record stays live.
const LOGIN_WINDOW: Duration = Duration::from_mins(10);
/// Bound on distinct addresses the login guard remembers.
const LOGIN_MAX_ENTRIES: usize = 1024;

/// Body ceiling for scheduled-task routes: a maximum-length prompt in its
/// worst-case JSON escaping, plus room for the surrounding payload.
fn task_body_limit() -> usize {
    let scheduled = &config().scheduled;
    let encoded = scheduled
        .max_prompt_chars
        .saturating_mul(6)
        .saturating_add(4096);
    encoded.max(config().web.max_body_bytes)
}

/// The `/api/*` surface: a public auth router plus everything behind a session.
///
/// The session layer runs before any body extractor, so an unauthenticated peer
/// is rejected from the headers alone instead of streaming up to the route's
/// body limit first.
pub(crate) fn router(state: WebState) -> Router<WebState> {
    let task_routes = Router::new()
        .route(
            "/scheduled-tasks",
            get(web_api_tasks::list_tasks).post(web_api_tasks::create_task),
        )
        .route(
            "/scheduled-tasks/{id}",
            put(web_api_tasks::update_task).delete(web_api_tasks::delete_task),
        )
        .route("/scheduled-tasks/{id}/run", post(web_api_tasks::run_task))
        .route("/scheduled-tasks/{id}/runs", get(web_api_tasks::list_runs))
        .route_layer(DefaultBodyLimit::max(task_body_limit()));
    let protected = Router::new()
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
        .route(
            "/chats/{chat_id}/media/{message_id}",
            get(web_api_chats::get_chat_media),
        )
        .merge(task_routes)
        .route("/auth/password", post(change_password))
        .route("/usage/summary", get(usage_summary))
        .route_layer(middleware::from_fn_with_state(state, require_session));
    Router::new()
        .route("/auth", get(auth_state))
        .route("/auth/setup", post(setup))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .merge(protected)
}

/// Rejects requests whose session cookie names no live session.
async fn require_session(State(state): State<WebState>, request: Request, next: Next) -> Response {
    let Some(token) = session_token(request.headers()).map(str::to_owned) else {
        return unauthorized();
    };
    match web_auth::session_valid(&state.settings.database, &token).await {
        Ok(true) => next.run(request).await,
        Ok(false) => unauthorized(),
        Err(failure) => {
            tracing::error!(%failure, "web session lookup failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось проверить сессию",
            )
        }
    }
}

/// The one rejection shape the frontend acts on.
fn unauthorized() -> Response {
    error(StatusCode::UNAUTHORIZED, "нужна авторизация")
}

#[derive(serde::Serialize)]
/// JSON body carrying one human-readable error message.
struct ErrorBody {
    /// Message shown to the browser.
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

/// The client address to charge login failures to.
///
/// nginx overwrites `X-Real-IP` with the peer address, but the header is
/// honoured only from a loopback or private proxy socket; a listener reached
/// directly from a public address never trusts it.
fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    let peer_ip = peer.ip();
    if !proxy_peer(peer_ip) {
        return peer_ip;
    }
    headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(peer_ip)
}

/// Whether `ip` can be the local reverse proxy rather than a remote client.
const fn proxy_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => address.is_loopback() || address.is_private(),
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        }
    }
}

/// Returns the `maksut_web` cookie value, if the headers carry one.
fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            let trimmed = value.trim();
            (name.trim() == SESSION_COOKIE && !trimmed.is_empty()).then_some(trimmed)
        })
}

/// Whether the public URL requires `Secure` cookies.
fn secure_cookies() -> bool {
    config()
        .web
        .public_url
        .as_deref()
        .is_some_and(|url| url.starts_with("https"))
}

/// Builds the `Set-Cookie` value that installs `token`.
fn session_cookie(token: &str) -> String {
    let max_age = config().web.auth_max_age_secs;
    let mut cookie =
        format!("{SESSION_COOKIE}={token}; HttpOnly; Path=/; SameSite=Strict; Max-Age={max_age}");
    if secure_cookies() {
        cookie.push_str("; Secure");
    }
    cookie
}

/// Builds the `Set-Cookie` value that removes the browser cookie.
fn cleared_cookie() -> String {
    let mut cookie = format!("{SESSION_COOKIE}=; HttpOnly; Path=/; SameSite=Strict; Max-Age=0");
    if secure_cookies() {
        cookie.push_str("; Secure");
    }
    cookie
}

/// Answers with a fresh cookie so the browser can authenticate the next call.
fn session_response(token: &str) -> Response {
    let Ok(value) = header::HeaderValue::from_str(&session_cookie(token)) else {
        tracing::error!("web session cookie is not a valid header value");
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось выдать сессию",
        );
    };
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    let _replaced: Option<header::HeaderValue> =
        response.headers_mut().insert(header::SET_COOKIE, value);
    response
}

/// Issues a session for a peer that just proved the password.
async fn issue_session(state: &WebState) -> Response {
    match web_auth::create_session(&state.settings.database, config().web.auth_max_age_secs).await {
        Ok(token) => session_response(&token),
        Err(failure) => {
            tracing::error!(%failure, "web session create failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось создать сессию",
            )
        }
    }
}

#[derive(serde::Serialize)]
/// Body of `GET /api/auth`.
struct AuthStateBody {
    /// `setup`, `login`, or `ok`.
    state: &'static str,
}

/// Reports whether a password exists and whether this browser is signed in.
async fn auth_state(State(state): State<WebState>, headers: HeaderMap) -> Response {
    match web_auth::configured(&state.settings.database).await {
        Ok(false) => Json(AuthStateBody { state: "setup" }).into_response(),
        Ok(true) => match signed_in(&state, &headers).await {
            Ok(true) => Json(AuthStateBody { state: "ok" }).into_response(),
            Ok(false) => Json(AuthStateBody { state: "login" }).into_response(),
            Err(failure) => {
                tracing::error!(%failure, "web session lookup failed");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "не удалось проверить сессию",
                )
            }
        },
        Err(failure) => {
            tracing::error!(%failure, "web password lookup failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось прочитать настройки",
            )
        }
    }
}

/// Reports whether the request carries a live session cookie.
///
/// # Errors
///
/// Returns the SQLite error when the session lookup fails.
async fn signed_in(state: &WebState, headers: &HeaderMap) -> Result<bool, sqlx::Error> {
    match session_token(headers) {
        Some(token) => web_auth::session_valid(&state.settings.database, token).await,
        None => Ok(false),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// Password submitted by the setup form.
struct SetupBody {
    /// First password.
    password: String,
}

/// Creates the first password and signs the browser in.
async fn setup(State(state): State<WebState>, Json(body): Json<SetupBody>) -> Response {
    match web_auth::set_initial(&state.settings.database, &body.password).await {
        Ok(()) => issue_session(&state).await,
        Err(PasswordError::AlreadyConfigured) => error(
            StatusCode::CONFLICT,
            PasswordError::AlreadyConfigured.message(),
        ),
        Err(failure @ (PasswordError::TooShort | PasswordError::TooLong)) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, failure.message())
        }
        Err(PasswordError::Storage | PasswordError::Wrong | PasswordError::NotConfigured) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            PasswordError::Storage.message(),
        ),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// Password submitted by the login form.
struct LoginBody {
    /// Candidate password.
    password: String,
}

/// Checks the password and, on success, issues a session.
async fn login(
    State(state): State<WebState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    let client = client_ip(&headers, peer);
    if login_limited(client) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "слишком много попыток входа; повторите позже",
        );
    }
    match web_auth::verify(&state.settings.database, &body.password).await {
        Ok(true) => {
            reset_failures(client);
            issue_session(&state).await
        }
        Ok(false) => {
            note_failure(client);
            error(StatusCode::UNAUTHORIZED, PasswordError::Wrong.message())
        }
        Err(failure) => {
            tracing::error!(%failure, "web password check failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                PasswordError::Storage.message(),
            )
        }
    }
}

/// Drops the server-side session and clears the browser cookie.
async fn logout(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Some(session) = session_token(&headers)
        && let Err(failure) = web_auth::delete_session(&state.settings.database, session).await
    {
        tracing::warn!(%failure, "web session delete failed");
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = header::HeaderValue::from_str(&cleared_cookie()) {
        let _replaced: Option<header::HeaderValue> =
            response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// Password change submitted by a signed-in browser.
struct PasswordBody {
    /// Existing password.
    current: String,
    /// Replacement password.
    new: String,
}

/// Replaces the password and keeps only the current session.
async fn change_password(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<PasswordBody>,
) -> Response {
    let Some(session) = session_token(&headers).map(str::to_owned) else {
        return unauthorized();
    };
    match web_auth::change(&state.settings.database, &body.current, &body.new).await {
        Ok(()) => match web_auth::delete_other_sessions(&state.settings.database, &session).await {
            Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
            Err(failure) => {
                tracing::error!(%failure, "web session cleanup failed");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "не удалось завершить другие сессии",
                )
            }
        },
        Err(failure @ PasswordError::Wrong) => error(StatusCode::UNAUTHORIZED, failure.message()),
        Err(failure @ (PasswordError::TooShort | PasswordError::TooLong)) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, failure.message())
        }
        Err(
            PasswordError::Storage
            | PasswordError::NotConfigured
            | PasswordError::AlreadyConfigured,
        ) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            PasswordError::Storage.message(),
        ),
    }
}

/// One address's recent password failures.
struct LoginEntry {
    /// Client address the failures came from.
    ip: IpAddr,
    /// Failures inside the current window.
    failures: u32,
    /// Instant of the most recent failure.
    last: Instant,
}

/// Failed logins, bounded by [`LOGIN_MAX_ENTRIES`].
static LOGIN_FAILURES: LazyLock<Mutex<Vec<LoginEntry>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Locks the failed-login table, recovering from a poisoned writer.
fn lock_failures() -> MutexGuard<'static, Vec<LoginEntry>> {
    LOGIN_FAILURES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Drops records that outlived [`LOGIN_WINDOW`].
fn prune_failures(entries: &mut Vec<LoginEntry>) {
    entries.retain(|entry| entry.last.elapsed() < LOGIN_WINDOW);
}

/// Reports whether `ip` must wait out the current window.
fn login_limited(ip: IpAddr) -> bool {
    let mut entries = lock_failures();
    prune_failures(&mut entries);
    entries
        .iter()
        .find(|entry| entry.ip == ip)
        .is_some_and(|entry| entry.failures >= LOGIN_MAX_FAILURES)
}

/// Removes the oldest record to keep room for a new address.
fn evict_oldest(entries: &mut Vec<LoginEntry>) {
    let Some(index) = entries
        .iter()
        .enumerate()
        .min_by_key(|(_, entry)| entry.last)
        .map(|(index, _)| index)
    else {
        return;
    };
    let _removed: LoginEntry = entries.swap_remove(index);
}

/// Counts one failed password for `ip`.
fn note_failure(ip: IpAddr) {
    let mut entries = lock_failures();
    prune_failures(&mut entries);
    if let Some(entry) = entries.iter_mut().find(|entry| entry.ip == ip) {
        entry.failures = entry.failures.saturating_add(1);
        entry.last = Instant::now();
        return;
    }
    if entries.len() >= LOGIN_MAX_ENTRIES {
        evict_oldest(&mut entries);
    }
    entries.push(LoginEntry {
        ip,
        failures: 1,
        last: Instant::now(),
    });
}

/// Forgets `ip` once it proves the password.
fn reset_failures(ip: IpAddr) {
    let mut entries = lock_failures();
    prune_failures(&mut entries);
    entries.retain(|entry| entry.ip != ip);
}

#[derive(serde::Serialize)]
/// One global memory row as rendered by the settings page.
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
    self_memory::list_self_facts(&state.settings.database, SELF_MEMORY_DUMP_LIMIT)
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
    let topic = self_memory::normalized_topic(key);
    match self_memory::create_self_fact(
        chat,
        &state.settings.database,
        &chat.code_dir,
        key,
        &edit.fact,
        &edit.source_url,
    )
    .await
    {
        Ok(()) => memory_item(&state.settings.database, &topic).await,
        Err(reason) => memory_write_failure(reason),
    }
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
        edit.source_url.as_deref(),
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
        Err(reason) => memory_write_failure(reason),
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

/// Reports USD spend across all chats for the current display day and 7-day window.
async fn usage_summary(State(state): State<WebState>) -> Response {
    match usage::spend_summary(&state.settings.database).await {
        Ok(summary) => Json(serde_json::json!({
            "day_usd": scheduled_budget::microdollars_to_usd(summary.day_microdollars),
            "day_microdollars": summary.day_microdollars,
            "day_requests": summary.day_requests,
            "week_usd": scheduled_budget::microdollars_to_usd(summary.week_microdollars),
            "week_microdollars": summary.week_microdollars,
            "week_requests": summary.week_requests,
        }))
        .into_response(),
        Err(failure) => {
            tracing::error!(%failure, "web usage summary failed");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "не удалось посчитать расходы",
            )
        }
    }
}

/// Maps a memory write failure to its HTTP status.
fn memory_write_failure(reason: self_memory::MemoryWriteError) -> Response {
    match reason {
        self_memory::MemoryWriteError::NotFound => {
            error(StatusCode::NOT_FOUND, "запись не найдена")
        }
        self_memory::MemoryWriteError::Conflict(message) => error(StatusCode::CONFLICT, message),
        self_memory::MemoryWriteError::Rejected(message) => error(StatusCode::BAD_REQUEST, message),
        self_memory::MemoryWriteError::Storage(message) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, message)
        }
    }
}

/// Existing rows have at most `code.topic_max_chars` characters, so anything
/// longer cannot be a row and must not reach the database.
fn topic_key(raw: &str) -> Option<&str> {
    let topic = raw.trim();
    (!topic.is_empty() && topic.chars().count() <= config().code.topic_max_chars).then_some(topic)
}
