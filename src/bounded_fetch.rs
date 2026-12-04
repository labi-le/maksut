use crate::browser::USER_AGENT;
use crate::fetch_cooldown;
use crate::fetch_error::{FetchCategory, FetchError, client_category, retryable};
use crate::prelude::*;
use crate::read_url::{pinned_public_client, validate_url};
use crate::retry::{AttemptCtx, AttemptFailure, Category};
use crate::retryable;
use crate::user_errors::internal_reason;
use core::fmt;
use core::marker::PhantomData;
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, COOKIE, HeaderMap, LOCATION, RETRY_AFTER, USER_AGENT as HEADER_USER_AGENT,
};

/// A successful fetch: the body plus the coordinates worth logging.
pub(crate) struct Fetched {
    /// Raw response body, untrusted and never logged.
    pub body: Vec<u8>,
    /// Response media type as sent by the host, empty when absent.
    pub content_type: String,
    /// Host that served the body, never its query string.
    pub host: Option<String>,
    /// Path that served the body, never its query string.
    pub path: Option<String>,
}

/// One GET with the reader's SSRF guards.
///
/// Guards: public-IPv4 pinning, a validated URL on every redirect hop, a
/// whole-request deadline, and a hard byte cap. A session cookie is sent to the
/// original host and scheme only, so a redirect to another host cannot receive
/// the operator's tracker session. The body is untrusted and never logged.
///
/// # Errors
///
/// Returns a [`FetchError`] on an invalid URL, a transport failure, a timeout,
/// a non-success status, too many redirects, or a body over `max_bytes`.
pub(crate) async fn fetch(
    url: Url,
    accept: &'static str,
    cookie: Option<&str>,
    max_bytes: usize,
) -> Result<Fetched, FetchError> {
    let budget = Duration::from_secs(config().read_url.total_timeout_secs);
    let deadline = time::Instant::now()
        .checked_add(budget)
        .unwrap_or_else(time::Instant::now);
    fetch_until(url, accept, cookie, max_bytes, deadline).await
}

/// Same GET, with the retry budget drawn from `retry.read_url` and shared with
/// the deadline, so a retry can never outlive the caller's time bound.
///
/// # Errors
///
/// Returns the same failures as [`fetch`]; the shared `deadline` bounds every
/// attempt and its retries.
pub(crate) async fn fetch_until(
    url: Url,
    accept: &'static str,
    cookie: Option<&str>,
    max_bytes: usize,
    deadline: time::Instant,
) -> Result<Fetched, FetchError> {
    fetch_until_with(
        url,
        accept,
        cookie,
        max_bytes,
        deadline,
        ClientSource::Pinned(PhantomData),
    )
    .await
}

/// `fetch_until` with an injectable client source: production pins every hop
/// to a public IPv4, while tests resolve a public name to a local mock server.
///
/// # Errors
///
/// Returns the same failures as [`fetch`], plus any failure while building the
/// per-hop client from `source`.
pub(crate) async fn fetch_until_with(
    url: Url,
    accept: &'static str,
    cookie: Option<&str>,
    max_bytes: usize,
    deadline: time::Instant,
    source: ClientSource<'_>,
) -> Result<Fetched, FetchError> {
    let settings = &config().read_url;
    let cookie_origin = url
        .host_str()
        .map(|host| (host.to_ascii_lowercase(), url.scheme().to_owned()));
    let mut current = url;
    let mut redirects = 0_usize;
    loop {
        let hop = fetch_hop(
            deadline,
            FetchHop {
                url: &current,
                accept,
                cookie,
                cookie_origin: cookie_origin.as_ref(),
                max_bytes,
                source,
            },
        )
        .await
        .map_err(|failure| failure.error)?;
        match hop {
            Hop::Body { body, content_type } => {
                return Ok(Fetched {
                    body,
                    content_type,
                    host: current.host_str().map(str::to_owned),
                    path: Some(current.path().to_owned()),
                });
            }
            Hop::Redirect(next) => {
                if redirects >= settings.max_redirects {
                    return Err(FetchError::new(
                        FetchCategory::Redirect,
                        "слишком много редиректов",
                    )
                    .at(&current));
                }
                redirects = redirects.saturating_add(1);
                // A redirect is progress, not a failure: the next URL starts
                // with a fresh retry budget instead of inheriting the hop's.
                current = next;
            }
        }
    }
}

/// Outcome of a single request: either the final body or the next hop.
enum Hop {
    /// The final response.
    Body {
        /// Raw response body.
        body: Vec<u8>,
        /// Response media type.
        content_type: String,
    },
    /// A validated redirect target to request next.
    Redirect(Url),
}

