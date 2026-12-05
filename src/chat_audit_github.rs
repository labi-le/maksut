//! GitHub lookup used before a chat-audit finding reaches the queue.
//!
//! A fingerprint that already has a `self-audit` issue is not filed again. New
//! artifacts are appended as a comment; a failure closed as completed is
//! reopened because the same failure came back.

use crate::chat_audit_render::comment_chunks;
use crate::github_tools::fetch;
use crate::improve_store::truncate_chars;
use crate::*;
use serde_json::json;

/// Label that marks bot-created audit issues.
pub(crate) const LABEL: &str = "self-audit";
/// Comments read per duplicate check page.
const COMMENTS_PER_PAGE: u64 = 20;
/// Maximum characters read across all issue comments for one lookup.
const MAX_COMMENT_CHARS: usize = 100_000;
/// Maximum comment pages read for one lookup.
const MAX_COMMENT_PAGES: u64 = 50;

/// Result of looking one fingerprint up on GitHub.
#[derive(Debug)]
pub(crate) enum Lookup {
    /// No issue with this fingerprint exists.
    NotFound,
    /// The issue exists and nothing new was observed.
    Unchanged(u64),
    /// The issue exists and received a comment with new artifacts.
    Updated(u64),
}

/// Looks `fingerprint` up and appends only artifacts the issue lacks.
///
/// # Errors
///
/// Returns a secret-free reason when the token is missing or an API call fails;
/// the caller then queues the finding and leaves deduplication to the
/// orchestrator's defensive check.
pub(crate) async fn lookup(
    settings: &GithubSettings,
    token: Option<&str>,
    fingerprint: &str,
    artifacts: &[String],
    date: &str,
) -> Result<Lookup, String> {
    let Some(auth) = token else {
        return Err("GITHUB_TOKEN не настроен".to_owned());
    };
    let Some(found) = find_issue(settings, auth, fingerprint).await? else {
        return Ok(Lookup::NotFound);
    };
    let number = found;
    let path = format!("/repos/{}/issues/{number}", settings.repo);
    let issue = fetch(settings, Some(auth), reqwest::Method::GET, &path, &[], None).await?;
    let mut corpus = String::new();
    for field in ["title", "body"] {
        if let Some(text) = issue.get(field).and_then(Value::as_str) {
            corpus.push_str(text);
            corpus.push('\n');
        }
    }
    if !corpus.contains(fingerprint) {
        return Ok(Lookup::NotFound);
    }
    let total = issue
        .get("comments")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let comments_path = format!("/repos/{}/issues/{number}/comments", settings.repo);
    read_comments(settings, auth, &comments_path, total, &mut corpus).await;
    let normalized_corpus = normalize(&corpus);
    let fresh: Vec<String> = artifacts
        .iter()
        .map(|artifact| artifact.trim().to_owned())
        .filter(|artifact| !artifact.is_empty())
        .filter(|artifact| !contains_artifact(&normalized_corpus, &normalize(artifact)))
        .collect();
    if fresh.is_empty() {
        return Ok(Lookup::Unchanged(number));
    }
    reopen_if_completed(settings, auth, &path, &issue).await;
    for chunk in comment_chunks(date, &fresh) {
        let payload = json!({"body": chunk});
        let _posted = fetch(
            settings,
            Some(auth),
            reqwest::Method::POST,
            &comments_path,
            &[],
            Some(&payload),
        )
        .await?;
    }
    Ok(Lookup::Updated(number))
}

/// Finds the issue number carrying `fingerprint`, preferring issues over PRs.
///
/// # Errors
///
/// Returns the GitHub API failure.
async fn find_issue(
    settings: &GithubSettings,
    token: &str,
    fingerprint: &str,
) -> Result<Option<u64>, String> {
    let query = format!("{fingerprint} in:body label:{LABEL} repo:{}", settings.repo);
    let params = [("q", query), ("per_page", "10".to_owned())];
    let value = fetch(
        settings,
        Some(token),
        reqwest::Method::GET,
        "/search/issues",
        &params,
        None,
    )
    .await?;
    Ok(value
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find_map(|item| {
                let number = item.get("number").and_then(Value::as_u64)?;
                if item.get("pull_request").is_some() {
                    return None;
                }
                Some(number)
            })
        }))
}

/// Reopens an issue closed as completed; `not_planned` stays closed.
async fn reopen_if_completed(settings: &GithubSettings, token: &str, path: &str, issue: &Value) {
    let state = issue.get("state").and_then(Value::as_str).unwrap_or("");
    let state_reason = issue
        .get("state_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    if state != "closed" || state_reason != "completed" {
        return;
    }
    let payload = json!({"state": "open"});
    if let Err(failure) = fetch(
        settings,
        Some(token),
        reqwest::Method::PATCH,
        path,
        &[],
        Some(&payload),
    )
    .await
    {
        tracing::warn!(%failure, "chat audit reopen failed");
    }
}

/// Appends bounded comment bodies from every page to `corpus`.
async fn read_comments(
    settings: &GithubSettings,
    token: &str,
    comments_path: &str,
    total: u64,
    corpus: &mut String,
) {
    let pages = total
        .div_ceil(COMMENTS_PER_PAGE)
        .clamp(1, MAX_COMMENT_PAGES);
    let mut chars = corpus.chars().count();
    // Newest pages first: the audit appends artifacts to fresh comments, and
    // the character cap must never hide those behind an old discussion.
    for page in (1..=pages).rev() {
        if chars >= MAX_COMMENT_CHARS {
            break;
        }
        let query = [
            ("per_page", COMMENTS_PER_PAGE.to_string()),
            ("page", page.to_string()),
        ];
        let Ok(Value::Array(comments)) = fetch(
            settings,
            Some(token),
            reqwest::Method::GET,
            comments_path,
            &query,
            None,
        )
        .await
        else {
            continue;
        };
        let count = u64::try_from(comments.len()).unwrap_or(u64::MAX);
        for comment in comments {
            let Some(body) = comment.get("body").and_then(Value::as_str) else {
                continue;
            };
            let budget = MAX_COMMENT_CHARS.saturating_sub(chars);
            if budget == 0 {
                break;
            }
            let text = truncate_chars(body, budget);
            chars = chars.saturating_add(text.chars().count()).saturating_add(1);
            corpus.push_str(&text);
            corpus.push('\n');
        }
        if count < COMMENTS_PER_PAGE {
            break;
        }
    }
}

/// Reports whether `artifact` occurs as a whole token sequence.
///
/// A plain substring search would treat `x1` as already known when the issue
/// only contains `x10`, so both ends must sit on a non-alphanumeric boundary.
fn contains_artifact(corpus: &str, artifact: &str) -> bool {
    let mut rest = corpus;
    while let Some(index) = rest.find(artifact) {
        let start_ok = rest
            .get(..index)
            .and_then(|prefix| prefix.chars().next_back())
            .is_none_or(|ch| !ch.is_alphanumeric());
        let tail = rest
            .get(index.saturating_add(artifact.len())..)
            .unwrap_or_default();
        if start_ok && tail.chars().next().is_none_or(|ch| !ch.is_alphanumeric()) {
            return true;
        }
        rest = tail;
    }
    false
}

/// Lowercases text and collapses whitespace for artifact comparison.
fn normalize(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}
