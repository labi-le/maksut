//! Single-shot streaming selector completion client.

use crate::chat_search_selector_policy::SelectorMessage;
use crate::*;
use serde::Serialize;
use std::sync::LazyLock;

/// Selector completion token cap.
pub(crate) const SELECTOR_MAX_TOKENS: u32 = 1200;
/// Selector response byte cap.
pub(crate) const SELECTOR_RESPONSE_MAX_BYTES: usize = 0x0010_0000;

/// Shared selector HTTP client with redirects disabled.
static SELECTOR_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .unwrap_or_default()
});

/// Request body for one selector completion.
#[derive(Serialize)]
struct SelectorRequestBody<'body> {
    /// Selector model name.
    model: &'body str,
    /// System and user messages.
    messages: &'body [SelectorMessage],
    /// Completion token cap.
    max_tokens: u32,
    /// Sampling temperature.
    temperature: u32,
    /// Disabled reasoning effort.
    reasoning_effort: &'body str,
}

/// One parsed selector completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectorReply {
    /// Assistant content string.
    pub content: String,
    /// Provider finish reason, when present.
    pub finish_reason: Option<String>,
}

/// Client error carrying any usage parsed before the shape check failed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectorClientError {
    /// Static error reason.
    pub reason: &'static str,
    /// Provider usage, when the response body was parsed.
    pub usage: Option<Usage>,
}

/// Completion result and usage for one selector attempt.
#[derive(Clone, Debug)]
pub(crate) struct SelectorAttempt {
    /// Parsed reply or static failure.
    pub reply: Result<SelectorReply, &'static str>,
    /// Provider usage, when reported.
    pub usage: Option<Usage>,
}

/// Builds the chat-completions endpoint URL.
fn endpoint(chat: &ChatConfig) -> Url {
    let mut url = chat.base_url.clone();
    url.set_path(&format!(
        "{}/chat/completions",
        url.path().trim_end_matches('/')
    ));
    url
}

/// Builds a terminal attempt failure.
const fn stop(reason: &'static str, usage: Option<Usage>) -> AttemptFailure<SelectorClientError> {
    AttemptFailure::stop(SelectorClientError { reason, usage }, reason)
}

/// Runs exactly one streaming selector completion under the local deadline.
pub(crate) async fn complete(
    chat: &ChatConfig,
    messages: &[SelectorMessage],
    deadline: time::Instant,
) -> SelectorAttempt {
    match selector_once(deadline, chat, messages).await {
        Ok(attempt) => attempt,
        Err(failure) => SelectorAttempt {
            reply: Err(failure.error.reason),
            usage: failure.error.usage,
        },
    }
}

#[retryable(plan = Selector, at_most_once)]
async fn selector_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    chat: &ChatConfig,
    messages: &[SelectorMessage],
) -> Result<SelectorAttempt, AttemptFailure<SelectorClientError>> {
    let model = config().memory.selector_model.trim().to_owned();
    if model.is_empty() {
        return Err(stop("selector_model_empty", None));
    }
    let remaining = ctx
        .deadline
        .min(deadline)
        .saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(stop("selector_timeout", None));
    }
    let body = SelectorRequestBody {
        model: &model,
        messages,
        max_tokens: SELECTOR_MAX_TOKENS,
        temperature: 0,
        reasoning_effort: "none",
    };
    let body_text = serde_json::to_string(&body).map_err(|_error| stop("selector_body", None))?;
    let request = SELECTOR_HTTP
        .post(endpoint(chat))
        .bearer_auth(&chat.api_key)
        .header("content-type", "application/json")
        .timeout(remaining)
        .body(body_text);
    let mut response = match time::timeout(remaining, request.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(_error)) => return Err(stop("selector_transport", None)),
        Err(_error) => return Err(stop("selector_timeout", None)),
    };
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Err(stop("selector_redirect_refused", None));
    }
    if !(200..300).contains(&status) {
        return Err(stop("selector_http_error", None));
    }
    let mut bytes = Vec::new();
    loop {
        let left = ctx
            .deadline
            .min(deadline)
            .saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            return Err(stop("selector_timeout", None));
        }
        let next = match time::timeout(left, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(_error)) => return Err(stop("selector_transport", None)),
            Err(_error) => return Err(stop("selector_timeout", None)),
        };
        if bytes.len().saturating_add(next.len()) > SELECTOR_RESPONSE_MAX_BYTES {
            return Err(stop("selector_response_too_large", None));
        }
        bytes.extend_from_slice(&next);
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Err(stop("selector_invalid_json", None));
    };
    let usage = Usage::from_response(&value);
    if !value.is_object() {
        return Err(stop("selector_malformed_response", usage));
    }
    let Some(choices) = value.get("choices").and_then(Value::as_array) else {
        return Err(stop("selector_malformed_response", usage));
    };
    let Some(choice) = choices.first() else {
        return Err(stop("selector_malformed_response", usage));
    };
    let Some(message) = choice.get("message").and_then(Value::as_object) else {
        return Err(stop("selector_malformed_response", usage));
    };
    let Some(content) = message.get("content").and_then(Value::as_str) else {
        return Err(stop("selector_malformed_response", usage));
    };
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(SelectorAttempt {
        reply: Ok(SelectorReply {
            content: content.to_owned(),
            finish_reason,
        }),
        usage,
    })
}
