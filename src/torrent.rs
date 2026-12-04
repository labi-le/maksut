use crate::prelude::*;
use crate::torrent_providers::{apibay, rutracker};

/// One release row as the bot shows it.
///
/// `download_url` is the tracker's own `.torrent` endpoint, so a hit that
/// carries it can also be attached to the reply as a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TorrentHit {
    /// Release title as the tracker reports it.
    pub title: String,
    /// Human-readable size string.
    pub size: String,
    /// Seeder count, the dossier's primary ordering key.
    pub seeds: u64,
    /// Leecher count.
    pub leechers: u64,
    /// Tracker page for the release.
    pub page_url: String,
    /// Tracker `.torrent` endpoint, when the release offers one.
    pub download_url: Option<String>,
    /// Tracker that produced the row.
    pub provider: &'static str,
}

/// Hits from one tracker pass plus whether any provider failed.
pub(crate) struct TorrentSearch {
    /// Rows sorted by seeders and capped at the requested limit.
    pub hits: Vec<TorrentHit>,
    /// At least one configured provider was reachable but failed, so the
    /// dossier can say the tracker pass was incomplete instead of pretending
    /// that nothing was found.
    pub failed: bool,
}

/// Release words that make a tracker pass worth one request.
///
/// The gate is deliberately a substring match on the whole question: a false
/// positive costs one bounded request, a false negative hides the feature.
const INTENT_WORDS: &[&str] = &[
    "торрент",
    "torrent",
    "раздач",
    "rutracker",
    "рутрекер",
    "скачать",
    "фильм",
    "movie",
    "film",
    "сериал",
    "series",
    "season",
    "сезон",
    "эпизод",
    "episode",
    "мультфильм",
    "cartoon",
    "аниме",
    "anime",
    "музык",
    "music",
    "альбом",
    "album",
    "audiobook",
    "аудиокниг",
    "blu-ray",
    "bdrip",
    "web-dl",
    "webrip",
    "hdtv",
    "remux",
    "x264",
    "x265",
    "hevc",
];

/// Lane and genre prefixes matched on whole words, unlike the substring gate.
const INTENT_WORD_PREFIXES: &[&str] = &["репак", "repack", "игр", "game", "симс", "sims"];

/// Whether the question or its extracted queries mention a release.
pub(crate) fn wants_torrents(question: &str, queries: &[String]) -> bool {
    let mut haystack = question.to_lowercase();
    for query in queries {
        haystack.push(' ');
        haystack.push_str(&query.to_lowercase());
    }
    INTENT_WORDS.iter().any(|word| haystack.contains(word))
        || haystack
            .split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .any(|word| {
                INTENT_WORD_PREFIXES
                    .iter()
                    .any(|prefix| word.starts_with(prefix))
            })
}

/// One tracker pass for a release query. Providers run in parallel; a provider
/// that fails marks the pass incomplete but never hides the other provider's
/// hits.
pub(crate) async fn search(query: &str, limit: usize) -> TorrentSearch {
    let budget = Duration::from_secs(config().read_url.total_timeout_secs);
    let (apibay_result, rutracker_result) = tokio::join!(
        time::timeout(budget, apibay(query, limit)),
        time::timeout(budget, rutracker(query, limit)),
    );
    let mut hits = Vec::new();
    let mut failed = false;
    for (provider, result) in [("apibay", apibay_result), ("rutracker", rutracker_result)] {
        match result {
            Ok(Ok(found)) => hits.extend(found),
            Ok(Err(reason)) => {
                tracing::info!(provider, reason = %reason, "tracker search failed");
                failed = true;
            }
            Err(_) => {
                tracing::info!(provider, "tracker search timed out");
                failed = true;
            }
        }
    }
    hits.sort_by(|left, right| {
        right
            .seeds
            .cmp(&left.seeds)
            .then(left.title.cmp(&right.title))
    });
    hits.truncate(limit);
    TorrentSearch { hits, failed }
}
