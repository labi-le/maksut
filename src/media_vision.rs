use crate::retryable;
use crate::*;
use bytes::Bytes;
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
    let payload = Bytes::from(body.to_string());
    let timeout = Duration::from_secs(settings.timeout_secs.max(1));
    let attempts = config().retry.llm.attempts;
    let now = time::Instant::now();
    let deadline = now
        .checked_add(
            Duration::from_secs(config().llm.request_timeout_secs).saturating_mul(attempts),
        )
        .unwrap_or(now);
    let max_resp = config().llm.max_response_bytes.max(1024);
    let (text, usage) = vision_once(deadline, &endpoint, api_key, &payload, timeout, max_resp)
        .await
        .ok()?;
    Some((text, usage))
}

#[retryable(plan = Llm, at_least_once)]
async fn vision_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    endpoint: &Url,
    api_key: &str,
    body: &Bytes,
    timeout: Duration,
    max_resp: usize,
) -> Result<(String, Option<Usage>), AttemptFailure<&'static str>> {
    let policy = &config().retry.llm;
    let outer_deadline = ctx.deadline.min(deadline);
    let remaining = outer_deadline.saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop("vision timeout", "deadline"));
    }
    let attempt_timeout = remaining.min(timeout);
    let attempt_deadline = time::Instant::now()
        .checked_add(attempt_timeout)
        .unwrap_or(outer_deadline);
    let request = VISION_CLIENT
        .post(endpoint.clone())
        .bearer_auth(api_key)
        .header("content-type", "application/json")
        .timeout(attempt_timeout)
        .body(reqwest::Body::from(body.clone()));
    let response = match time::timeout(attempt_timeout, request.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            return Err(if policy.retry_transport {
                AttemptFailure::retry("vision transport", "transport")
            } else {
                AttemptFailure::stop("vision transport", "transport")
            });
        }
        Err(_) => {
            return Err(if policy.retry_transport {
                AttemptFailure::retry("vision timeout", "timeout")
            } else {
                AttemptFailure::stop("vision timeout", "timeout")
            });
        }
    };
    let code = response.status().as_u16();
    if !response.status().is_success() {
        let local = endpoint
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]"));
        let auth = matches!(code, 400 | 401 | 403 | 404);
        if auth && !local {
            VISION_AUTH_FAILED.store(true, Ordering::Relaxed);
        }
        tracing::warn!(status = code, "chat media vision HTTP error");
        return Err(if auth {
            AttemptFailure::stop("vision auth", "auth")
        } else if policy.retry_statuses.contains(&code) {
            AttemptFailure::retry("vision status", "status")
        } else {
            AttemptFailure::stop("vision status", "status")
        });
    }
    let mut buf = Vec::new();
    let mut resp = response;
    loop {
        let left = attempt_deadline.saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            return Err(if policy.retry_transport {
                AttemptFailure::retry("vision timeout", "body")
            } else {
                AttemptFailure::stop("vision timeout", "body")
            });
        }
        match time::timeout(left, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if buf.len().saturating_add(chunk.len()) > max_resp {
                    return Err(AttemptFailure::stop(
                        "vision response too large",
                        "too_large",
                    ));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) => {
                return Err(if policy.retry_transport {
                    AttemptFailure::retry("vision transport", "body")
                } else {
                    AttemptFailure::stop("vision transport", "body")
                });
            }
            Err(_) => {
                return Err(if policy.retry_transport {
                    AttemptFailure::retry("vision timeout", "body")
                } else {
                    AttemptFailure::stop("vision timeout", "body")
                });
            }
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(&buf) else {
        return Err(AttemptFailure::stop("vision parse", "parse"));
    };
    let usage = Usage::from_response(&value);
    let raw = voice::transcript_from_response(&value)
        .ok_or(AttemptFailure::stop("vision reply", "reply"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AttemptFailure::stop("vision empty reply", "empty"));
    }
    Ok((trimmed.to_owned(), usage))
}
