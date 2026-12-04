//! Browser identity for the tools that fetch public HTML on the user's behalf.
//!
//! Covers `read_url` and the keyless HTML search engines: `DuckDuckGo`,
//! `Startpage`, `Mojeek`, `Ecosia`. A site that only inspects `User-Agent` otherwise
//! answers the honest `Maksut/0.1` string with a block page. Header emulation
//! stops at the wire format: no cookies, no JS, no TLS fingerprint, so JS/TLS
//! challenges still reject these requests (ADR 019).

use crate::prelude::Url;
use reqwest::header::{
    ACCEPT as REQWEST_ACCEPT, ACCEPT_LANGUAGE as REQWEST_ACCEPT_LANGUAGE, HeaderName, HeaderValue,
    USER_AGENT as REQWEST_USER_AGENT,
};

/// Firefox user agent sent with browser-identity requests.
pub(crate) const USER_AGENT: HeaderValue = HeaderValue::from_static(
    "Mozilla/5.0 (X11; Linux x86_64; rv:147.0) Gecko/20100101 Firefox/147.0",
);

/// What a Firefox navigation sends for an HTML page.
pub(crate) const HTML_ACCEPT: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
/// Accept-Language value matching the Firefox profile.
const ACCEPT_LANGUAGE: HeaderValue = HeaderValue::from_static("ru,en;q=0.8");

/// `Sec-Fetch-Dest` header name.
const SEC_FETCH_DEST: HeaderName = HeaderName::from_static("sec-fetch-dest");
/// `Sec-Fetch-Mode` header name.
const SEC_FETCH_MODE: HeaderName = HeaderName::from_static("sec-fetch-mode");
/// `Sec-Fetch-Site` header name.
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
/// `Sec-Fetch-User` header name.
const SEC_FETCH_USER: HeaderName = HeaderName::from_static("sec-fetch-user");
/// `Upgrade-Insecure-Requests` header name.
const UPGRADE_INSECURE_REQUESTS: HeaderName = HeaderName::from_static("upgrade-insecure-requests");

/// `Sec-Fetch-Dest` value for a top-level document.
const DOCUMENT: HeaderValue = HeaderValue::from_static("document");
/// `Sec-Fetch-Mode` value for a navigation.
const NAVIGATE: HeaderValue = HeaderValue::from_static("navigate");
/// `Sec-Fetch-User` value for a user-activated navigation.
const USER_ACTIVATED: HeaderValue = HeaderValue::from_static("?1");
/// Value sent for `Upgrade-Insecure-Requests`.
const ENABLED: HeaderValue = HeaderValue::from_static("1");

/// A typed or bookmarked URL: the request has no initiator origin.
pub(crate) const NONE_SITE: HeaderValue = HeaderValue::from_static("none");
/// `Sec-Fetch-Site` value for a same-origin request.
const SAME_ORIGIN_SITE: HeaderValue = HeaderValue::from_static("same-origin");
/// `Sec-Fetch-Site` value for a same-site request.
const SAME_SITE: HeaderValue = HeaderValue::from_static("same-site");
/// `Sec-Fetch-Site` value for a cross-site request.
const CROSS_SITE: HeaderValue = HeaderValue::from_static("cross-site");

/// Adds the headers of a top-level browser navigation.
///
/// `accept` and `site` stay parameters because `read_url` negotiates Markdown
/// ahead of HTML and has no referer. `site` is `None` for a plain-http target,
/// where browsers append no Fetch metadata. `Upgrade-Insecure-Requests` is
/// unconditional: browsers omit it only for preloadable-HSTS hosts, a set this
/// client cannot know, and send it for every insecure URL.
pub(crate) fn navigation_headers(
    request: reqwest::RequestBuilder,
    accept: HeaderValue,
    site: Option<HeaderValue>,
) -> reqwest::RequestBuilder {
    let with_common_headers = request
        .header(REQWEST_USER_AGENT, USER_AGENT)
        .header(REQWEST_ACCEPT, accept)
        .header(REQWEST_ACCEPT_LANGUAGE, ACCEPT_LANGUAGE)
        .header(UPGRADE_INSECURE_REQUESTS, ENABLED);
    let Some(fetch_site) = site else {
        return with_common_headers;
    };
    with_common_headers
        .header(SEC_FETCH_DEST, DOCUMENT)
        .header(SEC_FETCH_MODE, NAVIGATE)
        .header(SEC_FETCH_SITE, fetch_site)
        .header(SEC_FETCH_USER, USER_ACTIVATED)
}

/// Computes `Sec-Fetch-Site` for a request that carries `referer`.
///
/// A request with a referer cannot be `none`; the search engines refer to their
/// own origin. Same-host comparison is conservative: a sibling subdomain is
/// reported as `cross-site` because only a public-suffix list could call it
/// `same-site`.
pub(crate) fn referer_site(url: &Url, referer: &str) -> HeaderValue {
    let Ok(parsed_referer) = Url::parse(referer) else {
        return CROSS_SITE;
    };
    let same_scheme = parsed_referer.scheme() == url.scheme();
    let same_host = parsed_referer
        .host_str()
        .zip(url.host_str())
        .is_some_and(|(from, target)| from.eq_ignore_ascii_case(target));
    if same_scheme
        && same_host
        && parsed_referer.port_or_known_default() == url.port_or_known_default()
    {
        return SAME_ORIGIN_SITE;
    }
    if same_scheme && same_host {
        SAME_SITE
    } else {
        CROSS_SITE
    }
}
