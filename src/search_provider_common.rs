use crate::prelude::{config, time};
use crate::retry::{AttemptCtx, AttemptFailure, Category};
use crate::retryable;
use crate::search::{SearchClient, SearchFailure};

/// `DuckDuckGo` `df` token for a provider-neutral recency keyword.
pub(crate) fn recency_ddg(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("d"),
        "week" | "w" => Some("w"),
        "month" | "m" => Some("m"),
        "year" | "y" => Some("y"),
        _ => None,
    }
}

/// Google/Brave `tbs` value for the same recency keyword.
pub(crate) fn recency_tbs(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("qdr:d"),
        "week" | "w" => Some("qdr:w"),
        "month" | "m" => Some("qdr:m"),
        "year" | "y" => Some("qdr:y"),
        _ => None,
    }
}

/// Tavily `time_range` value for the same recency keyword.
pub(crate) fn recency_tavily(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("day"),
        "week" | "w" => Some("week"),
        "month" | "m" => Some("month"),
        "year" | "y" => Some("year"),
        _ => None,
    }
}

/// Sends one bounded search request, retrying transient statuses and transport
/// failures until the plan budget or the deadline runs out.
#[retryable(plan = Search, at_least_once)]
pub(crate) async fn search_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    build: &(dyn Fn() -> reqwest::RequestBuilder + Sync),
) -> Result<reqwest::Response, AttemptFailure<SearchFailure>> {
    let policy = &config().retry.search;
    match build().send().await {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let failure = SearchFailure::Unavailable;
            // 429 is the engine's cooldown signal: the last attempt returns the
            // response so the caller can note the cooldown; earlier attempts
            // still retry a transient status within the plan budget.
            if policy.retry_statuses.contains(&status.as_u16())
                && ctx.attempt.saturating_add(1) < policy.attempts
                && time::Instant::now()
                    .checked_add(policy.delay(ctx.attempt))
                    .is_some_and(|retry_at| retry_at < deadline)
            {
                Err(AttemptFailure::retry(failure, "status"))
            } else {
                Ok(response)
            }
        }
        Err(error) => {
            let failure = SearchClient::map_error(&error);
            if policy.retry_transport {
                Err(AttemptFailure::retry(failure, "transport"))
            } else {
                Err(AttemptFailure::stop(failure, "transport"))
            }
        }
    }
}
