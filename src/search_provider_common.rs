use crate::prelude::*;
use crate::retry::{AttemptCtx, AttemptFailure, Category};
use crate::retryable;
use crate::search::{SearchClient, SearchFailure};

pub(crate) fn recency_ddg(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("d"),
        "week" | "w" => Some("w"),
        "month" | "m" => Some("m"),
        "year" | "y" => Some("y"),
        _ => None,
    }
}

pub(crate) fn recency_tbs(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("qdr:d"),
        "week" | "w" => Some("qdr:w"),
        "month" | "m" => Some("qdr:m"),
        "year" | "y" => Some("qdr:y"),
        _ => None,
    }
}

pub(crate) fn recency_tavily(recency: &str) -> Option<&'static str> {
    match recency.trim().to_ascii_lowercase().as_str() {
        "day" | "d" => Some("day"),
        "week" | "w" => Some("week"),
        "month" | "m" => Some("month"),
        "year" | "y" => Some("year"),
        _ => None,
    }
}

#[retryable(plan = Search, at_least_once)]
pub(crate) async fn search_once(
    ctx: AttemptCtx,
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
                && ctx.attempt + 1 < policy.attempts
                && time::Instant::now() + policy.delay(ctx.attempt) < deadline
            {
                Err(AttemptFailure::retry(failure, "status"))
            } else {
                Ok(response)
            }
        }
        Err(error) => {
            let failure = SearchClient::map_error(error);
            if policy.retry_transport {
                Err(AttemptFailure::retry(failure, "transport"))
            } else {
                Err(AttemptFailure::stop(failure, "transport"))
            }
        }
    }
}
