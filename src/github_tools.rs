use crate::chat_stub::TurnProgress;
use crate::github_render::OUTPUT_CHARS;
use crate::read_url::truncate_chars;
use crate::user_errors::internal_reason;
use crate::*;
use reqwest::header::{ACCEPT as ACCEPT_HEADER, USER_AGENT};
use serde_json::json;
use std::sync::{LazyLock, Mutex};
use url::{UrlQuery, form_urlencoded::Serializer};

/// GitHub API media type requested from every endpoint.
const ACCEPT: &str = "application/vnd.github+json";
/// Largest issue or PR number accepted from model arguments.
const MAX_NUMBER: u64 = 100_000_000;
/// Longest search query accepted from the model.
const MAX_QUERY_CHARS: usize = 200;
/// Longest search label accepted from the model.
const MAX_LABEL_CHARS: usize = 100;
/// Longest comment body accepted from the model.
const MAX_COMMENT_CHARS: usize = 2000;
/// Comments fetched per page when including an issue discussion.
const MAX_COMMENTS: u64 = 20;
/// Maximum cached issue renderings kept in memory.
const CACHE_ENTRIES: usize = 256;
/// Qualifiers that can widen a search past the configured repository.
const REPO_QUALIFIERS: [&str; 3] = ["repo:", "org:", "user:"];

/// Reads a GitHub bearer token from the environment on every call.
///
/// Rotation takes effect without a restart. The token is never stored in the
/// config, logged, or echoed back to the chat. Without it reads stay anonymous
/// and writes fail with an explicit message.
pub(crate) fn token_from_env() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .filter_map(|name| env::var(name).ok())
        .map(|token| token.trim().to_owned())
        .find(|token| !token.is_empty())
}

/// Reused HTTP client with a fixed host and no redirects.
static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(config().github.timeout_secs))
        // The host is fixed by config; a redirect must not become a request to
        // an address the model influenced.
        .redirect(Policy::none())
        .no_proxy()
        .build()
        .ok()
});

/// Clones the shared HTTP client.
///
/// # Errors
///
/// Returns an error when the client could not be built at startup.
fn client() -> Result<reqwest::Client, String> {
    CLIENT
        .clone()
        .ok_or_else(|| "GitHub-клиент недоступен".to_owned())
}

/// A rendered issue stored until its cache entry expires.
struct CachedIssue {
    /// When the entry was stored, used for TTL and eviction ordering.
    stored_at: time::Instant,
    /// Pre-rendered issue text.
    text: String,
}

/// Cache key: API base, issue number, and whether comments were included.
type IssueKey = (String, u64, bool);

/// Process-wide issue rendering cache.
static CACHE: LazyLock<Mutex<HashMap<IssueKey, CachedIssue>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns a cached rendering when it is younger than the configured TTL.
fn cache_get(settings: &GithubSettings, number: u64, include_comments: bool) -> Option<String> {
    let key = (settings.api_base.clone(), number, include_comments);
    let mut cache = CACHE.lock().ok()?;
    let ttl = Duration::from_secs(settings.cache_ttl_secs);
    match cache.get(&key) {
        Some(entry) if entry.stored_at.elapsed() < ttl => Some(entry.text.clone()),
        Some(_) => {
            drop(cache.remove(&key));
            None
        }
        None => None,
    }
}

/// Stores a rendering, evicting expired then oldest entries at capacity.
fn cache_put(settings: &GithubSettings, number: u64, include_comments: bool, text: String) {
    let Ok(mut cache) = CACHE.lock() else {
        return;
    };
    let ttl = Duration::from_secs(settings.cache_ttl_secs);
    if cache.len() >= CACHE_ENTRIES {
        cache.retain(|_, entry| entry.stored_at.elapsed() < ttl);
        while cache.len() >= CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, entry)| entry.stored_at)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    drop(cache.remove(&key));
                }
                None => break,
            }
        }
    }
    drop(cache.insert(
        (settings.api_base.clone(), number, include_comments),
        CachedIssue {
            stored_at: time::Instant::now(),
            text,
        },
    ));
}

