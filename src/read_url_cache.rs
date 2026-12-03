use crate::prelude::*;
use crate::read_url::ReadPage;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

/// One cached page with the instant it was stored, used for TTL eviction.
struct CachedPage {
    /// Parsed page returned to a repeated read.
    page: ReadPage,
    /// When the entry was stored; older than the TTL means stale.
    at: Instant,
}

/// Pages fetched by `read_url`, kept until their TTL expires.
static READ_URL_CACHE: LazyLock<Mutex<HashMap<String, CachedPage>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Looks up `url`, first evicting entries older than `read_url.cache_ttl_secs`.
pub(crate) fn cache_get(url: &str) -> Option<ReadPage> {
    let mut cache = READ_URL_CACHE.lock().ok()?;
    let now = Instant::now();
    let ttl = Duration::from_secs(config().read_url.cache_ttl_secs);
    cache.retain(|_, entry| now.duration_since(entry.at) < ttl);
    cache.get(url).map(|entry| entry.page.clone())
}

/// Stores `page`, evicting stale entries and then the oldest entry when full.
pub(crate) fn cache_put(url: String, page: ReadPage) {
    let Ok(mut cache) = READ_URL_CACHE.lock() else {
        return;
    };
    let now = Instant::now();
    let ttl = Duration::from_secs(config().read_url.cache_ttl_secs);
    cache.retain(|_, entry| now.duration_since(entry.at) < ttl);
    if cache.len() >= config().read_url.cache_entries
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.at)
            .map(|(key, _)| key.clone())
    {
        drop(cache.remove(&oldest));
    }
    drop(cache.insert(url, CachedPage { page, at: now }));
}
