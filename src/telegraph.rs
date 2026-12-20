//! Publishes long-form or explicitly requested article replies to `telegra.ph`.

use crate::addressing::{BOT_NAME_FORMS, strip_name, trim_name_edges};
use crate::chat_text::{fence_open_ticks, is_fence_close, shorten};
use crate::memory_credential::credential_like;
use crate::permitted_ipv4;
use crate::prelude::*;
use crate::{telegraph_fallback, telegraph_finished, telegraph_start};
use core::mem::take;
use serde_json::json;
use std::sync::LazyLock;
use tokio::sync::Mutex;

/// Telegraph API host.
const TELEGRAPH_HOST: &str = "api.telegra.ph";
/// Cap on the serialized article body.
const TELEGRAPH_MAX_NODES_BYTES: usize = 60 * 1024;
/// Cap on one API response body.
const TELEGRAPH_MAX_RESPONSE_BYTES: usize = 16 * 1024;
/// Characters of the article shown in the chat preview.
const TELEGRAPH_PREVIEW_CHARS: usize = 500;

/// Cached Telegraph account token, created on first publish.
static TELEGRAPH_TOKEN: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

/// Removes Backslash escapes from markdown punctuation.
fn unescape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && next.is_ascii_punctuation()
        {
            out.push(next);
            let _: Option<char> = chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

/// Drops emphasis markers from a line.
fn strip_marks(text: &str) -> String {
    unescape_markdown(text).replace("**", "").replace("__", "")
}

/// Splits a markdown heading line into its level and plain text.
fn heading_line(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim();
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    let rest = trimmed.trim_start_matches('#').trim_start();
    ((1..=6).contains(&hashes) && !rest.is_empty()).then(|| (hashes, strip_marks(rest)))
}

/// Returns the text of a whole-line `**bold**` heading.
fn bold_heading(line: &str) -> Option<String> {
    let inner = line.trim().strip_prefix("**")?.strip_suffix("**")?;
    (!inner.contains("**") && !inner.trim().is_empty()).then(|| unescape_markdown(inner.trim()))
}

/// Strips heading syntax and emphasis from a line.
fn plain_line(line: &str) -> String {
    bold_heading(line).unwrap_or_else(|| strip_marks(line.trim_start_matches('#').trim_start()))
}
/// Lines that are prose, i.e. outside fenced code blocks, trimmed of `\r`.
fn prose_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut fence_ticks = 0_usize;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if fence_ticks > 0 {
            if is_fence_close(line, fence_ticks) {
                fence_ticks = 0;
            }
            continue;
        }
        if let Some(ticks) = fence_open_ticks(line) {
            fence_ticks = ticks;
            continue;
        }
        out.push(line);
    }
    out
}

/// Returns the text of an explicit heading line, capped at 80 characters.
fn explicit_title_line(line: &str) -> Option<String> {
    let raw = heading_line(line)
        .map(|(_, text)| text)
        .or_else(|| bold_heading(line))?;
    let title: String = raw.chars().take(80).collect();
    let trimmed_title = title.trim().to_owned();
    (!trimmed_title.is_empty()).then_some(trimmed_title)
}

/// Clean title from the user's prompt when the reply itself opens with prose
/// banter instead of an explicit `#` or `**bold**` heading.
pub(crate) fn prompt_title(prompt: &str) -> Option<String> {
    const PREFIXES: &[&str] = &[
        "напиши подробную статью про ",
        "напиши статью про ",
        "напиши статью о ",
        "напиши статью ",
        "сделай статью про ",
        "сделай статью ",
        "дай инструкцию ",
        "напиши инструкцию ",
        "расскажи подробно про ",
        "расскажи про ",
        "объясни подробно ",
        "объясни ",
        "разбери подробно ",
        "разбери ",
    ];
    let mut cleaned = prompt.trim().to_owned();
    if cleaned.is_empty() {
        return None;
    }
    for name in BOT_NAME_FORMS {
        if let (rest, true) = strip_name(&cleaned, name) {
            cleaned = rest;
        }
    }
    let mut remaining = trim_name_edges(&cleaned);
    for prefix in PREFIXES {
        if let Some(rest) = remaining
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .and_then(|_| remaining.get(prefix.len()..))
        {
            remaining = rest.trim();
            break;
        }
    }
    let plain: String = plain_line(remaining).chars().take(80).collect();
    let trimmed_title = plain.trim().to_owned();
    (trimmed_title.chars().count() >= 4 && !trimmed_title.contains("://")).then_some(trimmed_title)
}