/// Drops cached renderings for one issue after a write changes its state.
fn cache_clear(settings: &GithubSettings, number: u64) {
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|key, _| !(key.0 == settings.api_base && key.1 == number));
    }
}

/// One GitHub API call with a path built only from operator config and typed ids.
///
/// # Errors
///
/// Returns an error when the base URL is invalid, the request fails or times
/// out, or GitHub answers with a non-success status.
pub(crate) async fn fetch(
    settings: &GithubSettings,
    token: Option<&str>,
    method: reqwest::Method,
    path: &str,
    query: &[(&str, String)],
    payload: Option<&Value>,
) -> Result<Value, String> {
    let base = settings.api_base.trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}{path}"))
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| "github.api_base настроен неверно".to_owned())?;
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query {
            let _: &mut Serializer<'_, UrlQuery<'_>> = pairs.append_pair(key, value);
        }
    }
    let mut request = client()?
        .request(method, url)
        .header(ACCEPT_HEADER, ACCEPT)
        .header(USER_AGENT, "maksut");
    if let Some(bearer) = token {
        request = request.bearer_auth(bearer);
    }
    if let Some(json_body) = payload {
        request = request.json(json_body);
    }
    let response = time::timeout(Duration::from_secs(settings.timeout_secs), request.send())
        .await
        .map_err(|err| {
            internal_reason(err, "github request timed out", "GitHub не ответил вовремя")
        })?
        .map_err(|err| internal_reason(err, "github request failed", "GitHub недоступен"))?;
    let status = response.status().as_u16();
    let body = read_body(response, settings.max_response_bytes).await?;
    match status {
        200..=299 => serde_json::from_slice(&body).map_err(|err| {
            internal_reason(
                err,
                "github response parse failed",
                "GitHub вернул неожиданный ответ",
            )
        }),
        404 => Err("не найдено: проверь номер issue или PR".to_owned()),
        401 | 403 => Err(format!(
            "GitHub API отказал (HTTP {status}): проверь GITHUB_TOKEN и лимит запросов"
        )),
        422 => Err("GitHub отклонил запрос (HTTP 422)".to_owned()),
        _ => Err(format!("GitHub API ответил HTTP {status}")),
    }
}

