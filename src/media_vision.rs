use crate::*;
use core::sync::atomic::{AtomicBool, Ordering};
use serde_json::json;
use std::sync::LazyLock;

/// Set after a non-local endpoint answers 400, 401, 403 or 404, so [`enabled`]
/// stops retrying.
static VISION_AUTH_FAILED: AtomicBool = AtomicBool::new(false);
/// Shared client, so every vision call reuses one connection pool.
static VISION_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let cfg = config();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(cfg.telegram.connect_timeout_secs))
        .timeout(Duration::from_secs(cfg.garage.timeout_secs.max(1)))
        .pool_idle_timeout(Duration::from_secs(cfg.telegram.pool_idle_timeout_secs))
        .tcp_keepalive(Duration::from_secs(cfg.telegram.tcp_keepalive_secs))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

/// Whether the vision endpoint is configured and auth has not been rejected.
pub(crate) fn enabled() -> bool {
    !config().garage.describe_model.trim().is_empty() && !VISION_AUTH_FAILED.load(Ordering::Relaxed)
}

/// Sends one image and prompt to the vision endpoint and returns the trimmed
/// reply with usage.
///
/// Descriptions and on-demand transcriptions share the request shape but keep
/// their own prompt and output cap, so the cap is left to the caller.
pub(crate) async fn vision_request(
    prompt: &str,
    bytes: &[u8],
    content_type: &str,
    api_key: &str,
    base_url: &Url,
    max_tokens: u32,
) -> Option<(String, Option<Usage>)> {
    let settings = &config().garage;
    let model = settings.describe_model.trim();
    if model.is_empty() || bytes.is_empty() {
        return None;
    }
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("image/jpeg")
        .trim();
    let image_mime = if mime.starts_with("image/") {
        mime
    } else {
        "image/jpeg"
    };
    let mut endpoint = base_url.clone();
    endpoint.set_path(&format!(
        "{}/chat/completions",
        endpoint.path().trim_end_matches('/')
    ));
    let mut body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": [{
                "type": "image_url",
                "image_url": {"url": ""}
            }]}
        ],
        "max_tokens": max_tokens,
        "temperature": 0_u32,
        "reasoning_effort": "none"
    });
    *body.pointer_mut("/messages/1/content/0/image_url/url")? =
        Value::String(format!("data:{image_mime};base64,{}", base64_encode(bytes)));
    let timeout = Duration::from_secs(settings.timeout_secs.max(1));
    let request = VISION_CLIENT
        .post(endpoint)
        .bearer_auth(api_key)
        .header("content-type", "application/json")
        .timeout(timeout)
        .body(body.to_string());
    let response = time::timeout(timeout, request.send()).await.ok()?.ok()?;
    let code = response.status().as_u16();
    if !response.status().is_success() {
        let local = base_url
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]"));
        if matches!(code, 400 | 401 | 403 | 404) && !local {
            VISION_AUTH_FAILED.store(true, Ordering::Relaxed);
        }
        tracing::warn!(status = code, "chat media vision HTTP error");
        return None;
    }
    let max_resp = config().llm.max_response_bytes.max(1024);
    let mut buf = Vec::new();
    let mut resp = response;
    while let Some(chunk) = time::timeout(timeout, resp.chunk()).await.ok()?.ok()? {
        if buf.len().saturating_add(chunk.len()) > max_resp {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&buf).ok()?;
    let usage = Usage::from_response(&value);
    let raw = voice::transcript_from_response(&value)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some((trimmed.to_owned(), usage))
}