/// First prose line of the reply when it is an explicit heading or short title;
/// falls back to `Maksut` when the opening line is conversational prose.
pub(crate) fn article_title(text: &str) -> String {
    let line = prose_lines(text)
        .into_iter()
        .find(|candidate| !candidate.trim().is_empty())
        .unwrap_or_default()
        .trim();
    if let Some(explicit) = explicit_title_line(line) {
        return explicit;
    }
    let plain = plain_line(line);
    let title = plain.trim();
    if !title.is_empty()
        && title.chars().count() <= 72
        && !title.contains("://")
        && !is_banter_opening(title)
    {
        return title.to_owned();
    }
    "Maksut".to_owned()
}

/// True when a line opens like chat banter instead of a title.
fn is_banter_opening(line: &str) -> bool {
    const OPENINGS: &[&str] = &[
        "сладкий,",
        "повелитель,",
        "император,",
        "держи ",
        "давай,",
        "слушай,",
        "смотри,",
        "короче,",
        "вот ",
        "по факту,",
        "согласен,",
    ];
    let lowered = line.to_lowercase();
    OPENINGS.iter().any(|opening| lowered.starts_with(opening))
        || lowered.contains(", сладкий")
        || lowered.contains(", повелитель")
        || lowered.ends_with('.')
}

/// Drops the title line so the published page does not repeat it above the body.
///
/// Only a prose line can be the title, so a reply that opens with fenced code
/// still loses the first text line rather than a code line.
pub(crate) fn body_after_title(text: &str, title: &str) -> String {
    let mut body = String::with_capacity(text.len());
    let mut fence_ticks = 0_usize;
    let mut first = true;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        let prose = fence_ticks == 0 && fence_open_ticks(line).is_none();
        if fence_ticks > 0 {
            if is_fence_close(line, fence_ticks) {
                fence_ticks = 0;
            }
        } else {
            fence_ticks = fence_open_ticks(line).unwrap_or(0);
        }
        if first && prose {
            if line.trim().is_empty() {
                continue;
            }
            first = false;
            let candidate: String = plain_line(line).chars().take(80).collect();
            if candidate.trim() == title {
                continue;
            }
        }
        body.push_str(line);
        body.push('\n');
    }
    body
}

/// Paragraph children: paired inline `code` spans become `code` nodes,
/// everything else is prose.
///
/// Emphasis markers and Backslash escapes are
/// removed. An odd backtick opens nothing, so it stays literal text.
fn inline_nodes(text: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut buf = String::new();
    let parts: Vec<&str> = text.split('`').collect();
    let paired = parts.len().checked_rem(2) == Some(1);
    let last = parts.len().saturating_sub(1);
    for (index, part) in parts.iter().enumerate() {
        if !paired && index == last {
            buf.push('`');
            buf.push_str(&strip_marks(part));
            continue;
        }
        if index.checked_rem(2) == Some(1) {
            if !buf.is_empty() {
                nodes.push(Value::String(take(&mut buf)));
            }
            if !part.is_empty() {
                nodes.push(json!({"tag": "code", "children": [part]}));
            }
            continue;
        }
        buf.push_str(&strip_marks(part));
    }
    if !buf.is_empty() {
        nodes.push(Value::String(buf));
    }
    if nodes.is_empty() {
        nodes.push(Value::String(String::new()));
    }
    nodes
}

