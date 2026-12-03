use crate::browser::USER_AGENT;
use crate::prelude::*;
use crate::read_url::{ReadUrlError, pinned_public_client, validate_url};
use crate::retry::{AttemptCtx, AttemptFailure, Category, RetryPolicy};
use crate::retryable;
use core::error::Error;
use core::fmt;
use core::marker::PhantomData;
use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE, LOCATION, USER_AGENT as HEADER_USER_AGENT};

/// Why a fetch failed, used to decide whether another attempt can help.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FetchCategory {
    /// The host answered with a non-success HTTP status.
    Http,
    /// The request or its body ran out of budget.
    Timeout,
    /// The connection could not be established or broke mid-body.
    Transport,
    /// The response exceeded the byte cap.
    TooLarge,
    /// A redirect was malformed or exceeded `read_url.max_redirects`.
    Redirect,
    /// The URL failed the reader's validation guards.
    InvalidUrl,
}

/// A failed fetch whose request coordinates are kept apart from `message`.
///
/// `host`/`path` never carry the query string, so a failure can be logged or
/// shown without leaking a tracker search term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FetchError {
    /// Which retry class the failure falls into.
    pub category: FetchCategory,
    /// HTTP status when the failure came from a response.
    pub status: Option<u16>,
    /// Host of the failing hop, never its query string.
    pub host: Option<String>,
    /// Path of the failing hop, never its query string.
    pub path: Option<String>,
    /// Reason rendered to a chat participant.
    pub message: String,
}

impl FetchError {
    /// Builds a failure with no request coordinates and no HTTP status yet.
    pub(crate) fn new(category: FetchCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            status: None,
            host: None,
            path: None,
            message: message.into(),
        }
    }

    /// Records the URL a hop was attempted against; `query()` is deliberately
    /// never copied, since it can hold a search term or a token.
    pub(crate) fn at(mut self, url: &Url) -> Self {
        self.host = url.host_str().map(str::to_owned);
        self.path = Some(url.path().to_owned());
        self
    }

    /// Records the HTTP status of the response that failed.
    const fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    /// Renders the stored message for a chat participant.
    pub(crate) fn user_reason(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for FetchError {}

/// Callers that surface a failure as chat text keep the previous wording; the
/// structured fields stay available to anyone holding the `FetchError` itself.
impl From<FetchError> for String {
    #[inline]
    fn from(error: FetchError) -> Self {
        error.message
    }
}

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
                "fetch hop failed"
            );
            if retryable(&config().retry.read_url, &error) {
                Err(AttemptFailure::retry(error, "fetch retry"))
            } else {
                Err(AttemptFailure::stop(error, "fetch failed"))
            }
        }
    }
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
        .map_err(|error| {
            FetchError::new(
                FetchCategory::Transport,
                format!("хост недоступен: {error}"),
            )
            .at(url)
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
                format!("некорректный редирект: {error}"),
            )
            .at(url)
        })?;
        return Ok(Hop::Redirect(next));
    }
    if !status.is_success() {
        return Err(FetchError::new(
            FetchCategory::Http,
            format!("хост ответил HTTP {}", status.as_u16()),
        )
        .with_status(status.as_u16())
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

/// Timeouts never retry: the request that timed out was given the whole
/// remaining budget, so there is nothing left for a backoff sleep.
pub(crate) fn retryable(policy: &RetryPolicy, error: &FetchError) -> bool {
    match error.category {
        FetchCategory::Http => error
            .status
            .is_some_and(|status| policy.retry_statuses.contains(&status)),
        FetchCategory::Transport => policy.retry_transport,
        FetchCategory::Timeout
        | FetchCategory::TooLarge
        | FetchCategory::Redirect
        | FetchCategory::InvalidUrl => false,
    }
}

/// Maps a reader error to the retry class used by `retryable`.
const fn client_category(error: &ReadUrlError) -> FetchCategory {
    match error {
        ReadUrlError::Timeout => FetchCategory::Timeout,
        ReadUrlError::Network => FetchCategory::Transport,
        ReadUrlError::NoPublicAddress
        | ReadUrlError::InvalidUrl
        | ReadUrlError::UnsupportedScheme
        | ReadUrlError::Credentials
        | ReadUrlError::PortNotAllowed
        | ReadUrlError::LocalHost
        | ReadUrlError::TooComplex
        | ReadUrlError::Empty
        | ReadUrlError::UnsupportedContent(_) => FetchCategory::InvalidUrl,
        ReadUrlError::TooManyRedirects | ReadUrlError::Redirect => FetchCategory::Redirect,
        ReadUrlError::Http(_) => FetchCategory::Http,
        ReadUrlError::TooLarge => FetchCategory::TooLarge,
    }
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
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        FetchError::new(
            FetchCategory::Transport,
            format!("соединение оборвалось: {error}"),
        )
        .at(url)
    })? {
        let total = body.len().saturating_add(chunk.len());
        if total > max_bytes {
            return Err(FetchError::new(FetchCategory::TooLarge, "ответ слишком большой").at(url));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