/// Where a fetch attempt gets its HTTP client.
///
/// Production resolves and pins a public IPv4 on every attempt; a test can
/// inject a client that maps a public name to a local mock server without
/// touching the SSRF guard in production.
#[derive(Clone, Copy)]
pub(crate) enum ClientSource<'client> {
    /// Production client pinned to a resolved public IPv4.
    Pinned(PhantomData<&'client ()>),
    /// Test-only client that maps a public name to a local server.
    #[cfg(test)]
    Fixed(&'client reqwest::Client),
}

impl ClientSource<'_> {
    /// Builds the HTTP client for one hop within the remaining `deadline`.
    ///
    /// # Errors
    ///
    /// Returns a [`FetchError`] when the deadline is already spent or the
    /// pinned client cannot be built.
    async fn client(
        self,
        url: &Url,
        deadline: time::Instant,
    ) -> Result<reqwest::Client, FetchError> {
        match self {
            Self::Pinned(_) => time::timeout(remaining(deadline, url)?, pinned_public_client(url))
                .await
                .map_err(|error| elapsed_error(url, error))?
                .map_err(|error| FetchError::new(client_category(&error), error.message()).at(url)),
            #[cfg(test)]
            Self::Fixed(client) => Ok(client.clone()),
        }
    }
}

/// One hop's request inputs, shared across retry attempts.
#[derive(Clone, Copy)]
struct FetchHop<'fetch> {
    /// URL to request at this hop.
    url: &'fetch Url,
    /// `Accept` header value.
    accept: &'static str,
    /// Session cookie, sent only to the original origin.
    cookie: Option<&'fetch str>,
    /// Host and scheme the cookie belongs to.
    cookie_origin: Option<&'fetch (String, String)>,
    /// Hard cap on the response body size.
    max_bytes: usize,
    /// Client source for this attempt.
    source: ClientSource<'fetch>,
}