/// Converts markdown-like reply text (paragraphs, headings, fenced code blocks,
/// and `источники:` lines) into Telegraph Node JSON (`p`, `h3`/`h4`, `pre`,
/// inline `code`).
pub(crate) fn markdown_to_telegraph_nodes(text: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut in_code = false;
    let mut fence_ticks = 0;
    let mut code_buf = String::new();
    let mut para_buf = String::new();
    let mut used_bytes = 0_usize;

    let flush_para = |out: &mut Vec<Value>, para: &mut String, used: &mut usize| {
        let trimmed = para.trim();
        if !trimmed.is_empty() && *used < TELEGRAPH_MAX_NODES_BYTES {
            *used = used.saturating_add(trimmed.len().saturating_add(32));
            out.push(json!({"tag": "p", "children": inline_nodes(trimmed)}));
        }
        para.clear();
    };
    let flush_code = |out: &mut Vec<Value>, code: &mut String, used: &mut usize| {
        let trimmed = code.trim_end_matches('\n');
        if !trimmed.is_empty() && *used < TELEGRAPH_MAX_NODES_BYTES {
            *used = used.saturating_add(trimmed.len().saturating_add(48));
            out.push(json!({"tag": "pre", "children": [trimmed]}));
        }
        code.clear();
    };
    let push_heading = |out: &mut Vec<Value>, tag: &str, heading: String, used: &mut usize| {
        if *used < TELEGRAPH_MAX_NODES_BYTES {
            *used = used.saturating_add(heading.len().saturating_add(32));
            out.push(json!({"tag": tag, "children": [heading]}));
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if in_code {
            if is_fence_close(line, fence_ticks) {
                flush_code(&mut nodes, &mut code_buf, &mut used_bytes);
                in_code = false;
                fence_ticks = 0;
            } else {
                if !code_buf.is_empty() {
                    code_buf.push('\n');
                }
                code_buf.push_str(line);
            }
            continue;
        }
        if let Some(ticks) = fence_open_ticks(line) {
            flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
            in_code = true;
            fence_ticks = ticks;
            continue;
        }
        if line.trim().is_empty() {
            flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
            continue;
        }
        if let Some((level, heading_text)) = heading_line(line) {
            flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
            let tag = if level <= 2 { "h3" } else { "h4" };
            push_heading(&mut nodes, tag, heading_text, &mut used_bytes);
            continue;
        }
        if let Some(heading_text) = bold_heading(line) {
            flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
            push_heading(&mut nodes, "h3", heading_text, &mut used_bytes);
            continue;
        }
        if !para_buf.is_empty() {
            para_buf.push('\n');
        }
        para_buf.push_str(line);
        if para_buf.len() >= 1500 {
            flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
        }
    }
    if in_code {
        flush_code(&mut nodes, &mut code_buf, &mut used_bytes);
    }
    flush_para(&mut nodes, &mut para_buf, &mut used_bytes);
    if nodes.is_empty() {
        nodes.push(json!({"tag": "p", "children": [shorten(text, 2000)]}));
    }
    nodes
}

/// Formats the short chat summary message pointing to the published Telegraph
/// page: the first prose line after the article title, freed of markdown
/// markers, plus the article URL.
pub(crate) fn format_telegraph_chat_message(text: &str, page_url: &str) -> String {
    let title = article_title(text);
    let preview = prose_lines(text)
        .into_iter()
        .map(|line| plain_line(line.trim()))
        .find(|line| !line.is_empty() && *line != title)
        .unwrap_or_else(|| title.clone());
    let shortened = shorten(&preview, TELEGRAPH_PREVIEW_CHARS);
    let preview_text = shortened.trim_end_matches(['.', '…']);
    format!("{preview_text}\n\nполный текст и код: {page_url}")
}

/// Validates that a URL returned by the Telegraph API is a safe `https://telegra.ph/<slug>` link.
pub(crate) fn valid_telegraph_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let ok = parsed.scheme() == "https"
        && parsed.host_str() == Some("telegra.ph")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.query().is_none()
        && parsed.path().len() > 1;
    ok.then(|| parsed.into())
}

/// Builds a client pinned to the permitted addresses of the Telegraph host.
async fn telegraph_client(base: &Url) -> Option<reqwest::Client> {
    let host = base.host_str()?;
    let port = base.port_or_known_default().unwrap_or(443);
    let timeout = Duration::from_secs(config().read_url.timeout_secs.min(10));
    let addrs: Vec<SocketAddr> = time::timeout(timeout, lookup_host((host, port)))
        .await
        .ok()?
        .ok()?
        .filter(|addr| permitted_ipv4(addr.ip()))
        .collect();
    if addrs.is_empty() {
        return None;
    }
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .https_only(true)
        .timeout(timeout)
        .resolve_to_addrs(host, &addrs)
        .build()
        .ok()
}

/// Posts JSON and returns the parsed body only when it reports `ok: true`.
async fn post_telegraph_json(client: &reqwest::Client, url: Url, body: &Value) -> Option<Value> {
    let mut response = client.post(url).json(body).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > TELEGRAPH_MAX_RESPONSE_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    (parsed.get("ok").and_then(Value::as_bool) == Some(true)).then_some(parsed)
}

