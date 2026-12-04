use crate::browser::{HTML_ACCEPT, NONE_SITE, navigation_headers, referer_site};
use crate::prelude::*;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue, USER_AGENT};

/// Builds the request headers for `url` with the optional fetch site.
///
/// # Panics
///
/// Panics when the request cannot be built.
fn headers(url: &str, site: Option<HeaderValue>) -> HeaderMap {
    navigation_headers(reqwest::Client::new().get(url), HTML_ACCEPT, site)
        .build()
        .unwrap()
        .headers()
        .clone()
}

/// Checks the full Firefox header set for a top-level navigation.
///
/// # Panics
///
/// Panics when a header is missing or differs from the Firefox profile.
#[test]
fn navigation_headers_match_the_firefox_profile() {
    let headers = headers("https://example.com/", Some(NONE_SITE));
    assert_eq!(
        headers[USER_AGENT],
        "Mozilla/5.0 (X11; Linux x86_64; rv:147.0) Gecko/20100101 Firefox/147.0"
    );
    assert_eq!(
        headers[ACCEPT],
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
    );
    assert_eq!(headers[ACCEPT_LANGUAGE], "ru,en;q=0.8");
    assert_eq!(headers["sec-fetch-dest"], "document");
    assert_eq!(headers["sec-fetch-mode"], "navigate");
    assert_eq!(headers["sec-fetch-site"], "none");
    assert_eq!(headers["sec-fetch-user"], "?1");
    assert_eq!(headers["upgrade-insecure-requests"], "1");
}

/// Checks that a plain-http navigation omits Fetch metadata.
///
/// # Panics
///
/// Panics when Fetch metadata is present or the upgrade header is missing.
#[test]
fn insecure_navigation_skips_fetch_metadata() {
    let headers = headers("http://example.com/", None);
    assert!(!headers.contains_key("sec-fetch-dest"));
    assert!(!headers.contains_key("sec-fetch-mode"));
    assert!(!headers.contains_key("sec-fetch-site"));
    assert!(!headers.contains_key("sec-fetch-user"));
    assert_eq!(headers["upgrade-insecure-requests"], "1");
}

/// Checks the `Sec-Fetch-Site` derivation from the referer origin.
///
/// # Panics
///
/// Panics when a parsed URL or a derived site value differs from the expectation.
#[test]
fn referer_site_follows_the_initiator_origin() {
    let target = Url::parse("https://html.duckduckgo.com/html/").unwrap();
    assert_eq!(
        referer_site(&target, "https://html.duckduckgo.com/"),
        "same-origin"
    );
    assert_eq!(
        referer_site(&target, "https://www.startpage.com/"),
        "cross-site"
    );
    assert_eq!(
        referer_site(&target, "http://html.duckduckgo.com/"),
        "cross-site"
    );
    let port = Url::parse("https://html.duckduckgo.com:8443/html/").unwrap();
    assert_eq!(
        referer_site(&port, "https://html.duckduckgo.com/"),
        "same-site"
    );
    assert_eq!(referer_site(&target, "not a url"), "cross-site");
}