#[retryable(plan = ReadUrl, at_least_once)]
async fn fetch_hop(
    ctx: AttemptCtx,
    deadline: time::Instant,
    hop: FetchHop<'_>,
) -> Result<Hop, AttemptFailure<FetchError>> {
    let _: time::Instant = deadline;
    // Only a fresh fetch consults the cooldown: a retry the driver already
    // delayed by `Retry-After` must not be blocked by the entry that same
    // response wrote, independent of timer granularity.
    if ctx.attempt == 0
        && let Some(host) = hop.url.host_str()
        && let Some(wait) = fetch_cooldown::remaining(host)
    {
        tracing::debug!(
            host,
            retry_after_ms = wait_millis(wait),
            "host cooling down after a rate limit"
        );
        return Err(AttemptFailure::stop(
            FetchError::new(FetchCategory::Http, "сайт ограничил запросы")
                .with_status(429)
                .with_retry_after(Some(wait))
                .at(hop.url),
            "host cooling down",
        ));
    }
    let result = match hop.source.client(hop.url, ctx.deadline).await {
        Ok(client) => {
            attempt_once(
                hop.url,
                hop.accept,
                hop.cookie,
                hop.cookie_origin,
                hop.max_bytes,
                ctx.deadline,
                &client,
            )
            .await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(fetched_hop) => Ok(fetched_hop),
        Err(error) => {
            tracing::debug!(
                host = hop.url.host_str(),
                path = hop.url.path(),
                status = error.status,
                category = ?error.category,
                retry_after_ms = ?error.retry_after.map(wait_millis),
                "fetch hop failed"
            );
            if !retryable(&config().retry.read_url, &error) {
                return Err(AttemptFailure::stop(error, "fetch failed"));
            }
            let wait = error.retry_after;
            let left = ctx.deadline.saturating_duration_since(time::Instant::now());
            if wait.is_some_and(|pause| pause >= left) {
                // Sleeping until the deadline would only delay the same 429:
                // a wait that cannot fit this turn ends the fetch now.
                return Err(AttemptFailure::stop(
                    error,
                    "rate limit exceeds the deadline",
                ));
            }
            let mut failure = AttemptFailure::retry(error, "fetch retry");
            if let Some(pause) = wait {
                failure = failure.after(pause);
            }
            Err(failure)
        }
    }
}

/// Milliseconds of `wait`, saturating for logging.
fn wait_millis(wait: Duration) -> u64 {
    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
}

/// Validates and sends one request, returning the body or the next hop.
///
/// # Errors
///
/// Returns a [`FetchError`] for an invalid URL, a spent deadline, a transport
/// failure, a non-success status, a malformed redirect, or an oversized body.
async fn attempt_once(
    url: &Url,
    accept: &'static str,
    cookie: Option<&str>,
    cookie_origin: Option<&(String, String)>,
    max_bytes: usize,
    deadline: time::Instant,
    client: &reqwest::Client,
) -> Result<Hop, FetchError> {
    validate_url(url)
        .map_err(|error| FetchError::new(FetchCategory::InvalidUrl, error.message()).at(url))?;
    let mut request = client
        .get(url.clone())
        .header(ACCEPT, accept)
        .header(HEADER_USER_AGENT, USER_AGENT);
    if let Some(session_cookie) = cookie {
        let same_origin = cookie_origin.is_some_and(|(host, scheme)| {
            url.host_str()
                .is_some_and(|current| current.eq_ignore_ascii_case(host))
                && url.scheme() == scheme
        });
        if same_origin {
            request = request.header(COOKIE, session_cookie);
        }
    }
    let response = time::timeout(remaining(deadline, url)?, request.send())
        .await
        .map_err(|error| elapsed_error(url, error))?
        .map_err(|_error| {
            FetchError::new(FetchCategory::Transport, "хост недоступен").at(url)
        })?;
    let status = response.status();
    if status.is_redirection() {
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                FetchError::new(FetchCategory::Redirect, "некорректный редирект").at(url)
            })?;
        let next = url.join(location).map_err(|error| {
            FetchError::new(
                FetchCategory::Redirect,
                internal_reason(error, "redirect target rejected", "некорректный редирект"),
            )
            .at(url)
        })?;
        return Ok(Hop::Redirect(next));
    }
    if !status.is_success() {
        let wait = retry_after(response.headers());
        let code = status.as_u16();
        if code == 429
            && let (Some(host), Some(pause)) = (url.host_str(), wait)
        {
            fetch_cooldown::note(host, pause);
        }
        // Every 429, direct or served from the cooldown, reads the same to a
        // caller: the rate limit is the reason, not the status line.
        let reason = if code == 429 {
            "сайт ограничил запросы".to_owned()
        } else {
            format!("хост ответил HTTP {code}")
        };
        return Err(FetchError::new(FetchCategory::Http, reason)
            .with_status(code)
            .with_retry_after(wait)
            .at(url));
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = time::timeout(
        remaining(deadline, url)?,
        read_bounded(response, max_bytes, url),
    )
    .await
    .map_err(|error| elapsed_error(url, error))??;
    Ok(Hop::Body { body, content_type })
}

/// Reads `Retry-After` as whole seconds; the HTTP-date form is ignored because
/// the rate-limited APIs this reader talks to send the delta-seconds form.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let seconds: u64 = raw.parse().ok()?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// Builds the timeout failure for a hop against `url`.
fn timeout_error(url: &Url) -> FetchError {
    FetchError::new(FetchCategory::Timeout, "таймаут").at(url)
}

/// Builds a timeout failure that names how long the wait already ran.
fn elapsed_error(url: &Url, elapsed: impl fmt::Display) -> FetchError {
    FetchError::new(FetchCategory::Timeout, format!("таймаут: {elapsed}")).at(url)
}

/// Time left until `deadline`.
///
/// # Errors
///
/// Returns a timeout failure once no time remains for another request.
fn remaining(deadline: time::Instant, url: &Url) -> Result<Duration, FetchError> {
    let left = deadline.saturating_duration_since(time::Instant::now());
    if left.is_zero() {
        return Err(timeout_error(url));
    }
    Ok(left)
}

/// Reads the body, refusing anything larger than `max_bytes`.
///
/// # Errors
///
/// Returns a [`FetchError`] when the declared or actual body exceeds
/// `max_bytes`, or when the connection breaks before the body ends.
async fn read_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
    url: &Url,
) -> Result<Vec<u8>, FetchError> {
    if response.content_length().is_some_and(|length| {
        u64::try_from(max_bytes).is_ok_and(|max_bytes_u64| length > max_bytes_u64)
    }) {
        return Err(FetchError::new(FetchCategory::TooLarge, "ответ слишком большой").at(url));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_error| {
        FetchError::new(FetchCategory::Transport, "соединение оборвалось").at(url)
    })? {
        let total = body.len().saturating_add(chunk.len());
        if total > max_bytes {
            return Err(FetchError::new(FetchCategory::TooLarge, "ответ слишком большой").at(url));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