/// Returns the cached account token, creating a Telegraph account once.
async fn ensure_telegraph_token(client: &reqwest::Client, base: &Url) -> Option<String> {
    let cached = TELEGRAPH_TOKEN.lock().await.clone();
    if let Some(token) = cached {
        return Some(token);
    }
    let body = json!({"short_name": "maksut", "author_name": "Maksut"});
    let resp = post_telegraph_json(client, base.join("createAccount").ok()?, &body).await?;
    let token = resp
        .pointer("/result/access_token")
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if token.is_empty() {
        return None;
    }
    *TELEGRAPH_TOKEN.lock().await = Some(token.clone());
    Some(token)
}

/// Article text leaves the process only when it carries no high-confidence
/// credential (`credential_like`).
pub(crate) fn article_is_publishable(text: &str) -> bool {
    !credential_like(text)
}

/// Page title and body nodes for one reply, the single composition point for
/// the published article: the title is the reply's first line and leaves the body.
pub(crate) fn telegraph_document(text: &str) -> (String, Vec<Value>) {
    let title = article_title(text);
    let body = body_after_title(text, &title);
    (title, markdown_to_telegraph_nodes(&body))
}

/// Publishes one reply and returns the page URL when Telegraph accepts it.
pub(crate) async fn publish_telegraph_with_prompt(
    base: &Url,
    prompt: &str,
    text: &str,
) -> Option<String> {
    let started = time::Instant::now();
    let host = base.host_str();
    if !article_is_publishable(text) {
        tracing::debug!(host, "telegraph publish skipped: credential");
        return None;
    }
    let client = telegraph_client(base).await?;
    let token = ensure_telegraph_token(&client, base).await?;
    let (mut draft_title, nodes) = telegraph_document(text);
    telegraph_start(host, text.chars().count(), nodes.len());
    if draft_title == "Maksut"
        && let Some(candidate) = prompt_title(prompt)
    {
        draft_title = candidate;
    }
    let title = draft_title.lines().next().unwrap_or("Maksut").trim();
    let final_title = if title.is_empty() { "Maksut" } else { title };
    let payload = json!({
        "access_token": token,
        "title": final_title,
        "author_name": "Maksut",
        "content": nodes,
        "return_content": false
    });
    let resp = post_telegraph_json(&client, base.join("createPage").ok()?, &payload).await?;
    let url = valid_telegraph_url(resp.pointer("/result/url").and_then(Value::as_str)?)?;
    telegraph_finished(host, started);
    Some(url)
}

/// Publishes `text` to `https://api.telegra.ph` when it is long enough.
///
/// That is `text` over `config().chat.reply_max_chars`, or `>= 200` chars on an
/// explicit `telegra.ph` request, or `>= 500` chars when `prompt` explicitly
/// asks for an article or longread. Returns the formatted chat message with
/// the link.
pub(crate) async fn maybe_publish_reply(prompt: &str, text: &str) -> Option<String> {
    if !should_publish_telegraph(prompt, text) {
        return None;
    }
    let base = Url::parse(&format!("https://{TELEGRAPH_HOST}/")).ok()?;
    let Some(page_url) = publish_telegraph_with_prompt(&base, prompt, text).await else {
        telegraph_fallback(text.chars().count());
        return None;
    };
    Some(format_telegraph_chat_message(text, &page_url))
}

/// True when the reply should be published as an article.
pub(crate) fn should_publish_telegraph(prompt: &str, text: &str) -> bool {
    let count = text.chars().count();
    let over_limit = count > config().chat.reply_max_chars;
    let direct_telegraph = explicit_telegraph_request(prompt) && count >= 200;
    let long_form = explicit_article_request(prompt) && count >= 500;
    over_limit || direct_telegraph || long_form
}

/// True when the prompt explicitly asks for Telegraph.
pub(crate) fn explicit_telegraph_request(prompt: &str) -> bool {
    let lowered = prompt.to_lowercase();
    ["телеграф", "telegra.ph", "telegraph"]
        .iter()
        .any(|keyword| lowered.contains(keyword))
}

/// True when the prompt asks for an article rather than a proposal or issue.
pub(crate) fn explicit_article_request(prompt: &str) -> bool {
    const PROP: &[&str] = &["пропоз", "хотелк", "бэклог", "ишью", "issue", "задач"];
    const ART: &[&str] = &["стать", "лонгрид", "longread"];
    let lowered = prompt.to_lowercase();
    explicit_telegraph_request(prompt)
        || (!PROP.iter().any(|keyword| lowered.contains(keyword))
            && ART.iter().any(|keyword| lowered.contains(keyword)))
}
