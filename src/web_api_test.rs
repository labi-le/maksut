#![cfg(unix)]
//! HTTP surface tests: the password session gate, the memory write path, the
//! config tree, the chat inventory and per-chat memory, and the router wiring
//! (static assets, CSP, body limit).

use crate::web::WebState;
use crate::*;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use core::fmt::{Result as FmtResult, Write as _};
use sqlx::sqlite::SqliteQueryResult;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tower::ServiceExt as _;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// # Panics
///
/// When the placeholder URLs cannot be parsed.
fn chat_config(base: &Path) -> ChatConfig {
    let mut chat = ChatConfig::new(
        Url::parse("http://127.0.0.1:9/v1").unwrap(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        Url::parse("http://127.0.0.1:9/search").unwrap(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.code_dir = base.to_path_buf();
    chat
}

/// # Panics
///
/// When the temporary directory or settings fixture cannot be created.
async fn fixture() -> (tempfile::TempDir, WebState) {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = test_support::fake_settings(dir.path(), "#!/bin/sh\n").await;
    settings.chat = Some(chat_config(dir.path()));
    let state = WebState {
        settings: Arc::new(settings),
        config_lock: Arc::new(Mutex::new(())),
    };
    (dir, state)
}

/// Creates a live session and returns the `Cookie` header value that carries it.
///
/// # Panics
///
/// When the session cannot be stored.
async fn auth_cookie(state: &WebState) -> String {
    let token = web_auth::create_session(&state.settings.database, config().web.auth_max_age_secs)
        .await
        .unwrap();
    format!("maksut_web={token}")
}

/// # Panics
///
/// When the builder rejects the method, URI, or body.
fn request_with_ip(
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<&str>,
    peer: SocketAddr,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(value) = cookie {
        builder = builder.header(header::COOKIE, value);
    }
    let mut request = match body {
        Some(text) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(text.to_owned()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let _replaced: Option<ConnectInfo<SocketAddr>> =
        request.extensions_mut().insert(ConnectInfo(peer));
    request
}

/// # Panics
///
/// When the builder rejects the method, URI, or body.
fn request(method: &str, uri: &str, cookie: Option<&str>, body: Option<&str>) -> Request<Body> {
    request_with_ip(
        method,
        uri,
        cookie,
        body,
        SocketAddr::from(([127, 0, 0, 1], 0)),
    )
}

/// Builds a login request from `peer` so tests do not share one limiter entry.
fn login_request(peer: [u8; 4], body: &str) -> Request<Body> {
    request_with_ip(
        "POST",
        "/api/auth/login",
        None,
        Some(body),
        SocketAddr::from((peer, 0)),
    )
}

/// Builds a login request as nginx would forward it: socket peer plus the real client address.
///
/// # Panics
///
/// When the address is not a valid header value.
fn login_request_via(peer: [u8; 4], real_ip: &str, body: &str) -> Request<Body> {
    let mut request = login_request(peer, body);
    let _replaced: Option<header::HeaderValue> = request
        .headers_mut()
        .insert("x-real-ip", header::HeaderValue::from_str(real_ip).unwrap());
    request
}

/// Returns the raw `Set-Cookie` header of a response.
///
/// # Panics
///
/// When the response carries no `Set-Cookie` header.
fn set_cookie(response: &Response) -> &str {
    response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
}

/// Every endpoint sits behind the router, where the session layer sees the
/// headers before any body extractor runs.
///
/// # Panics
///
/// When the router fails to produce a response.
async fn call(state: WebState, request: Request<Body>) -> Response {
    web::router(state).oneshot(request).await.unwrap()
}

/// `http::Uri` only accepts ASCII, and topics are usually Cyrillic.
fn topic_uri(topic: &str) -> String {
    let mut uri = String::from("/api/memory/");
    for byte in topic.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            uri.push(char::from(*byte));
        } else {
            let _written: FmtResult = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

/// # Panics
///
/// When the database rejects the row.
async fn insert_row(state: &WebState, topic: &str, fact: &str, source_url: &str) {
    let _inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?)",
    )
    .bind(topic)
    .bind(fact)
    .bind(source_url)
    .bind(now())
    .execute(&state.settings.database)
    .await
    .unwrap();
}

/// # Panics
///
/// When the body exceeds the limit or is not valid JSON.
async fn json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

const SOURCE: &str = "https://github.com/labi-le/maksut/blob/main/src/main.rs#L1";
/// A row written before the repository rename still carries this prefix.
const LEGACY_SOURCE: &str = "https://github.com/labi-le/maxwell/blob/main/src/main.rs#L1";

/// # Panics
///
/// When an unauthenticated request is not rejected.
#[tokio::test]
async fn rejects_requests_without_auth() {
    let (_dir, state) = fixture().await;
    let response = call(state, request("GET", "/api/memory", None, None)).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// # Panics
///
/// When the usage summary endpoint skips auth or miscounts day/week windows.
#[tokio::test]
async fn usage_summary_requires_auth_and_aggregates_day_and_week_across_chats() {
    let (_dir, state) = fixture().await;
    let unauth = call(
        state.clone(),
        request("GET", "/api/usage/summary", None, None),
    )
    .await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let (day_start, _) = scheduled_budget::today_bounds(now());
    let today = day_start + 60;
    let three_days_ago = day_start - 3 * 86_400 + 60;
    let ten_days_ago = day_start - 10 * 86_400 + 60;

    for (chat_id, cost, ts) in [
        (-100_i64, 250_000_i64, today),
        (-200_i64, 150_000_i64, today),
        (-100_i64, 500_000_i64, three_days_ago),
        (-100_i64, 9_000_000_i64, ten_days_ago),
    ] {
        let _inserted: SqliteQueryResult = sqlx::query(
            "INSERT INTO llm_usage (chat_id, user_id, author_name, model, kind, input_tokens, output_tokens, cost_microdollars, created_at) \
             VALUES (?, 1, 'u', 'm', 'chat', 10, 5, ?, ?)",
        )
        .bind(chat_id)
        .bind(cost)
        .bind(ts)
        .execute(&state.settings.database)
        .await
        .unwrap();
    }

    let cookie = auth_cookie(&state).await;
    let response = call(
        state,
        request("GET", "/api/usage/summary", Some(&cookie), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = json(response).await;
    assert_eq!(body["day_microdollars"], 400_000_i64);
    assert_eq!(body["day_requests"], 2_i64);
    assert_eq!(body["week_microdollars"], 900_000_i64);
    assert_eq!(body["week_requests"], 3_i64);
    assert!((body["day_usd"].as_f64().unwrap() - 0.4_f64).abs() < 1e-9_f64);
    assert!((body["week_usd"].as_f64().unwrap() - 0.9_f64).abs() < 1e-9_f64);
}

/// # Panics
///
/// When the body is read before the session check.
#[tokio::test]
async fn rejects_an_unauthenticated_body_before_reading_it() {
    let (_dir, state) = fixture().await;
    // Over `web.max_body_bytes` and not JSON: a gate that read the body first
    // would answer 413 or 400, the session layer answers from headers.
    let payload = "x".repeat(20_000);
    let response = call(
        state,
        request("PUT", "/api/memory/topic", None, Some(&payload)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// # Panics
///
/// When the reported state does not follow the stored password and session.
#[tokio::test]
async fn auth_state_reports_setup_login_and_ok() {
    let (_dir, state) = fixture().await;
    let setup = call(state.clone(), request("GET", "/api/auth", None, None)).await;
    assert_eq!(json(setup).await["state"], "setup");

    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    let login = call(state.clone(), request("GET", "/api/auth", None, None)).await;
    assert_eq!(json(login).await["state"], "login");

    let cookie = auth_cookie(&state).await;
    let signed_in = call(state, request("GET", "/api/auth", Some(&cookie), None)).await;
    assert_eq!(json(signed_in).await["state"], "ok");
}

/// # Panics
///
/// When the first setup does not sign the browser in or a repeat succeeds.
#[tokio::test]
async fn setup_sets_the_password_and_refuses_a_second_time() {
    let (_dir, state) = fixture().await;
    let body = r#"{"password":"correct horse battery"}"#;
    let first = call(
        state.clone(),
        request("POST", "/api/auth/setup", None, Some(body)),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let cookie = set_cookie(&first).to_owned();
    assert!(cookie.starts_with("maksut_web="), "{cookie}");
    assert!(cookie.contains("HttpOnly"), "{cookie}");

    let second = call(state, request("POST", "/api/auth/setup", None, Some(body))).await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
}

/// # Panics
///
/// When a wrong password is accepted.
#[tokio::test]
async fn login_rejects_a_wrong_password() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    let response = call(
        state,
        login_request([127, 0, 0, 2], r#"{"password":"wrong password"}"#),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// # Panics
///
/// When a correct password does not yield a working session cookie.
#[tokio::test]
async fn login_sets_the_session_cookie() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    let response = call(
        state.clone(),
        login_request([127, 0, 0, 3], r#"{"password":"correct horse battery"}"#),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = set_cookie(&response).to_owned();
    let token = cookie.split(';').next().unwrap().to_owned();
    let memory = call(state, request("GET", "/api/memory", Some(&token), None)).await;
    assert_eq!(memory.status(), StatusCode::OK);
}

/// # Panics
///
/// When failures do not eventually block the address.
#[tokio::test]
async fn login_is_rate_limited_after_five_failures() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    for _ in 0_usize..5 {
        let response = call(
            state.clone(),
            login_request([127, 0, 0, 4], r#"{"password":"wrong password"}"#),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = call(
        state,
        login_request([127, 0, 0, 4], r#"{"password":"correct horse battery"}"#),
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// # Panics
///
/// When the limiter buckets two clients behind the same proxy socket.
#[tokio::test]
async fn login_limiter_separates_forwarded_clients() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    for _ in 0_usize..5 {
        let response = call(
            state.clone(),
            login_request_via(
                [127, 0, 0, 5],
                "203.0.113.7",
                r#"{"password":"wrong password"}"#,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = call(
        state.clone(),
        login_request_via(
            [127, 0, 0, 5],
            "203.0.113.7",
            r#"{"password":"correct horse battery"}"#,
        ),
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let other = call(
        state,
        login_request_via(
            [127, 0, 0, 5],
            "203.0.113.8",
            r#"{"password":"correct horse battery"}"#,
        ),
    )
    .await;
    assert_eq!(other.status(), StatusCode::OK);
}

/// # Panics
///
/// When a public peer can pick its limiter bucket with a header.
#[tokio::test]
async fn login_limiter_ignores_forwarded_ip_from_a_public_peer() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    for _ in 0_usize..5 {
        let response = call(
            state.clone(),
            login_request_via(
                [198, 51, 100, 9],
                "203.0.113.99",
                r#"{"password":"wrong password"}"#,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = call(
        state,
        login_request_via(
            [198, 51, 100, 9],
            "203.0.113.100",
            r#"{"password":"correct horse battery"}"#,
        ),
    )
    .await;
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// # Panics
///
/// When a wrong current password is accepted or changing drops this session.
#[tokio::test]
async fn password_change_rejects_a_wrong_current_password() {
    let (_dir, state) = fixture().await;
    web_auth::set_initial(&state.settings.database, "correct horse battery")
        .await
        .unwrap();
    let cookie = auth_cookie(&state).await;

    let wrong = call(
        state.clone(),
        request(
            "POST",
            "/api/auth/password",
            Some(&cookie),
            Some(r#"{"current":"nope nope nope","new":"another strong password"}"#),
        ),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let changed = call(
        state.clone(),
        request(
            "POST",
            "/api/auth/password",
            Some(&cookie),
            Some(r#"{"current":"correct horse battery","new":"another strong password"}"#),
        ),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);

    let still = call(state, request("GET", "/api/memory", Some(&cookie), None)).await;
    assert_eq!(
        still.status(),
        StatusCode::OK,
        "the current session must survive the change"
    );
}

/// # Panics
///
/// When logout leaves the session usable or keeps the cookie.
#[tokio::test]
async fn logout_drops_the_session() {
    let (_dir, state) = fixture().await;
    let cookie = auth_cookie(&state).await;
    let logged_out = call(
        state.clone(),
        request("POST", "/api/auth/logout", Some(&cookie), None),
    )
    .await;
    assert_eq!(logged_out.status(), StatusCode::NO_CONTENT);
    let cleared = set_cookie(&logged_out).to_owned();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");

    let after = call(state, request("GET", "/api/memory", Some(&cookie), None)).await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
}

/// # Panics
///
/// When the owner does not receive the stored rows.
#[tokio::test]
async fn lists_memory_for_the_owner() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    insert_row(&state, "src/main.rs", "факт один", SOURCE).await;
    insert_row(&state, "директива", "директива владельца", "").await;
    let response = call(state, request("GET", "/api/memory", Some(&auth), None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let items = json(response).await;
    let rows = items.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|item| item.get("fact_max_chars").is_some()));
    assert!(rows.iter().all(|item| item.get("editable").is_none()));
}

/// The listing is bounded by its own limit, not by the eviction limit.
///
/// # Panics
///
/// When the listing drops rows that are still stored.
#[tokio::test]
async fn lists_more_rows_than_the_eviction_limit() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let limit = config().code.memory_max_rows.max(1);
    for index in 0..=limit {
        let topic = format!("тема {index}");
        insert_row(&state, &topic, "факт", SOURCE).await;
    }
    let response = call(
        state.clone(),
        request("GET", "/api/memory", Some(&auth), None),
    )
    .await;
    let rows = json(response).await;
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(
        i64::try_from(rows.as_array().unwrap().len()).unwrap(),
        stored,
        "GET /api/memory must not be capped by code.memory_max_rows"
    );
}

/// # Panics
///
/// When the edit does not reach the shared write path.
#[tokio::test]
async fn edits_a_code_fact_through_the_shared_write_path() {
    let (dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "старый факт", SOURCE).await;

    let response = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth),
            Some(r#"{"fact":"новый факт"}"#),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let item = json(response).await;
    assert_eq!(item["fact"], "новый факт");
    assert_eq!(item["source_url"], SOURCE);

    let stored: String = sqlx::query_scalar("SELECT fact FROM bot_self_memory WHERE topic = ?")
        .bind("main fn")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(stored, "новый факт");
}

/// # Panics
///
/// When an overlong `new_topic` is silently truncated instead of refused.
#[tokio::test]
async fn rejects_an_overlong_new_topic() {
    let (dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "старый", "факт", SOURCE).await;
    let long = "т".repeat(config().code.topic_max_chars + 1);
    let body = serde_json::json!({ "fact": "факт", "new_topic": long }).to_string();
    let response = call(
        state.clone(),
        request("PUT", &topic_uri("старый"), Some(&auth), Some(&body)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let row: Option<(String,)> =
        sqlx::query_as("SELECT topic FROM bot_self_memory WHERE topic = 'старый'")
            .fetch_optional(&state.settings.database)
            .await
            .unwrap();
    assert_eq!(row, Some(("старый".to_owned(),)));
}

/// # Panics
///
/// When a pre-rename row is not normalized.
#[tokio::test]
async fn normalizes_a_row_that_predates_the_repository_rename() {
    let (dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "старый факт", LEGACY_SOURCE).await;

    let response = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth),
            Some(r#"{"fact":"новый факт"}"#),
        ),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a legacy maxwell source_url must not fail validation"
    );
    let stored: String =
        sqlx::query_scalar("SELECT source_url FROM bot_self_memory WHERE topic = ?")
            .bind("main fn")
            .fetch_one(&state.settings.database)
            .await
            .unwrap();
    assert_eq!(stored, SOURCE);
}

/// # Panics
///
/// When an owner directive cannot be edited or deleted, or a missing row is
/// treated as a success.
#[tokio::test]
async fn edits_and_deletes_an_owner_directive() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    insert_row(&state, "директива", "не трогать", "").await;

    let edit = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("директива"),
            Some(&auth),
            Some(r#"{"fact":"новое правило"}"#),
        ),
    )
    .await;
    assert_eq!(edit.status(), StatusCode::OK);
    let item = json(edit).await;
    assert_eq!(item["fact"], "новое правило");
    assert_eq!(item["source_url"], "");

    let delete = call(
        state.clone(),
        request("DELETE", &topic_uri("директива"), Some(&auth), None),
    )
    .await;
    assert_eq!(delete.status(), StatusCode::OK);
    assert_eq!(json(delete).await["deleted"], true);

    let missing = call(
        state,
        request("DELETE", &topic_uri("нет такой"), Some(&auth), None),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// An owner directive cannot grow a source URL and a code fact cannot lose one.
///
/// # Panics
///
/// When a conversion is accepted.
#[tokio::test]
async fn refuses_source_url_conversions() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    insert_row(&state, "директива", "правило", "").await;
    insert_row(&state, "код", "факт", SOURCE).await;

    let owner = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("директива"),
            Some(&auth),
            Some(&format!(r#"{{"fact":"правило","source_url":"{SOURCE}"}}"#)),
        ),
    )
    .await;
    assert_eq!(owner.status(), StatusCode::BAD_REQUEST);

    let code = call(
        state,
        request(
            "PUT",
            &topic_uri("код"),
            Some(&auth),
            Some(r#"{"fact":"факт","source_url":""}"#),
        ),
    )
    .await;
    assert_eq!(code.status(), StatusCode::BAD_REQUEST);
}

/// # Panics
///
/// When a created row is missing, or a rejected value is stored.
#[tokio::test]
async fn creates_a_memory_row_and_rejects_unsafe_text() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let created = call(
        state.clone(),
        request(
            "POST",
            "/api/memory",
            Some(&auth),
            Some(r#"{"topic":"новая тема","fact":"обычный факт"}"#),
        ),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let item = json(created).await;
    assert_eq!(item["topic"], "новая тема");
    assert_eq!(item["source_url"], "");

    let duplicate = call(
        state.clone(),
        request(
            "POST",
            "/api/memory",
            Some(&auth),
            Some(r#"{"topic":"новая тема","fact":"другой факт"}"#),
        ),
    )
    .await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    let unsafe_fact = call(
        state.clone(),
        request(
            "POST",
            "/api/memory",
            Some(&auth),
            Some(r#"{"topic":"ссылка","fact":"см. https://example.org"}"#),
        ),
    )
    .await;
    assert_eq!(unsafe_fact.status(), StatusCode::BAD_REQUEST);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

/// Two concurrent creates for one topic: exactly one wins, the loser gets a
/// conflict, and the stored fact is the winner's, never an overwrite.
///
/// # Panics
///
/// When the race overwrites the row or both creates get the same outcome.
#[tokio::test]
async fn concurrent_creates_cannot_overwrite_the_stored_fact() {
    let (_dir, state) = fixture().await;
    let chat = state.settings.chat.as_ref().unwrap();
    let pool = &state.settings.database;
    let (first, second) = tokio::join!(
        self_memory::create_self_fact(chat, pool, &chat.code_dir, "тема", "первый факт", ""),
        self_memory::create_self_fact(chat, pool, &chat.code_dir, "тема", "второй факт", ""),
    );
    let winner = match (&first, &second) {
        (Ok(()), Err(self_memory::MemoryWriteError::Conflict(_))) => "первый факт",
        (Err(self_memory::MemoryWriteError::Conflict(_)), Ok(())) => "второй факт",
        other => panic!("expected one create to win and one to conflict: {other:?}"),
    };
    let stored = self_memory::get_self_fact(pool, "тема")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.fact, winner);
}

/// # Panics
///
/// When a rename loses the row, keeps the old key, or overwrites a taken key.
#[tokio::test]
async fn renames_a_memory_topic_and_refuses_a_conflict() {
    let (dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "старый", "факт", SOURCE).await;
    insert_row(&state, "занятый", "другой", SOURCE).await;

    let renamed = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("старый"),
            Some(&auth),
            Some(r#"{"fact":"факт","new_topic":"новый"}"#),
        ),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    assert_eq!(json(renamed).await["topic"], "новый");
    let old: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory WHERE topic = 'старый'")
            .fetch_one(&state.settings.database)
            .await
            .unwrap();
    assert_eq!(old, 0);

    let conflict = call(
        state,
        request(
            "PUT",
            &topic_uri("новый"),
            Some(&auth),
            Some(r#"{"fact":"факт","new_topic":"занятый"}"#),
        ),
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

/// # Panics
///
/// When the row is not deleted.
#[tokio::test]
async fn deletes_a_code_fact() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    insert_row(&state, "src/main.rs", "факт", SOURCE).await;
    let response = call(
        state.clone(),
        request("DELETE", &topic_uri("src/main.rs"), Some(&auth), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await["deleted"], true);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

/// # Panics
///
/// When an empty fact edit is accepted.
#[tokio::test]
async fn rejects_an_empty_fact_edit() {
    let (dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "факт", SOURCE).await;
    let response = call(
        state,
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth),
            Some(r#"{"fact":" "}"#),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// # Panics
///
/// When the config tree misses a leaf or reports the wrong kind.
#[tokio::test]
async fn exposes_every_config_leaf_with_types() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let response = call(state, request("GET", "/api/config", Some(&auth), None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let tree = json(response).await;
    let sections = tree.as_array().unwrap();
    assert_eq!(sections.len(), 27);
    let keys: Vec<&Value> = sections
        .iter()
        .flat_map(|section| section["keys"].as_array().unwrap())
        .collect();
    assert!(keys.len() > 200, "{} keys", keys.len());

    let lookup = |key: &str| -> &Value {
        keys.iter()
            .find(|view| view["key"] == key)
            .unwrap_or_else(|| panic!("{key} missing"))
    };
    assert_eq!(lookup("chat.tool_rounds")["kind"], "int");
    assert_eq!(lookup("voice.enabled")["kind"], "bool");
    assert_eq!(lookup("llm.reasoning.min_confidence")["kind"], "float");
    assert_eq!(lookup("retry.llm.retry_statuses")["kind"], "int_list");
    assert_eq!(lookup("llm.reasoning_effort")["kind"], "optional_string");
    assert_eq!(lookup("paths.cookies_file")["kind"], "optional_string");
    assert_eq!(
        lookup("retry.llm.attempt_window_ms")["kind"],
        "optional_int"
    );
    assert_eq!(lookup("retry.download.retry_statuses")["kind"], "int_list");
    assert_eq!(lookup("media.max_bytes")["env"], "MAX_MEDIA_BYTES");
    assert_eq!(lookup("router.mode")["default"], "off");
    assert_eq!(lookup("chat.tool_rounds")["restart_required"], true);
}

/// # Panics
///
/// When an asset is served without the strict CSP.
#[tokio::test]
async fn serves_public_static_assets_with_a_strict_csp() {
    let (_dir, state) = fixture().await;
    let app = web::router(state);
    let response = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let csp = response
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        csp,
        "default-src 'none'; script-src 'self'; style-src 'self'; \
connect-src 'self'; img-src 'self' data:; media-src 'self'; \
base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
    );
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(html.contains("panel-memory"));
    assert!(html.contains("panel-tasks"));
    assert!(html.contains("/app.js"));

    for path in [
        "/app.js",
        "/common.js",
        "/memory.js",
        "/config.js",
        "/chats.js",
        "/tasks.js",
        "/chat-view.js",
        "/chat-messages.js",
        "/chat-message-row.js",
        "/message-text.js",
        "/media-lightbox.js",
    ] {
        let script = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(script.status(), StatusCode::OK, "{path}");
    }
}

/// # Panics
///
/// When the served socket answers anything but the page, or the session
/// cookie it issues over the wire does not open the API.
#[tokio::test]
async fn the_panel_answers_over_a_real_socket() {
    let (_dir, state) = fixture().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            web::router(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{address}");
    let client = reqwest::Client::new();

    let page = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(csp.contains("media-src 'self'"), "{csp}");

    let sheet = client
        .get(format!("{base}/style.css"))
        .send()
        .await
        .unwrap();
    assert_eq!(sheet.status(), StatusCode::OK);
    assert!(
        sheet
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/css")
    );

    let setup = client
        .post(format!("{base}/api/auth/setup"))
        .header(header::CONTENT_TYPE.as_str(), "application/json")
        .body(r#"{"password":"correct horse battery"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status(), StatusCode::OK);
    let cookie = setup
        .headers()
        .get(header::SET_COOKIE.as_str())
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(cookie.starts_with("maksut_web="), "{cookie}");

    let auth = client
        .get(format!("{base}/api/auth"))
        .header(header::COOKIE.as_str(), cookie.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(auth.status(), StatusCode::OK);
    let body = auth.text().await.unwrap();
    let signed_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(signed_in["state"], "ok");

    let memory = client
        .get(format!("{base}/api/memory"))
        .header(header::COOKIE.as_str(), cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(memory.status(), StatusCode::OK);
    server.abort();
}

/// # Panics
///
/// When a body over the configured limit is accepted.
#[tokio::test]
async fn rejects_a_body_over_the_configured_limit() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let app = web::router(state);
    let payload = "x".repeat(20_000);
    let request = Request::builder()
        .method("PUT")
        .uri("/api/memory/topic")
        .header(header::COOKIE, auth)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, payload.len())
        .body(Body::from(payload))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// # Panics
///
/// When the URL button appears without a configured base URL.
#[test]
fn settings_reply_builds_a_url_button_only_when_configured() {
    use crate::web::{SettingsReply, settings_reply};
    let mut web = Config::default().web;
    assert!(matches!(settings_reply(&web), SettingsReply::Text(_)));
    web.enabled = true;
    assert!(matches!(settings_reply(&web), SettingsReply::Text(_)));
    web.public_url = Some("https://example.org/".into());
    let SettingsReply::Button(keyboard) = settings_reply(&web) else {
        panic!("configured app must produce a button");
    };
    let value = serde_json::to_value(keyboard).unwrap();
    assert_eq!(
        value["inline_keyboard"][0][0]["url"],
        "https://example.org/"
    );
    web.public_url = Some("not a url".into());
    assert!(matches!(settings_reply(&web), SettingsReply::Text(_)));
}

/// # Panics
///
/// When another command form matches.
#[test]
fn settings_command_matches_only_its_forms() {
    use crate::web::is_settings_command;
    assert!(is_settings_command("/settings", "MyBot"));
    assert!(is_settings_command("/settings@MyBot extra", "mybot"));
    assert!(!is_settings_command("/settings@Other", "MyBot"));
    assert!(!is_settings_command("/start", "MyBot"));
    assert!(!is_settings_command("settings", "MyBot"));
}

/// # Panics
///
/// When the HTTP round trip fails or returns the wrong status.
#[tokio::test]
async fn serves_the_api_over_real_http() {
    let (_dir, state) = fixture().await;
    let cookie = auth_cookie(&state).await;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = web::router(state);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    let base = format!("http://{address}");
    let client = reqwest::Client::new();

    let index = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(index.status(), 200);
    assert!(index.headers().contains_key("content-security-policy"));

    let anonymous = client
        .get(format!("{base}/api/memory"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    let owned = client
        .get(format!("{base}/api/memory"))
        .header("Cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(owned.status(), 200);
    let rows: Value = owned.json().await.unwrap();
    assert!(rows.as_array().is_some());

    server.abort();
}

/// # Panics
///
/// When the message cannot be built.
fn settings_message(chat_id: i64, from_id: u64, text: &str) -> Message {
    serde_json::from_value(serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {
            "id": chat_id,
            "type": if chat_id < 0 { "supergroup" } else { "private" }
        },
        "from": { "id": from_id, "is_bot": false, "first_name": "Owner" },
        "text": text,
    }))
    .unwrap()
}

/// # Panics
///
/// When someone other than the owner receives a settings answer.
#[tokio::test]
async fn settings_command_answers_the_owner_and_ignores_everyone_else() {
    let fixture = feature_support::FeatureFixture::new(&[], "").await;
    let bot = fixture.api.bot.clone();

    let owner = settings_message(1, 1, "/settings");
    assert!(web::handle_settings_command(&bot, &owner, &fixture.cfg).await);
    let requests = fixture.api.snapshot().await;
    assert_eq!(requests.len(), 1);
    // The default config keeps the app disabled, so the answer names the key
    // instead of carrying a button.
    assert!(requests[0].reply_text().contains("[web]"));
    assert!(requests[0].fields["reply_markup"].is_null());

    fixture.api.clear().await;
    let stranger = settings_message(1, 2, "/settings");
    assert!(web::handle_settings_command(&bot, &stranger, &fixture.cfg).await);
    let group = settings_message(-100, 1, "/settings");
    assert!(web::handle_settings_command(&bot, &group, &fixture.cfg).await);
    let unrelated = settings_message(1, 1, "/start");
    assert!(!web::handle_settings_command(&bot, &unrelated, &fixture.cfg).await);
    assert!(fixture.api.snapshot().await.is_empty());
}

/// # Panics
///
/// When a chats CRUD step returns an unexpected response.
#[tokio::test]
async fn chats_crud_roundtrip_and_reset() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let chat_id = -910_007_i32;

    let empty = call(
        state.clone(),
        request("GET", "/api/chats", Some(&auth), None),
    )
    .await;
    assert_eq!(empty.status(), StatusCode::OK);
    let body = json(empty).await;
    assert_eq!(body["chats"], serde_json::json!([]));
    assert_eq!(body["defaults"]["router_mode"], "off");

    let put = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/chats/{chat_id}"),
            Some(&auth),
            Some(r#"{"router_mode":"off","router_min_confidence":0.35,"enabled":true}"#),
        ),
    )
    .await;
    assert_eq!(put.status(), StatusCode::OK);
    let item = json(put).await;
    assert_eq!(item["chat_id"], serde_json::json!(chat_id));
    assert_eq!(item["router_mode"], "off");
    assert_eq!(item["router_min_confidence"], serde_json::json!(0.35_f64));
    assert_eq!(item["enabled"], true);

    let list = call(
        state.clone(),
        request("GET", "/api/chats", Some(&auth), None),
    )
    .await;
    let listed = json(list).await;
    let row = &listed["chats"][0];
    assert_eq!(row["chat_id"], serde_json::json!(chat_id));
    assert_eq!(row["router_mode"], "off");
    assert_eq!(row["router_min_confidence"], serde_json::json!(0.35_f64));
    assert_eq!(row["enabled"], true);
    assert_eq!(row["messages_total"], serde_json::json!(0_i64));
    assert_eq!(row["summary_chars"], serde_json::json!(0_i64));

    let bad = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/chats/{chat_id}"),
            Some(&auth),
            Some(r#"{"router_mode":"wat"}"#),
        ),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let unauthorized = call(state.clone(), request("GET", "/api/chats", None, None)).await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    let _stub = sqlx::query("INSERT INTO chat_prefs (chat_id, thinking_stub) VALUES (?, 1)")
        .bind(chat_id)
        .execute(&state.settings.database)
        .await
        .unwrap();
    let deleted = call(
        state.clone(),
        request(
            "DELETE",
            &format!("/api/chats/{chat_id}"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(json(deleted).await["deleted"], serde_json::json!(true));
    let stubs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_prefs WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(
        stubs, 0,
        "the panel delete must return the chat to the global defaults"
    );
}

/// # Panics
///
/// When a rejected router update still writes the group toggle.
#[tokio::test]
async fn rejects_a_chat_update_before_writing_the_group_toggle() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let chat_id = -910_030_i64;
    let response = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/chats/{chat_id}"),
            Some(&auth),
            Some(r#"{"enabled":true,"router_min_confidence":2.0}"#),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM group_settings WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(rows, 0, "a rejected request must not persist the toggle");
    let router_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_settings")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(router_rows, 0);
}

/// Seeds one chat with a legacy summary and one message.
///
/// # Panics
///
/// When the fixture or the inserts fail.
async fn seeded_chat(chat_id: i64) -> (tempfile::TempDir, WebState, i64) {
    let (dir, state) = fixture().await;
    let _summary = sqlx::query(
        "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) VALUES (?, ?, 0, ?)",
    )
    .bind(chat_id)
    .bind("старая сводка")
    .bind(now())
    .execute(&state.settings.database)
    .await
    .unwrap();
    let message_id: i64 = sqlx::query_scalar(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, 1, 'Owner', 'user', 'привет', 10, 0, ?, NULL) RETURNING id",
    )
    .bind(chat_id)
    .bind(now())
    .fetch_one(&state.settings.database)
    .await
    .unwrap();
    (dir, state, message_id)
}

/// # Panics
///
/// When the chat listing masks a scheduled-task count query failure.
#[tokio::test]
async fn chat_list_propagates_scheduled_task_count_failure() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let _: SqliteQueryResult = sqlx::query("DROP TABLE scheduled_tasks")
        .execute(&state.settings.database)
        .await
        .unwrap();
    let response = call(state, request("GET", "/api/chats", Some(&auth), None)).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

/// # Panics
///
/// When the chat listing or memory view misses a stored row.
#[tokio::test]
async fn chat_memory_lists_summary_and_messages() {
    let chat_id = -910_020_i64;
    let (_dir, state, _message_id) = seeded_chat(chat_id).await;
    let auth = auth_cookie(&state).await;

    let listed = call(
        state.clone(),
        request("GET", "/api/chats", Some(&auth), None),
    )
    .await;
    let rows = json(listed).await;
    let row = &rows["chats"][0];
    assert_eq!(row["chat_id"], serde_json::json!(chat_id));
    assert_eq!(row["messages_total"], serde_json::json!(1_i64));
    assert_eq!(row["messages_active"], serde_json::json!(1_i64));
    assert_eq!(row["summary_chars"], serde_json::json!(13_i64));

    let memory = call(
        state,
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(memory.status(), StatusCode::OK);
    let body = json(memory).await;
    assert_eq!(body["summary"]["text"], "старая сводка");
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["text"], "привет");
    assert_eq!(messages[0]["compacted"], false);
    assert_eq!(messages[0]["forgotten"], false);
    assert_eq!(body["has_more"], false);
}

/// # Panics
///
/// When cursor pagination or query validation returns an unexpected response.
#[tokio::test]
async fn chat_memory_paginates_with_before_id_and_validates_query() {
    let chat_id = -910_023_i64;
    let (_dir, state, _first_id) = seeded_chat(chat_id).await;
    for idx in 2_i32..=4_i32 {
        let text = format!("сообщение {idx}");
        record_message(
            &state.settings.database,
            RecordMessage::new(ChatId(chat_id), 1, "Owner", "user", &text),
        )
        .await
        .unwrap();
    }
    let auth = auth_cookie(&state).await;

    let first = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?limit=2"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = json(first).await;
    assert_eq!(first_body["has_more"], true);
    assert_eq!(first_body["summary"]["text"], "старая сводка");
    let first_msgs = first_body["messages"].as_array().unwrap();
    assert_eq!(first_msgs.len(), 2);
    assert_eq!(first_msgs[0]["text"], "сообщение 4");
    assert_eq!(first_msgs[1]["text"], "сообщение 3");
    let before_id = first_msgs[1]["id"].as_i64().unwrap();

    let second = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?before_id={before_id}&limit=2"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(second.status(), StatusCode::OK);
    let second_body = json(second).await;
    assert_eq!(second_body["has_more"], false);
    assert!(second_body["summary"].is_null());
    let second_msgs = second_body["messages"].as_array().unwrap();
    assert_eq!(second_msgs.len(), 2);
    assert_eq!(second_msgs[0]["text"], "сообщение 2");
    assert_eq!(second_msgs[1]["text"], "привет");

    let bad_before = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?before_id=0"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(bad_before.status(), StatusCode::BAD_REQUEST);

    let bad_limit = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?limit=0"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(bad_limit.status(), StatusCode::BAD_REQUEST);

    let malformed_before = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?before_id=abc"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(malformed_before.status(), StatusCode::BAD_REQUEST);
    assert!(json(malformed_before).await["error"].is_string());

    let malformed_limit = call(
        state,
        request(
            "GET",
            &format!("/api/chats/{chat_id}/memory?limit=abc"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(malformed_limit.status(), StatusCode::BAD_REQUEST);
    assert!(json(malformed_limit).await["error"].is_string());
}

/// # Panics
///
/// When a chat memory write step returns an unexpected response.
#[tokio::test]
async fn chat_memory_writes_summary_forget_and_delete() {
    let chat_id = -910_021_i64;
    let (_dir, state, message_id) = seeded_chat(chat_id).await;
    let auth = auth_cookie(&state).await;

    let replaced = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/chats/{chat_id}/memory"),
            Some(&auth),
            Some(r#"{"summary":"новая сводка"}"#),
        ),
    )
    .await;
    assert_eq!(replaced.status(), StatusCode::OK);
    assert_eq!(json(replaced).await["summary"], "новая сводка");

    let unsafe_summary = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/chats/{chat_id}/memory"),
            Some(&auth),
            Some(r#"{"summary":"см. https://example.org"}"#),
        ),
    )
    .await;
    assert_eq!(unsafe_summary.status(), StatusCode::BAD_REQUEST);

    let forgotten = call(
        state.clone(),
        request(
            "POST",
            &format!("/api/chats/{chat_id}/forget"),
            Some(&auth),
            Some(&format!(r#"{{"id":{message_id}}}"#)),
        ),
    )
    .await;
    assert_eq!(forgotten.status(), StatusCode::OK);
    assert_eq!(json(forgotten).await["forgotten"], true);
    let flags: i64 = sqlx::query_scalar("SELECT flags FROM chat_messages WHERE id = ?")
        .bind(message_id)
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(flags & FLAG_FORGOTTEN, FLAG_FORGOTTEN);
    let compacted: Option<i64> =
        sqlx::query_scalar("SELECT compacted_at FROM chat_messages WHERE id = ?")
            .bind(message_id)
            .fetch_one(&state.settings.database)
            .await
            .unwrap();
    assert!(compacted.is_some());

    let compacted_id: i64 = sqlx::query_scalar(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, 1, 'Owner', 'user', 'уже в сводке', 11, 0, ?, ?) RETURNING id",
    )
    .bind(chat_id)
    .bind(now())
    .bind(now())
    .fetch_one(&state.settings.database)
    .await
    .unwrap();
    let in_summary = call(
        state.clone(),
        request(
            "POST",
            &format!("/api/chats/{chat_id}/forget"),
            Some(&auth),
            Some(&format!(r#"{{"id":{compacted_id}}}"#)),
        ),
    )
    .await;
    assert_eq!(
        in_summary.status(),
        StatusCode::CONFLICT,
        "a compacted message is already in the summary"
    );

    let deleted = call(
        state.clone(),
        request(
            "DELETE",
            &format!("/api/chats/{chat_id}/memory"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(json(deleted).await["deleted"], true);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_summaries")
        .fetch_one(&state.settings.database)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

/// # Panics
///
/// When the media endpoint answers without a session or outside a missing binding.
#[tokio::test]
async fn chat_media_requires_auth_and_404s_on_a_missing_binding() {
    let chat_id = -910_022_i64;
    let (_dir, state, _message_id) = seeded_chat(chat_id).await;

    let unauthenticated = call(
        state.clone(),
        request("GET", &format!("/api/chats/{chat_id}/media/10"), None, None),
    )
    .await;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let auth = auth_cookie(&state).await;
    let missing = call(
        state,
        request(
            "GET",
            &format!("/api/chats/{chat_id}/media/999"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// Task body used by scheduled-task CRUD tests.
const TASK_BODY: &str = r#"{"chat_id":42,"prompt":"проверь новости","cron_expr":"0 10 * * *","enabled":true,"spend_cap_usd":0.2}"#;

/// # Panics
///
/// When scheduled task CRUD validation or listing drifts.
#[tokio::test]
async fn scheduled_tasks_crud_validates_and_lists_next_runs() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let created = call(
        state.clone(),
        request("POST", "/api/scheduled-tasks", Some(&auth), Some(TASK_BODY)),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task = json(created).await;
    let id = task["id"].as_i64().unwrap();
    assert_eq!(task["enabled"], true);
    assert!(task["next_run_at"].as_i64().is_some());
    assert_eq!(task["next_runs"].as_array().unwrap().len(), 3);
    assert_eq!(task["spend_cap_usd"], serde_json::json!(0.2_f64));

    let bad = call(
        state.clone(),
        request(
            "POST",
            "/api/scheduled-tasks",
            Some(&auth),
            Some(r#"{"chat_id":42,"prompt":"x","cron_expr":"*/5 * * * *"}"#),
        ),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let listed_response = call(
        state.clone(),
        request("GET", "/api/scheduled-tasks?chat_id=42", Some(&auth), None),
    )
    .await;
    assert_eq!(listed_response.status(), StatusCode::OK);
    let listed = json(listed_response).await;
    assert_eq!(
        listed["defaults"]["min_interval_minutes"].as_i64().unwrap(),
        30_i64
    );
    assert_eq!(listed["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(listed["tasks"][0]["id"].as_i64().unwrap(), id);

    let updated_response = call(
        state.clone(),
        request(
            "PUT",
            &format!("/api/scheduled-tasks/{id}"),
            Some(&auth),
            Some(r#"{"prompt":"новый промпт","enabled":false}"#),
        ),
    )
    .await;
    assert_eq!(updated_response.status(), StatusCode::OK);
    let updated = json(updated_response).await;
    assert_eq!(updated["prompt"], "новый промпт");
    assert_eq!(updated["enabled"], false);
    assert!(updated["next_run_at"].is_null());

    let runs = call(
        state.clone(),
        request(
            "GET",
            &format!("/api/scheduled-tasks/{id}/runs"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(runs.status(), StatusCode::OK);
    assert_eq!(json(runs).await["runs"].as_array().unwrap().len(), 0);

    let no_bot = call(
        state.clone(),
        request(
            "POST",
            &format!("/api/scheduled-tasks/{id}/run"),
            Some(&auth),
            Some("{}"),
        ),
    )
    .await;
    assert_eq!(no_bot.status(), StatusCode::SERVICE_UNAVAILABLE);

    let deleted = call(
        state.clone(),
        request(
            "DELETE",
            &format!("/api/scheduled-tasks/{id}"),
            Some(&auth),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(json(deleted).await["deleted"], true);
    let remaining_response = call(
        state,
        request("GET", "/api/scheduled-tasks", Some(&auth), None),
    )
    .await;
    assert_eq!(
        json(remaining_response).await["tasks"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

/// # Panics
///
/// When PUT drops the latest run or today's spend from the task response.
#[tokio::test]
async fn scheduled_task_update_returns_latest_run_and_spend() {
    let (_dir, state) = fixture().await;
    let auth = auth_cookie(&state).await;
    let created = call(
        state.clone(),
        request("POST", "/api/scheduled-tasks", Some(&auth), Some(TASK_BODY)),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let id = json(created).await["id"].as_i64().unwrap();
    let now = unix_now();
    let run_id = scheduled_runs::insert_run(
        &state.settings.database,
        id,
        "manual",
        "success",
        now,
        Some(now),
    )
    .await
    .unwrap();
    scheduled_runs::finish_run(
        &state.settings.database,
        run_id,
        "success",
        "",
        "сводка",
        150_000,
        now,
    )
    .await
    .unwrap();
    let updated_response = call(
        state,
        request(
            "PUT",
            &format!("/api/scheduled-tasks/{id}"),
            Some(&auth),
            Some(r#"{"prompt":"новый промпт"}"#),
        ),
    )
    .await;
    assert_eq!(updated_response.status(), StatusCode::OK);
    let updated = json(updated_response).await;
    assert_eq!(updated["spent_today_microdollars"], 150_000_i64);
    assert_eq!(updated["spent_today_usd"], serde_json::json!(0.15_f64));
    assert_eq!(updated["last_run"]["id"], run_id);
    assert_eq!(updated["last_run"]["preview"], "сводка");
}

/// # Panics
///
/// When a manual run does not execute a paused task, deliver without a reply
/// target, or leaves its schedule untouched.
#[tokio::test]
async fn manual_scheduled_run_answers_and_keeps_the_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = test_support::fake_settings(dir.path(), "#!/bin/sh\n").await;
    let llm = test_support::mock_server(vec![test_support::reply_response("готовая сводка")]).await;
    let mut chat = ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "test".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    );
    chat.code_dir = dir.path().to_path_buf();
    settings.chat = Some(chat);
    let (bot, calls, server) = test_support::recording_bot(true, true).await;
    settings.bot = Some(bot);
    let state = WebState {
        settings: Arc::new(settings),
        config_lock: Arc::new(Mutex::new(())),
    };
    let auth = auth_cookie(&state).await;
    let created = call(
        state.clone(),
        request(
            "POST",
            "/api/scheduled-tasks",
            Some(&auth),
            Some(r#"{"chat_id":42,"prompt":"проверь новости","cron_expr":"0 10 * * *","enabled":false}"#),
        ),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task = json(created).await;
    let id = task["id"].as_i64().unwrap();

    let started = call(
        state.clone(),
        request(
            "POST",
            &format!("/api/scheduled-tasks/{id}/run"),
            Some(&auth),
            Some("{}"),
        ),
    )
    .await;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let run_id = json(started).await["run_id"].as_i64().unwrap();

    let mut finished = false;
    for _ in 0..100_usize {
        let runs = call(
            state.clone(),
            request(
                "GET",
                &format!("/api/scheduled-tasks/{id}/runs"),
                Some(&auth),
                None,
            ),
        )
        .await;
        let body = json(runs).await;
        let run = body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["id"].as_i64() == Some(run_id))
            .cloned()
            .unwrap();
        if !run["finished_at"].is_null() {
            assert_eq!(run["status"], "success");
            assert_eq!(run["trigger"], "manual");
            assert!(run["preview"].as_str().unwrap().contains("готовая сводка"));
            finished = true;
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert!(finished, "manual run did not finish");

    let listed_response = call(
        state.clone(),
        request("GET", "/api/scheduled-tasks", Some(&auth), None),
    )
    .await;
    let listed = json(listed_response).await;
    assert!(listed["tasks"][0]["next_run_at"].is_null());
    assert!(
        listed["tasks"][0]["last_run_at"].as_i64().is_some(),
        "manual run must update last_run_at: {listed}"
    );
    let sent: Vec<(String, String)> = calls.lock().await.clone();
    let message = sent
        .iter()
        .find(|(path, _)| test_support::api_method_is(path, "sendMessage"))
        .expect("scheduled reply must reach Telegram");
    assert!(message.1.contains("готовая сводка"), "{}", message.1);
    let body = test_support::body_of(&message.1);
    assert!(
        body.get("reply_parameters").is_none_or(Value::is_null),
        "scheduled reply must not carry reply_parameters: {body}"
    );
    server.abort();
    llm.task.abort();
}

/// Returns the first raw hex color in a stylesheet fragment.
fn find_raw_hex_color(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0_usize;
    while index < bytes.len() {
        if bytes[index] != b'#' {
            index = index.saturating_add(1);
            continue;
        }
        let next = index.saturating_add(1);
        let mut end = next;
        while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
            end = end.saturating_add(1);
        }
        let digits = end.saturating_sub(next);
        let identifier_continues = bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-');
        if matches!(digits, 3 | 4 | 6 | 8) && !identifier_continues {
            return Some(text[index..end].to_owned());
        }
        index = end.max(next);
    }
    None
}

/// Returns the first CSS rule body matching `selector` and containing `expected`.
///
/// # Panics
///
/// When no rule matches or a rule block is unclosed.
fn rule_body<'css>(css: &'css str, selector: &str, expected: &str) -> &'css str {
    let marker = format!("{selector} {{");
    css.match_indices(marker.as_str())
        .map(|(index, found)| {
            let body_start = index.saturating_add(found.len());
            let body_end = body_start
                .saturating_add(css[body_start..].find('}').expect("rule body must close"));
            &css[body_start..body_end]
        })
        .find(|body| body.contains(expected))
        .unwrap_or_else(|| panic!("missing `{selector}` rule containing `{expected}`"))
}

const DARK_THEME_TOKENS: &[&str] = &[
    "--bg: #0f0f11",
    "--sidebar-bg: #141417",
    "--surface: #18181b",
    "--surface-2: #202024",
    "--field-bg: #141417",
    "--surface-hover: #27272c",
    "--surface-selected: #25252b",
    "--border: #2a2a30",
    "--border-strong: #3f3f46",
    "--hairline: #27272a",
    "--divider-soft: #222226",
    "--ink: #f4f4f5",
    "--fg: #f4f4f5",
    "--body: #f4f4f5",
    "--muted: #a1a1aa",
    "--body-muted: #d4d4d8",
    "--primary: #0066cc",
    "--on-primary: #ffffff",
    "--primary-focus: #3b9eff",
    "--primary-on-dark: #3b9eff",
    "--link-accent: #3b9eff",
    "--tab-accent: #3b9eff",
    "--accent: #3b9eff",
    "--accent-ink: #09090b",
    "--danger: #f87171",
    "--warn: #eab308",
    "--scroll: #3f3f46",
    "--surface-black: #09090b",
    "--surface-tile-1: #18181b",
    "--surface-tile-2: #27272a",
    "--surface-tile-divider: #2e2e34",
    "--surface-chip-translucent: #52525b",
    "--on-dark: #ffffff",
    "--radius-sm: 6px",
    "--radius-md: 8px",
    "--radius-lg: 12px",
    "--radius-pill: 9999px",
    "--text-sm: 13px",
    "--text-base: 14px",
    "--text-field: 14px",
    "--text-xl: 20px",
    "--control-h: 32px",
    "--font-display:",
    "--font-text:",
];

const LIGHT_THEME_TOKENS: &[&str] = &[
    "--bg: #f5f5f7",
    "--sidebar-bg: #ececef",
    "--surface: #ffffff",
    "--surface-2: #f4f4f6",
    "--field-bg: #ffffff",
    "--surface-hover: #e8e8ed",
    "--surface-selected: #ffffff",
    "--border: #d4d4d8",
    "--border-strong: #a1a1aa",
    "--hairline: #e4e4e7",
    "--divider-soft: #ebebee",
    "--ink: #18181b",
    "--fg: #18181b",
    "--body: #18181b",
    "--muted: #52525b",
    "--primary: #0066cc",
    "--primary-focus: #0071e3",
    "--link-accent: #0066cc",
    "--tab-accent: #0066cc",
    "--accent: #0066cc",
    "--accent-ink: #ffffff",
    "--danger: #b91c1c",
    "--warn: #a16207",
    "--scroll: #c7c7cc",
];

const REQUIRED_HTML_IDS: &[&str] = &[
    "sidebar-spend",
    "spend-day",
    "spend-week",
    "logout",
    "auth",
    "auth-title",
    "auth-setup",
    "setup-password",
    "setup-repeat",
    "auth-login",
    "login-password",
    "auth-status",
    "tabs",
    "tab-memory",
    "tab-config",
    "tab-chats",
    "tab-tasks",
    "tab-access",
    "status",
    "error",
    "panel-memory",
    "panel-config",
    "panel-chats",
    "panel-tasks",
    "panel-access",
    "scope-global",
    "scope-chat",
    "memory-new-topic",
    "memory-new-fact",
    "memory-new-source",
    "memory-new-save",
    "memory-empty",
    "topics",
    "memory-chat",
    "memory-chat-view",
    "config-search",
    "config-changed",
    "config-changed-count",
    "config-toggle-all",
    "config-empty",
    "config-sections",
    "chat-search",
    "chat-select",
    "chats-defaults",
    "chats-empty",
    "chat-list",
    "chat-panel",
    "chat-title",
    "chat-meta",
    "chat-group-fields",
    "chat-enabled",
    "chat-group-actions",
    "chat-enabled-save",
    "chat-router-mode",
    "chat-router-confidence",
    "chat-router-save",
    "chat-router-reset",
    "chat-memory-view",
    "task-search",
    "task-chat-filter",
    "tasks-defaults",
    "task-create-card",
    "task-new-chat",
    "task-new-cron",
    "task-new-prompt",
    "task-new-spend",
    "task-new-enabled",
    "task-new-save",
    "tasks-empty",
    "tasks-empty-text",
    "tasks-empty-create",
    "tasks-list",
    "task-runs-panel",
    "task-runs-title",
    "task-runs-close",
    "task-runs-empty",
    "task-runs-list",
    "access-form",
    "access-current",
    "access-new",
    "access-repeat",
    "access-save",
];

/// Verifies the theme token blocks and returns CSS outside them.
///
/// # Panics
///
/// When a required dark, light, or coarse-pointer token declaration is missing.
fn assert_theme_token_blocks(style: &str) -> String {
    let (root, rest) = style.split_once('}').unwrap();
    assert!(
        root.contains("color-scheme: dark light"),
        "root block: {root}"
    );
    for declaration in DARK_THEME_TOKENS {
        assert!(
            root.contains(declaration),
            "missing design token `{declaration}` in root block: {root}"
        );
    }
    let coarse = style
        .split_once("@media (pointer: coarse)")
        .expect("stylesheet must raise the control height for coarse pointers")
        .1;
    let coarse_root = coarse
        .split_once('}')
        .expect("coarse-pointer :root block must close")
        .0;
    for declaration in ["--control-h: 44px", "--text-field: 16px"] {
        assert!(
            coarse_root.contains(declaration),
            "missing coarse-pointer token `{declaration}`: {coarse_root}"
        );
    }

    let light_marker = "@media (prefers-color-scheme: light)";
    let light_start = rest
        .find(light_marker)
        .expect("stylesheet must remap tokens for the light appearance");
    let after_marker = &rest[light_start.saturating_add(light_marker.len())..];
    let (light_prefix, light_open) = after_marker
        .split_once(":root")
        .expect("light appearance must scope overrides to :root");
    let light_body = light_open
        .trim_start()
        .strip_prefix('{')
        .expect("light :root block must open with `{`");
    let (light_root, after_light_root) = light_body
        .split_once('}')
        .expect("light :root block must close");
    assert!(
        light_root.contains("color-scheme: light"),
        "light root block: {light_root}"
    );
    for declaration in LIGHT_THEME_TOKENS {
        assert!(
            light_root.contains(declaration),
            "missing light token `{declaration}` in light root block: {light_root}"
        );
    }
    let after_media = after_light_root
        .trim_start()
        .strip_prefix('}')
        .expect("light appearance media block must close after :root");
    let before_light = &rest[..light_start];
    format!("{before_light}{light_prefix}{after_media}")
}

/// # Panics
///
/// When a required lightbox rule is missing.
fn assert_lightbox_rules(style: &str) {
    let lightbox_open = rule_body(
        style,
        ".lightbox[open]",
        "grid-template-rows: auto minmax(0, 1fr) auto",
    );
    assert!(
        lightbox_open.contains("display: grid"),
        "lightbox: {lightbox_open}"
    );
    let lightbox_top = rule_body(style, ".lightbox-top", "justify-content: space-between");
    assert!(
        lightbox_top.contains("display: flex"),
        "lightbox top: {lightbox_top}"
    );
    let lightbox_bar = rule_body(
        style,
        ".lightbox-bar",
        "border-top: 1px solid var(--surface-tile-divider)",
    );
    assert!(
        !lightbox_bar.contains("button"),
        "lightbox bar must not hold buttons: {lightbox_bar}"
    );
    let prev = rule_body(style, ".lightbox-nav.lightbox-prev", "left: 16px");
    assert!(prev.contains("left: 16px"), "lightbox prev: {prev}");
    let next = rule_body(style, ".lightbox-nav.lightbox-next", "right: 16px");
    assert!(next.contains("right: 16px"), "lightbox next: {next}");
}

/// Verifies the component, lightbox, and responsive rules in `style.css`.
///
/// # Panics
///
/// When a required component, lightbox, or hover rule is missing.
fn assert_component_rules(style: &str) {
    let primary = rule_body(style, "button.primary", "border-radius: var(--radius-sm)");
    assert!(
        primary.contains("background: var(--primary)")
            && primary.contains("min-height: var(--control-h)")
            && primary.contains("font-size: var(--text-sm)"),
        "primary button: {primary}"
    );
    let sidebar_base = rule_body(style, ".sidebar", "background: var(--sidebar-bg)");
    assert!(
        sidebar_base.contains("border-bottom: 1px solid var(--hairline)"),
        "sidebar base: {sidebar_base}"
    );
    let sidebar = rule_body(style, ".sidebar", "width: 220px");
    assert!(
        sidebar.contains("border-right: 1px solid var(--hairline)"),
        "sidebar: {sidebar}"
    );
    let chats = rule_body(
        style,
        ".chats-layout",
        "grid-template-columns: 280px minmax(0, 1fr)",
    );
    assert!(chats.contains("gap: 20px"), "chats layout: {chats}");
    let config_row = rule_body(
        style,
        ".config-row",
        "border-top: 1px solid var(--hairline)",
    );
    assert!(
        config_row.contains("justify-content: space-between") && config_row.contains("gap: 16px"),
        "config row: {config_row}"
    );
    let task_summary = rule_body(style, ".task-summary", "justify-content: space-between");
    assert!(
        task_summary.contains("display: flex"),
        "task summary: {task_summary}"
    );
    assert_lightbox_rules(style);
    let preview = rule_body(style, ".task-preview", "overflow: hidden");
    assert!(
        preview.contains("text-overflow: ellipsis") && preview.contains("white-space: nowrap"),
        "task preview: {preview}"
    );
    let message_actions = rule_body(style, ".message .actions button", "flex: 0 0 auto");
    assert!(
        message_actions.contains("border-radius: var(--radius-sm)"),
        "message actions: {message_actions}"
    );
    assert!(
        !style.contains("opacity:") && !style.contains("min-width: 120px"),
        "disabled opacity and 120px button min-width must not return"
    );
    for selector in [
        "[data-focus-host]:focus-visible",
        "button:hover:not(:disabled):not([aria-disabled=\"true\"])",
        ".toolbar button:hover:not(:disabled):not([aria-disabled=\"true\"])",
        ".fields button:hover:not(:disabled):not([aria-disabled=\"true\"])",
        "button.chat-media-frame:hover:not(:disabled):not([aria-disabled=\"true\"])",
        "summary:hover",
        "@media (hover: hover)",
        "@media (prefers-reduced-motion: reduce)",
        "@media (pointer: coarse)",
        "@media (prefers-color-scheme: light)",
        "background: var(--surface-hover)",
        ".chat-list-item[aria-current=\"true\"]",
        ".message-head",
        ".config-actions",
        ".task-editor",
        ".sidebar-footer",
        ".sidebar-spend",
        "button.ghost.danger",
    ] {
        assert!(
            style.contains(selector),
            "stylesheet must declare `{selector}`"
        );
    }
}

/// # Panics
///
/// When the embedded stylesheet or markup drifts from the design tokens.
#[test]
fn embedded_assets_use_design_tokens() {
    let style = include_str!("web_assets/style.css");
    let html = include_str!("web_assets/index.html");

    let outside_tokens = assert_theme_token_blocks(style);
    if let Some(raw) = find_raw_hex_color(&outside_tokens) {
        panic!("raw hex color `{raw}` outside the :root token blocks");
    }
    let lower_outside = outside_tokens.to_ascii_lowercase();
    for function in ["rgb(", "rgba(", "hsl(", "hsla("] {
        assert!(
            !lower_outside.contains(function),
            "raw color function `{function}` outside the :root token blocks"
        );
    }

    for line in style.lines().filter(|line| line.contains("font-size:")) {
        let value = line
            .split_once("font-size:")
            .unwrap()
            .1
            .trim()
            .trim_end_matches(';');
        assert!(
            value == "inherit" || value.contains("var(--text-"),
            "font-size must use a text token: {line}"
        );
        assert!(!value.contains("px"), "font-size must not use px: {line}");
    }
    for weight in ["font-weight: 500", "font-weight: 650"] {
        assert!(!style.contains(weight), "`{weight}` must not remain");
    }

    assert_component_rules(style);

    assert!(
        !html.contains("style="),
        "index.html must not contain inline styles"
    );
    assert!(
        html.contains("<meta name=\"color-scheme\" content=\"dark light\">"),
        "index.html must declare the dark-first color scheme"
    );
    assert!(
        !html.contains("content=\"#"),
        "index.html must not carry a raw theme-color hex"
    );
    for marker in [
        "<div class=\"shell\">",
        "<aside class=\"sidebar\">",
        "<div class=\"sidebar-footer\">",
        "<div class=\"workspace\">",
        "<div class=\"chats-layout\">",
        "<aside class=\"chat-list-pane\"",
        "<ul class=\"chat-list\" id=\"chat-list\"",
    ] {
        assert!(html.contains(marker), "index.html must contain `{marker}`");
    }
    for id in REQUIRED_HTML_IDS {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html must keep `id=\"{id}\"`"
        );
    }
}