/// Reads a response body, refusing a length above `limit`.
///
/// # Errors
///
/// Returns an error when the declared or streamed body exceeds `limit` or the
/// network fails.
async fn read_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let max_bytes = u64::try_from(limit).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes)
    {
        return Err("ответ GitHub слишком большой".to_owned());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| internal_reason(err, "github body read failed", "GitHub недоступен"))?
    {
        if body.len().saturating_add(chunk.len()) > limit {
            return Err("ответ GitHub слишком большой".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Reports whether `number` is in the accepted issue/PR range.
pub(crate) fn valid_number(number: u64) -> bool {
    (1..=MAX_NUMBER).contains(&number)
}

/// Renders an issue or PR, optionally with its newest comments.
pub(crate) async fn issue(
    settings: &GithubSettings,
    token: Option<&str>,
    number: u64,
    include_comments: bool,
    progress: Option<&TurnProgress>,
) -> String {
    if !valid_number(number) {
        return "укажи номер issue или PR".to_owned();
    }
    if let Some(cached) = cache_get(settings, number, include_comments) {
        return cached;
    }
    if let Some(writer) = progress {
        writer
            .begin(&format!("🐙 Открываю issue/PR #{number}"))
            .await;
    }
    let issue_path = format!("/repos/{}/issues/{number}", settings.repo);
    let issue = match fetch(
        settings,
        token,
        reqwest::Method::GET,
        &issue_path,
        &[],
        None,
    )
    .await
    {
        Ok(value) => value,
        Err(reason) => return reason,
    };
    let pull = if issue.get("pull_request").is_some() {
        let pull_path = format!("/repos/{}/pulls/{number}", settings.repo);
        fetch(settings, token, reqwest::Method::GET, &pull_path, &[], None)
            .await
            .ok()
    } else {
        None
    };
    let (comments, note) = if include_comments {
        if let Some(writer) = progress {
            writer
                .show(&format!("💬 Читаю комментарии #{number}"))
                .await;
        }
        // The per-issue comments endpoint has no `sort`/`direction` and returns
        // ascending ids, so the newest page must be addressed explicitly.
        let total = issue
            .get("comments")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let last_page = total.div_ceil(MAX_COMMENTS).max(1);
        let comments_path = format!("/repos/{}/issues/{number}/comments", settings.repo);
        let query = [
            ("per_page", MAX_COMMENTS.to_string()),
            ("page", last_page.to_string()),
        ];
        match fetch(
            settings,
            token,
            reqwest::Method::GET,
            &comments_path,
            &query,
            None,
        )
        .await
        {
            Ok(Value::Array(items)) => (items, String::new()),
            Ok(_) => (Vec::new(), " (неожиданный ответ API)".to_owned()),
            Err(reason) => (Vec::new(), format!(" (недоступны: {reason})")),
        }
    } else {
        (Vec::new(), String::new())
    };
    let text = truncate_chars(
        &github_render::issue(&issue, pull.as_ref(), &comments, &note),
        OUTPUT_CHARS,
    )
    .0;
    cache_put(settings, number, include_comments, text.clone());
    text
}

/// Filters accepted by a repository-scoped search.
pub(crate) struct SearchFilters<'filter> {
    /// Include this state when it is `open` or `closed`.
    pub state: &'filter str,
    /// Label to require.
    pub label: &'filter str,
    /// Search kind: issue, PR, or commit.
    pub kind: &'filter str,
    /// Maximum number of results to render.
    pub limit: usize,
}

/// Cheap pre-checks shared with the dispatcher, so a refused search never
/// spends one of the per-reply allowances.
///
/// # Errors
///
/// Returns an error when the query or label is too long, contains a control
/// character, or carries a repository-widening qualifier.
pub(crate) fn validate_search(query: &str, label: &str) -> Result<(), String> {
    let trimmed_query = query.trim();
    if trimmed_query.chars().count() > MAX_QUERY_CHARS {
        return Err(format!("слишком длинный запрос (макс {MAX_QUERY_CHARS})"));
    }
    // `repo:`/`org:`/`user:` repeat as a union in GitHub search, so a query
    // could widen the search past the configured repository.
    let lowered = trimmed_query.to_ascii_lowercase();
    if REPO_QUALIFIERS
        .iter()
        .any(|marker| lowered.contains(marker))
    {
        return Err("репозиторий фиксирован: убери repo:, org: и user: из запроса".to_owned());
    }
    let trimmed_label = label.trim();
    if trimmed_label.chars().count() > MAX_LABEL_CHARS
        || trimmed_label.chars().any(char::is_control)
    {
        return Err("недопустимая метка".to_owned());
    }
    Ok(())
}

/// Renders repository-scoped search results for issues, PRs, or commits.
pub(crate) async fn search(
    settings: &GithubSettings,
    token: Option<&str>,
    query: &str,
    filters: SearchFilters<'_>,
    progress: Option<&TurnProgress>,
) -> String {
    if let Err(reason) = validate_search(query, filters.label) {
        return reason;
    }
    let trimmed_query = query.trim();
    let label = filters.label.trim();
    let limit = filters.limit.clamp(1, 10);
    let commits = matches!(filters.kind, "commit" | "commits");
    if let Some(writer) = progress {
        let verb = if commits {
            "🐙 Ищу коммиты"
        } else {
            "🐙 Ищу issue и PR"
        };
        writer
            .begin(&format!(
                "{verb}{}",
                tool_progress::query_suffix(trimmed_query)
            ))
            .await;
    }
    if commits {
        let per_page = if trimmed_query.is_empty() || trimmed_query == "*" {
            limit
        } else {
            30
        };
        let path = format!("/repos/{}/commits", settings.repo);
        let params = [("per_page", per_page.to_string())];
        let value = match fetch(settings, token, reqwest::Method::GET, &path, &params, None).await {
            Ok(value) => value,
            Err(reason) => return reason,
        };
        if let Some(writer) = progress {
            writer.show("📚 Обрабатываю результаты GitHub").await;
        }
        return github_render::commits(&value, trimmed_query, limit, &settings.repo);
    }
    let mut qualified = if trimmed_query.is_empty() || trimmed_query == "*" {
        format!("repo:{}", settings.repo)
    } else {
        format!("{trimmed_query} repo:{}", settings.repo)
    };
    if matches!(filters.state, "open" | "closed") {
        qualified.push_str(" state:");
        qualified.push_str(filters.state);
    }
    if !label.is_empty() {
        let quoted = label.replace('"', "");
        qualified.push_str(" label:\"");
        qualified.push_str(&quoted);
        qualified.push('"');
    }
    match filters.kind {
        "issue" => qualified.push_str(" is:issue"),
        "pr" => qualified.push_str(" is:pr"),
        _ => {}
    }
    let params = [
        ("q", qualified),
        ("per_page", limit.to_string()),
        ("sort", "created".to_owned()),
        ("order", "desc".to_owned()),
    ];
    let value = match fetch(
        settings,
        token,
        reqwest::Method::GET,
        "/search/issues",
        &params,
        None,
    )
    .await
    {
        Ok(value) => value,
        Err(reason) => return reason,
    };
    if let Some(writer) = progress {
        writer.show("📚 Обрабатываю результаты GitHub").await;
    }
    github_render::search(&value, limit, &settings.repo)
}

/// Validates a comment before it can spend the single per-reply allowance.
///
/// # Errors
///
/// Returns an error when the body is empty or too long, looks like a
/// credential, or no token is configured.
pub(crate) fn validate_comment<'body>(
    token: Option<&str>,
    body: &'body str,
) -> Result<&'body str, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("пустой комментарий не отправляю".to_owned());
    }
    if trimmed.chars().count() > MAX_COMMENT_CHARS {
        return Err(format!(
            "комментарий длиннее {MAX_COMMENT_CHARS} символов, сократи"
        ));
    }
    if memory_credential::credential_like(trimmed) {
        return Err("не отправляю: в тексте похоже на секрет или токен".to_owned());
    }
    if token.is_none() {
        return Err("GITHUB_TOKEN не настроен: писать комментарии нельзя".to_owned());
    }
    Ok(trimmed)
}

/// Posts a comment and returns a user-facing delivery result.
pub(crate) async fn comment(
    settings: &GithubSettings,
    token: Option<&str>,
    number: u64,
    body: &str,
    progress: Option<&TurnProgress>,
) -> String {
    if !valid_number(number) {
        return "укажи номер issue или PR".to_owned();
    }
    let message = match validate_comment(token, body) {
        Ok(validated) => validated,
        Err(reason) => return reason,
    };
    let Some(auth) = token else {
        return "GITHUB_TOKEN не настроен: писать комментарии нельзя".to_owned();
    };
    if let Some(writer) = progress {
        writer
            .begin(&format!("✍️ Публикую комментарий в #{number}"))
            .await;
    }
    let path = format!("/repos/{}/issues/{number}/comments", settings.repo);
    let payload = json!({"body": message});
    match fetch(
        settings,
        Some(auth),
        reqwest::Method::POST,
        &path,
        &[],
        Some(&payload),
    )
    .await
    {
        Ok(value) => {
            cache_clear(settings, number);
            value
                .get("html_url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("https://github.com/"))
                .map_or_else(
                    || "комментарий отправлен".to_owned(),
                    |url| format!("комментарий отправлен: {url}"),
                )
        }
        Err(reason) => reason,
    }
}
