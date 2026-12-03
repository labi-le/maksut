#![cfg(unix)]
//! HTTP surface tests: authorization gates, the memory write path, the config
//! whitelist, and the router wiring (static assets, CSP, body limit).

use crate::web::WebState;
use crate::web_config::{EDITABLE, EditKind};
use crate::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use core::fmt::{Result as FmtResult, Write as _};
use sqlx::sqlite::SqliteQueryResult;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tower::ServiceExt as _;

const TOKEN: &str = "123456:test-token";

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
        bot_token: Arc::from(TOKEN),
        config_lock: Arc::new(Mutex::new(())),
    };
    (dir, state)
}

fn auth_value(user_id: u64) -> String {
    format!(
        "tma {}",
        test_support::signed_init_data(TOKEN, user_id, now())
    )
}

/// # Panics
///
/// When the builder rejects the method, URI, or body.
fn request(
    method: &str,
    uri: &str,
    authorized_as: Option<&str>,
    body: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(value) = authorized_as {
        builder = builder.header(header::AUTHORIZATION, value);
    }
    match body {
        Some(text) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(text.to_owned()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

/// Every endpoint sits behind the router, where the authorization layer sees
/// the headers before any body extractor runs.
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
/// When the body is read before authorization.
#[tokio::test]
async fn rejects_an_unauthenticated_body_before_reading_it() {
    let (_dir, state) = fixture().await;
    // Over `web.max_body_bytes` and not JSON: a gate that read the body first
    // would answer 413 or 400, the authorization layer answers from headers.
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
/// When another user or an expired payload is accepted.
#[tokio::test]
async fn rejects_another_user_and_expired_payloads() {
    let (_dir, state) = fixture().await;
    let forbidden = call(
        state.clone(),
        request("GET", "/api/memory", Some(&auth_value(2)), None),
    )
    .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let stale_token = test_support::signed_init_data(TOKEN, 1, now() - 3 * 86_400);
    let expired = call(
        state,
        request(
            "GET",
            "/api/memory",
            Some(&format!("tma {stale_token}")),
            None,
        ),
    )
    .await;
    assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);
}

/// # Panics
///
/// When the owner does not receive the stored rows.
#[tokio::test]
async fn lists_memory_for_the_owner() {
    let (_dir, state) = fixture().await;
    insert_row(&state, "src/main.rs", "факт один", SOURCE).await;
    insert_row(&state, "директива", "директива владельца", "").await;
    let response = call(
        state,
        request("GET", "/api/memory", Some(&auth_value(1)), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let items = json(response).await;
    let rows = items.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|item| item.get("fact_max_chars").is_some()));
}

/// # Panics
///
/// When the edit does not reach the shared write path.
#[tokio::test]
async fn edits_a_code_fact_through_the_shared_write_path() {
    let (dir, state) = fixture().await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "старый факт", SOURCE).await;

    let response = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth_value(1)),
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
/// When a pre-rename row is not normalized.
#[tokio::test]
async fn normalizes_a_row_that_predates_the_repository_rename() {
    let (dir, state) = fixture().await;
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "старый факт", LEGACY_SOURCE).await;

    let response = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth_value(1)),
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
/// When an owner directive or unknown row is accepted.
#[tokio::test]
async fn refuses_owner_directives_and_unknown_rows() {
    let (_dir, state) = fixture().await;
    insert_row(&state, "директива", "не трогать", "").await;

    let edit = call(
        state.clone(),
        request(
            "PUT",
            &topic_uri("директива"),
            Some(&auth_value(1)),
            Some(r#"{"fact":"новое"}"#),
        ),
    )
    .await;
    assert_eq!(edit.status(), StatusCode::CONFLICT);

    let delete = call(
        state.clone(),
        request(
            "DELETE",
            &topic_uri("директива"),
            Some(&auth_value(1)),
            None,
        ),
    )
    .await;
    assert_eq!(delete.status(), StatusCode::CONFLICT);

    let missing = call(
        state,
        request(
            "DELETE",
            &topic_uri("нет такой"),
            Some(&auth_value(1)),
            None,
        ),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

/// # Panics
///
/// When the row is not deleted.
#[tokio::test]
async fn deletes_a_code_fact() {
    let (_dir, state) = fixture().await;
    insert_row(&state, "src/main.rs", "факт", SOURCE).await;
    let response = call(
        state.clone(),
        request(
            "DELETE",
            &topic_uri("src/main.rs"),
            Some(&auth_value(1)),
            None,
        ),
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
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    insert_row(&state, "main fn", "факт", SOURCE).await;
    let response = call(
        state,
        request(
            "PUT",
            &topic_uri("main fn"),
            Some(&auth_value(1)),
            Some(r#"{"fact":" "}"#),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// # Panics
///
/// When the config view exposes more than `EDITABLE`.
#[tokio::test]
async fn exposes_only_the_config_whitelist() {
    let (_dir, state) = fixture().await;
    let response = call(
        state,
        request("GET", "/api/config", Some(&auth_value(1)), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let items = json(response).await;
    let rows = items.as_array().unwrap();
    assert_eq!(rows.len(), EDITABLE.len());
    let media = rows
        .iter()
        .find(|item| item["key"] == "media.max_bytes")
        .unwrap();
    assert_eq!(media["kind"], "int");
    assert_eq!(media["restart_required"], true);
    assert!(
        rows.iter()
            .all(|item| item["kind"] == "int" || item["kind"] == "str")
    );
    assert!(EDITABLE.iter().any(|entry| entry.kind == EditKind::Str));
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
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(
        csp.contains("script-src 'self' https://telegram.org"),
        "{csp}"
    );
    // The Telegram Web SDK injects its iframe stylesheet; tightening this
    // without moving the SDK to a same-origin copy breaks the Web client.
    assert!(csp.contains("style-src 'self' 'unsafe-inline'"), "{csp}");
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(html.contains("panel-memory"));
    assert!(html.contains("/app.js"));

    let script = app
        .oneshot(
            Request::builder()
                .uri("/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(script.status(), StatusCode::OK);
}

/// # Panics
///
/// When a body over the configured limit is accepted.
#[tokio::test]
async fn rejects_a_body_over_the_configured_limit() {
    let (_dir, state) = fixture().await;
    let app = web::router(state);
    let payload = "x".repeat(20_000);
    let request = Request::builder()
        .method("PUT")
        .uri("/api/memory/topic")
        .header(
            header::AUTHORIZATION,
            format!("tma {}", test_support::signed_init_data(TOKEN, 1, now())),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, payload.len())
        .body(Body::from(payload))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// # Panics
///
/// When the web app button appears without a configured base URL.
#[test]
fn settings_reply_builds_a_web_app_button_only_when_configured() {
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
        value["inline_keyboard"][0][0]["web_app"]["url"],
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
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = web::router(state);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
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

    let data = test_support::signed_init_data(TOKEN, 1, now());
    let owned = client
        .get(format!("{base}/api/memory"))
        .header("Authorization", format!("tma {data}"))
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
    let auth = auth_value(1);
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
            Some(r#"{"router_mode":"off","router_min_confidence":0.35}"#),
        ),
    )
    .await;
    assert_eq!(put.status(), StatusCode::OK);
    let item = json(put).await;
    assert_eq!(item["chat_id"], serde_json::json!(chat_id));
    assert_eq!(item["router_mode"], "off");
    assert_eq!(item["router_min_confidence"], serde_json::json!(0.35_f64));

    let list = call(
        state.clone(),
        request("GET", "/api/chats", Some(&auth), None),
    )
    .await;
    let listed = json(list).await;
    assert_eq!(
        listed["chats"],
        serde_json::json!([{
            "chat_id": chat_id,
            "router_mode": "off",
            "router_min_confidence": 0.35_f64
        }])
    );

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
}
