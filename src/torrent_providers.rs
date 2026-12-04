use crate::bounded_fetch::{Fetched, fetch};
use crate::cookies::{CookieScope, page_cookies_async};
use crate::prelude::{PathBuf, Url, config};
use crate::torrent::TorrentHit;
use crate::torrent_parse::{parse_apibay, parse_rutracker};

/// Apibay search endpoint.
const APIBAY_ENDPOINT: &str = "https://apibay.org/q.php";
/// Rutracker search page.
const RUTRACKER_ENDPOINT: &str = "https://rutracker.org/forum/tracker.php";
/// `Accept` header the tracker pages are requested with.
const ACCEPT: &str = "text/html,application/json;q=0.9,*/*;q=0.5";

/// Rutracker hands the session back to `tracker.php` only when the jar carries
/// `bb_session`; a jar without it fails closed in `page_cookies_async`.
const RUTRACKER_SCOPE: CookieScope<'static> = CookieScope {
    subdomain_hosts: &["rutracker.org", "www.rutracker.org"],
    exact_hosts: &["rutracker.org", "www.rutracker.org"],
    auth_names: &["bb_session"],
};

/// Whether `url` points at rutracker or its `www` host.
fn rutracker_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("rutracker.org") || host.eq_ignore_ascii_case("www.rutracker.org")
    })
}

/// The configured rutracker cookie jar, when one is set.
fn rutracker_jar() -> Option<PathBuf> {
    config()
        .paths
        .rutracker_cookies_file
        .as_deref()
        .map(PathBuf::from)
}

/// Cookie header for one tracker host, or `None` for any other host.
///
/// The `.torrent` download lives on the same tracker and needs the same
/// session, so the attachment path resolves credentials here instead of
/// guessing.
///
/// # Errors
///
/// Returns an error when the jar exists but cannot produce page cookies.
pub(crate) async fn download_cookie(url: &Url) -> Result<Option<String>, String> {
    if !rutracker_host(url) {
        return Ok(None);
    }
    let Some(source) = rutracker_jar() else {
        return Ok(None);
    };
    page_cookies_async(Some(&source), url, RUTRACKER_SCOPE)
        .await
        .map_err(|error| format!("cookies трекера не подготовлены: {error}"))
}

/// Searches apibay for `query`, returning at most `limit` hits.
///
/// # Errors
///
/// Returns an error when the endpoint URL is malformed, the fetch fails, or the
/// response does not parse.
pub(crate) async fn apibay(query: &str, limit: usize) -> Result<Vec<TorrentHit>, String> {
    let mut url =
        Url::parse(APIBAY_ENDPOINT).map_err(|error| format!("адрес apibay невалиден: {error}"))?;
    let _: &mut _ = url.query_pairs_mut().append_pair("q", query);
    let fetched = fetch(url, ACCEPT, None, config().research.torrent_max_bytes).await?;
    parse_apibay(&decode(&fetched, encoding_rs::UTF_8), limit)
}

/// Searches rutracker for `query`, returning at most `limit` hits.
///
/// Skipped, not failed, when no jar is configured: trackers are an optional
/// source, and a bot without tracker credentials is a valid deployment.
///
/// # Errors
///
/// Returns an error when the endpoint is malformed, the cookie jar cannot be
/// prepared, the fetch fails, or the response does not parse.
pub(crate) async fn rutracker(query: &str, limit: usize) -> Result<Vec<TorrentHit>, String> {
    let Some(source) = rutracker_jar() else {
        return Ok(Vec::new());
    };
    let mut url = Url::parse(RUTRACKER_ENDPOINT)
        .map_err(|error| format!("адрес трекера невалиден: {error}"))?;
    let _: &mut _ = url.query_pairs_mut().append_pair("nm", query);
    let cookie = page_cookies_async(Some(&source), &url, RUTRACKER_SCOPE)
        .await
        .map_err(|error| format!("cookies трекера не подготовлены: {error}"))?;
    let fetched = fetch(
        url,
        ACCEPT,
        cookie.as_deref(),
        config().research.torrent_max_bytes,
    )
    .await?;
    // Rutracker serves windows-1251 without a charset header on the tracker page.
    Ok(parse_rutracker(
        &decode(&fetched, encoding_rs::WINDOWS_1251),
        limit,
    ))
}

/// Decodes a fetched page, preferring its `charset` and falling back to the
/// tracker's documented encoding.
fn decode(fetched: &Fetched, fallback: &'static encoding_rs::Encoding) -> String {
    let encoding = fetched
        .content_type
        .split(';')
        .skip(1)
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| {
                    encoding_rs::Encoding::for_label(value.trim().trim_matches('"').as_bytes())
                })
                .flatten()
        })
        .unwrap_or(fallback);
    encoding.decode(&fetched.body).0.into_owned()
}
