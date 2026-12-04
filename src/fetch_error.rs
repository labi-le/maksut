//! Fetch failure taxonomy and retry classification.
//!
//! The transport and its SSRF guards stay in `bounded_fetch`; the shape of a
//! failure and the "may another attempt help" decision live here, so the
//! request path and the host-throttle policy do not grow the transport module.

use crate::prelude::{Duration, Url};
use crate::read_url::ReadUrlError;
use crate::retry::RetryPolicy;
use core::error::Error;
use core::fmt;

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
    /// Server-provided wait from a `Retry-After` header, when present.
    pub retry_after: Option<Duration>,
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
            retry_after: None,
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
    pub(crate) const fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    /// Records the server's requested wait before the next request.
    pub(crate) const fn with_retry_after(mut self, wait: Option<Duration>) -> Self {
        self.retry_after = wait;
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
pub(crate) const fn client_category(error: &ReadUrlError) -> FetchCategory {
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
