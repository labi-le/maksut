use crate::chat_stub::TurnProgress;
use crate::prelude::*;
pub(crate) use crate::search_parse::clean_text;
#[cfg(test)]
pub(crate) use crate::search_parse::{
    extract_search_results, extract_startpage_results, parse_exa_mcp_hits,
    parse_mcp_jsonrpc_result, parse_parallel_mcp_hits,
};
use crate::tool_progress::{self, ProgressDelay, run_before_deadline, timed_progress};
use crate::{search_failed, search_finished};
use core::fmt::Write as _;
use serde::de::Error as DeError;
use std::collections::hash_map::Entry;
use std::sync::Mutex;
use tokio::task::JoinSet;

/// Default `DuckDuckGo` HTML endpoint.
pub(crate) const DEFAULT_SEARCH_URL: &str = "https://html.duckduckgo.com/html/";
/// Default Firecrawl v2 endpoint.
pub(crate) const DEFAULT_FIRECRAWL_URL: &str = "https://api.firecrawl.dev/v2/search";
/// Default Firecrawl v1 endpoint.
pub(crate) const DEFAULT_FIRECRAWL_V1_URL: &str = "https://api.firecrawl.dev/v1/search";
/// Default Parallel MCP endpoint.
pub(crate) const DEFAULT_PARALLEL_MCP_URL: &str = "https://search.parallel.ai/mcp";
/// Default Exa MCP endpoint.
pub(crate) const DEFAULT_EXA_MCP_URL: &str = "https://mcp.exa.ai/mcp?tools=web_search_exa";
/// Default Startpage endpoint.
pub(crate) const DEFAULT_STARTPAGE_URL: &str = "https://www.startpage.com/sp/search";
/// Default Mojeek endpoint.
pub(crate) const DEFAULT_MOJEEK_URL: &str = "https://www.mojeek.com/search";
/// Default Ecosia endpoint.
pub(crate) const DEFAULT_ECOSIA_URL: &str = "https://www.ecosia.org/search";

/// Engine or aggregation mode selected for web search.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum SearchProvider {
    /// Automatic keyless chain across several engines.
    Auto,
    /// Concurrent fan-out across keyless engines with consensus ranking.
    Public,
    /// Parallel MCP search.
    Parallel,
    /// Exa MCP search.
    Exa,
    /// Firecrawl search API.
    Firecrawl,
    /// Tavily search API.
    Tavily,
    /// `DuckDuckGo` HTML endpoint.
    DuckDuckGo,
    /// Startpage HTML endpoint.
    Startpage,
    /// Mojeek HTML endpoint.
    Mojeek,
    /// Ecosia HTML endpoint.
    Ecosia,
}

impl SearchProvider {
    /// Parses a configured provider name; `ddg` is accepted for [`Self::DuckDuckGo`].
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "auto" => Self::Auto,
            "public" => Self::Public,
            "parallel" => Self::Parallel,
            "exa" => Self::Exa,
            "firecrawl" => Self::Firecrawl,
            "tavily" => Self::Tavily,
            "ddg" | "duckduckgo" => Self::DuckDuckGo,
            "startpage" => Self::Startpage,
            "mojeek" => Self::Mojeek,
            "ecosia" => Self::Ecosia,
            _ => return None,
        })
    }

    /// Wire and storage name. Round-trips through [`Self::from_name`].
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Public => "public",
            Self::Parallel => "parallel",
            Self::Exa => "exa",
            Self::Firecrawl => "firecrawl",
            Self::Tavily => "tavily",
            Self::DuckDuckGo => "ddg",
            Self::Startpage => "startpage",
            Self::Mojeek => "mojeek",
            Self::Ecosia => "ecosia",
        }
    }

    /// Canonical provider names accepted by [`Self::from_name`].
    pub(crate) const fn names() -> &'static [&'static str] {
        &[
            "auto",
            "public",
            "parallel",
            "exa",
            "firecrawl",
            "tavily",
            "ddg",
            "startpage",
            "mojeek",
            "ecosia",
        ]
    }
}

impl<'de> serde::Deserialize<'de> for SearchProvider {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::from_name(&raw)
            .ok_or_else(|| DeError::custom(format!("must be one of {}", Self::names().join(", "))))
    }
}

impl serde::Serialize for SearchProvider {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// Single web search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    /// Result title.
    pub title: String,
    /// Result URL.
    pub url: String,
    /// Short text excerpt shown with the result.
    pub snippet: String,
}

/// Reason a search request produced no results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchFailure {
    /// Every engine was unavailable or rate limited.
    Unavailable,
    /// The overall deadline elapsed.
    Timeout,
    /// An engine response exceeded the size limit.
    TooLarge,
    /// An engine response could not be parsed.
    Malformed,
    /// The request was canceled.
    Canceled,
}

impl SearchFailure {
    /// Human-readable Russian label used in status messages.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "недоступен",
            Self::Timeout => "таймаут",
            Self::TooLarge => "слишком большой ответ",
            Self::Malformed => "некорректный ответ",
            Self::Canceled => "отменён",
        }
    }
}

/// Cooldown applied after an auth or rate-limit response, in seconds.
const ENGINE_COOLDOWN_SECS: u64 = 300;

/// Search client shared across chats.
///
/// `Clone` so `JoinSet` tasks can own it instead of borrowing `ChatConfig`.
#[derive(Clone)]
pub(crate) struct SearchClient {
    /// Endpoint of the configured single engine.
    pub url: Url,
    /// Provider selected in chat settings.
    pub provider: SearchProvider,
    /// Optional Tavily API key.
    pub tavily_key: Option<String>,
    /// Shared HTTP client.
    pub http: reqwest::Client,
    /// Per-engine cooldown deadlines recorded after failures.
    pub engine_cooldowns: Arc<Mutex<HashMap<SearchProvider, time::Instant>>>,
}

impl SearchClient {
    /// Reports whether an engine is still inside its cooldown window.
    pub(crate) fn is_engine_cooled_down(&self, engine: SearchProvider) -> bool {
        let Ok(mut map) = self.engine_cooldowns.lock() else {
            return false;
        };
        let now = time::Instant::now();
        map.retain(|_, until| *until > now);
        map.get(&engine).is_some_and(|until| *until > now)
    }

    /// Records a cooldown after an auth or rate-limit status, ignoring other statuses.
    pub(crate) fn note_engine_cooldown(&self, engine: SearchProvider, status: u16) {
        if !matches!(status, 401 | 403 | 429) {
            return;
        }
        let Ok(mut map) = self.engine_cooldowns.lock() else {
            return;
        };
        let now = time::Instant::now();
        let Some(until) = now.checked_add(Duration::from_secs(ENGINE_COOLDOWN_SECS)) else {
            return;
        };
        map.retain(|_, existing| *existing > now);
        let _: Option<time::Instant> = map.insert(engine, until);
    }

    /// Runs the configured provider with an optional recency filter.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when no engine produced results.
    pub(crate) async fn search_hits_with_recency(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
        progress: Option<&TurnProgress>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let started = time::Instant::now();
        let result = match self.provider {
            SearchProvider::Auto => self.auto_search(query, limit, recency, progress).await,
            SearchProvider::Tavily if self.tavily_key.is_none() => {
                self.auto_search(query, limit, recency, progress).await
            }
            SearchProvider::Public => self.public_web_search(query, limit, recency).await,
            SearchProvider::Parallel
            | SearchProvider::Exa
            | SearchProvider::Firecrawl
            | SearchProvider::Tavily
            | SearchProvider::DuckDuckGo
            | SearchProvider::Startpage
            | SearchProvider::Mojeek
            | SearchProvider::Ecosia => {
                // A single configured engine has no chain deadline of its own,
                // so the retry loop is bounded by the same budget as auto mode.
                let budget = Duration::from_secs(config().search.auto_deadline_secs);
                time::timeout(budget, self.dispatch_single(query, limit, recency))
                    .await
                    .unwrap_or(Err(SearchFailure::Timeout))
            }
        };
        let elapsed = crate::elapsed_ms(started);
        match &result {
            Ok(hits) => search_finished(self.provider, recency, hits.len(), elapsed),
            Err(error) => search_failed(self.provider, recency, *error, elapsed),
        }
        result
    }

    /// Dispatches one query to the single configured provider.
    ///
    /// # Errors
    ///
    /// Returns the provider failure when the engine request fails.
    async fn dispatch_single(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        match self.provider {
            SearchProvider::Auto | SearchProvider::Public => Err(SearchFailure::Unavailable),
            SearchProvider::Parallel => {
                self.parallel_mcp_search(&self.url, query, limit, recency)
                    .await
            }
            SearchProvider::Exa => self.exa_mcp_search(&self.url, query, limit).await,
            SearchProvider::Firecrawl => {
                self.firecrawl_search(&self.url, query, limit, recency)
                    .await
            }
            SearchProvider::Tavily => match self.tavily_key.as_deref() {
                Some(key) => {
                    self.tavily_search(&self.url, key, query, limit, recency)
                        .await
                }
                None => Err(SearchFailure::Unavailable),
            },
            SearchProvider::DuckDuckGo => self.ddg_search(&self.url, query, limit, recency).await,
            SearchProvider::Startpage => {
                self.startpage_search(&self.url, query, limit, recency)
                    .await
            }
            SearchProvider::Mojeek => self.mojeek_search(&self.url, query, limit, recency).await,
            SearchProvider::Ecosia => self.ecosia_search(&self.url, query, limit).await,
        }
    }

    /// Tries the configured Tavily key, `Firecrawl` v2/v1, `DuckDuckGo` HTML,
    /// Parallel MCP, Exa MCP, Startpage, Mojeek, and Ecosia in order, returning
    /// the first non-empty hit list.
    ///
    /// # Errors
    ///
    /// Returns the last engine failure when every engine fails, or
    /// [`SearchFailure::Timeout`] when the chain deadline expires.
    async fn auto_search(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
        progress: Option<&TurnProgress>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        let Some(deadline) = time::Instant::now()
            .checked_add(Duration::from_secs(config().search.auto_deadline_secs))
        else {
            return Err(SearchFailure::Timeout);
        };
        let progress_delay = ProgressDelay::default();
        let mut last_error = SearchFailure::Unavailable;
        let mut saw_empty = false;
        let mut attempted = false;
        let tavily_key = self
            .tavily_key
            .as_deref()
            .filter(|_| !self.is_engine_cooled_down(SearchProvider::Tavily));
        if let Some(key) = tavily_key
            && let Ok(url) = Url::parse("https://api.tavily.com/search")
        {
            attempted = true;
            match run_before_deadline(
                deadline,
                &progress_delay,
                None,
                self.tavily_search(&url, key, query, limit, recency),
            )
            .await
            {
                Ok(Ok(hits)) if !hits.is_empty() => return Ok(hits),
                Ok(Ok(_)) => saw_empty = true,
                Ok(Err(err)) => last_error = err,
                Err(_) => return Err(SearchFailure::Timeout),
            }
        }
        for engine in [
            SearchProvider::Firecrawl,
            SearchProvider::DuckDuckGo,
            SearchProvider::Parallel,
            SearchProvider::Exa,
            SearchProvider::Startpage,
            SearchProvider::Mojeek,
            SearchProvider::Ecosia,
        ] {
            if self.is_engine_cooled_down(engine) {
                continue;
            }
            if progress_delay
                .extend(deadline)
                .saturating_duration_since(time::Instant::now())
                .is_zero()
            {
                return if saw_empty {
                    Ok(Vec::new())
                } else {
                    Err(SearchFailure::Timeout)
                };
            }
            let phase = attempted.then(|| format!("🔎 Пробую {}", provider_label(engine)));
            attempted = true;
            let outcome = if engine == SearchProvider::Firecrawl {
                if let Some(text) = phase.as_deref() {
                    progress_delay.add(timed_progress(progress, text, false).await);
                }
                self.run_auto_firecrawl(query, limit, recency, deadline, progress, &progress_delay)
                    .await
            } else {
                run_before_deadline(
                    deadline,
                    &progress_delay,
                    phase.as_deref().map(|text| (progress, text)),
                    self.run_single_engine(engine, query, limit, recency),
                )
                .await
            };
            match outcome {
                Ok(Ok(hits)) if !hits.is_empty() => return Ok(hits),
                Ok(Ok(_)) => {
                    saw_empty = true;
                }
                Ok(Err(err)) => {
                    last_error = err;
                }
                Err(_) => {
                    last_error = SearchFailure::Timeout;
                    break;
                }
            }
        }
        if saw_empty {
            Ok(Vec::new())
        } else {
            Err(last_error)
        }
    }

    /// Runs `Firecrawl` v2 then its v1 fallback under the auto-search deadline,
    /// excluding the v1 progress edit from that deadline.
    ///
    /// # Errors
    ///
    /// Returns `Err(Elapsed)` when the chain deadline expires, or the inner
    /// engine failure when both endpoints fail.
    async fn run_auto_firecrawl(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
        deadline: time::Instant,
        progress: Option<&TurnProgress>,
        progress_delay: &ProgressDelay,
    ) -> Result<Result<Vec<SearchHit>, SearchFailure>, time::error::Elapsed> {
        let v2_url = match Self::endpoint(DEFAULT_FIRECRAWL_URL) {
            Ok(url) => url,
            Err(error) => return Ok(Err(error)),
        };
        let v2 = match run_before_deadline(
            deadline,
            progress_delay,
            None,
            self.firecrawl_search(&v2_url, query, limit, recency),
        )
        .await
        {
            Ok(result) => result,
            Err(elapsed) => return Err(elapsed),
        };
        match v2 {
            Ok(hits) if !hits.is_empty() => return Ok(Ok(hits)),
            _ if self.is_engine_cooled_down(SearchProvider::Firecrawl) => {
                return Ok(Err(SearchFailure::Unavailable));
            }
            _ => {}
        }
        let v1_url = match Self::endpoint(DEFAULT_FIRECRAWL_V1_URL) {
            Ok(url) => url,
            Err(error) => return Ok(Err(error)),
        };
        run_before_deadline(
            deadline,
            progress_delay,
            Some((progress, "🔎 Пробую Firecrawl")),
            self.firecrawl_search(&v1_url, query, limit, recency),
        )
        .await
    }

    /// omp `web/public`-style fanout across multiple keyless engines for one
    /// query, deduplicating and ranking by cross-engine consensus, then best
    /// per-engine rank, keeping the longest snippet.
    ///
    /// # Errors
    ///
    /// Returns the last engine failure when every engine fails, or
    /// [`SearchFailure::Timeout`] when both fan-out deadlines expire.
    pub(crate) async fn public_web_search(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        if let Some(result) = self.direct_engine(query, limit, recency).await {
            return result;
        }
        let engines = [
            SearchProvider::Firecrawl,
            SearchProvider::DuckDuckGo,
            SearchProvider::Parallel,
            SearchProvider::Exa,
            SearchProvider::Startpage,
            SearchProvider::Mojeek,
            SearchProvider::Ecosia,
        ];
        let mut tasks = JoinSet::new();
        for (engine_idx, engine) in engines.into_iter().enumerate() {
            if self.is_engine_cooled_down(engine) {
                continue;
            }
            let client = self.clone();
            let owned_query = query.to_owned();
            let owned_recency = recency.map(str::to_owned);
            drop(tasks.spawn(async move {
                let res = client
                    .run_single_engine(engine, &owned_query, limit.max(8), owned_recency.as_deref())
                    .await;
                (engine_idx, res)
            }));
        }
        let mut engine_results: Vec<(usize, Vec<SearchHit>)> = Vec::new();
        let mut last_err = SearchFailure::Unavailable;
        let mut saw_ok = false;
        let (Some(soft), Some(hard)) = (
            time::Instant::now().checked_add(Duration::from_secs(
                config().search.public_soft_deadline_secs,
            )),
            time::Instant::now().checked_add(Duration::from_secs(
                config().search.public_hard_deadline_secs,
            )),
        ) else {
            tasks.abort_all();
            return Err(SearchFailure::Timeout);
        };
        loop {
            let deadline = if engine_results.iter().any(|(_, hits)| !hits.is_empty()) {
                soft
            } else {
                hard
            };
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match time::timeout(remaining, tasks.join_next()).await {
                Ok(Some(Ok((idx, Ok(hits))))) => {
                    saw_ok = true;
                    if !hits.is_empty() {
                        engine_results.push((idx, hits));
                    }
                }
                Ok(Some(Ok((_, Err(err))))) => last_err = err,
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
        tasks.abort_all();
        if engine_results.is_empty() {
            return if saw_ok {
                Ok(Vec::new())
            } else {
                Err(last_err)
            };
        }
        engine_results.sort_by_key(|(idx, _)| *idx);
        Ok(merge_public_hits(&engine_results, limit))
    }

    /// Runs the single selected engine when the provider is not a fan-out mode,
    /// returning `None` so the caller can fall back to the public fan-out.
    async fn direct_engine(
        &self,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Option<Result<Vec<SearchHit>, SearchFailure>> {
        match self.provider {
            SearchProvider::Auto | SearchProvider::Public => None,
            SearchProvider::Parallel => Some(
                self.parallel_mcp_search(&self.url, query, limit, recency)
                    .await,
            ),
            SearchProvider::Exa => Some(self.exa_mcp_search(&self.url, query, limit).await),
            SearchProvider::Firecrawl => Some(
                self.firecrawl_search(&self.url, query, limit, recency)
                    .await,
            ),
            SearchProvider::Tavily => {
                let key = self.tavily_key.as_deref()?;
                Some(
                    self.tavily_search(&self.url, key, query, limit, recency)
                        .await,
                )
            }
            SearchProvider::DuckDuckGo => {
                Some(self.ddg_search(&self.url, query, limit, recency).await)
            }
            SearchProvider::Startpage => Some(
                self.startpage_search(&self.url, query, limit, recency)
                    .await,
            ),
            SearchProvider::Mojeek => {
                Some(self.mojeek_search(&self.url, query, limit, recency).await)
            }
            SearchProvider::Ecosia => Some(self.ecosia_search(&self.url, query, limit).await),
        }
    }

    /// Parses an engine endpoint URL.
    ///
    /// # Errors
    ///
    /// Returns [`SearchFailure::Unavailable`] when the URL is invalid.
    fn endpoint(raw: &str) -> Result<Url, SearchFailure> {
        Url::parse(raw).map_err(|error| {
            tracing::warn!(%error, "search endpoint url is invalid");
            SearchFailure::Unavailable
        })
    }

    /// Runs one keyless engine against its default endpoint.
    ///
    /// # Errors
    ///
    /// Returns the engine failure when the request or parsing fails.
    async fn run_single_engine(
        &self,
        engine: SearchProvider,
        query: &str,
        limit: usize,
        recency: Option<&str>,
    ) -> Result<Vec<SearchHit>, SearchFailure> {
        match engine {
            SearchProvider::Firecrawl => {
                let url = Self::endpoint(DEFAULT_FIRECRAWL_URL)?;
                match self.firecrawl_search(&url, query, limit, recency).await {
                    Ok(hits) if !hits.is_empty() => Ok(hits),
                    _ if self.is_engine_cooled_down(SearchProvider::Firecrawl) => {
                        Err(SearchFailure::Unavailable)
                    }
                    _ => {
                        let v1 = Self::endpoint(DEFAULT_FIRECRAWL_V1_URL)?;
                        self.firecrawl_search(&v1, query, limit, recency).await
                    }
                }
            }
            SearchProvider::DuckDuckGo => {
                let url = Self::endpoint(DEFAULT_SEARCH_URL)?;
                self.ddg_search(&url, query, limit, recency).await
            }
            SearchProvider::Parallel => {
                let url = Self::endpoint(DEFAULT_PARALLEL_MCP_URL)?;
                self.parallel_mcp_search(&url, query, limit, recency).await
            }
            SearchProvider::Exa => {
                let url = Self::endpoint(DEFAULT_EXA_MCP_URL)?;
                self.exa_mcp_search(&url, query, limit).await
            }
            SearchProvider::Startpage => {
                let url = Self::endpoint(DEFAULT_STARTPAGE_URL)?;
                self.startpage_search(&url, query, limit, recency).await
            }
            SearchProvider::Mojeek => {
                let url = Self::endpoint(DEFAULT_MOJEEK_URL)?;
                self.mojeek_search(&url, query, limit, recency).await
            }
            SearchProvider::Ecosia => {
                let url = Self::endpoint(DEFAULT_ECOSIA_URL)?;
                self.ecosia_search(&url, query, limit).await
            }
            SearchProvider::Auto | SearchProvider::Public | SearchProvider::Tavily => {
                Err(SearchFailure::Unavailable)
            }
        }
    }

    /// Renders search hits as a plain-text report truncated to the configured size.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn web_search_with(
        &self,
        query: &str,
        recency: Option<&str>,
        limit: usize,
        progress: Option<&TurnProgress>,
    ) -> String {
        let bounded_limit = limit.clamp(1, 10);
        if let Some(writer) = progress {
            writer
                .begin(&format!("🔎 Ищу{}", tool_progress::query_suffix(query)))
                .await;
        }
        let hits = match self
            .search_hits_with_recency(query, bounded_limit, recency, progress)
            .await
        {
            Ok(hits) => hits,
            Err(SearchFailure::TooLarge) => return "Поиск вернул слишком большой ответ.".into(),
            Err(_) => return "Поиск недоступен.".into(),
        };
        if let Some(writer) = progress {
            writer.show("📚 Обрабатываю результаты поиска").await;
        }
        if hits.is_empty() {
            return "Ничего не найдено.".into();
        }
        let mut report = String::new();
        let result_chars = config().search.result_chars;
        for (index, hit) in hits.iter().enumerate() {
            tracing::trace!(snippet = %crate::sanitize_text(&hit.snippet), "hit");
            if writeln!(
                report,
                "{}. {}\n{}",
                index.saturating_add(1),
                hit.title,
                hit.url
            )
            .is_err()
            {
                break;
            }
            report.push_str(&hit.snippet);
            report.push_str("\n\n");
            if report.chars().count() > result_chars {
                break;
            }
        }
        report.chars().take(result_chars).collect()
    }
}

/// Human-readable provider name for a fallback progress line.
const fn provider_label(provider: SearchProvider) -> &'static str {
    match provider {
        SearchProvider::Auto => "auto",
        SearchProvider::Public => "public",
        SearchProvider::Parallel => "Parallel",
        SearchProvider::Exa => "Exa",
        SearchProvider::Firecrawl => "Firecrawl",
        SearchProvider::Tavily => "Tavily",
        SearchProvider::DuckDuckGo => "DuckDuckGo",
        SearchProvider::Startpage => "Startpage",
        SearchProvider::Mojeek => "Mojeek",
        SearchProvider::Ecosia => "Ecosia",
    }
}

/// Best hit for one deduplicated URL, with its cross-engine ranking data.
struct MergedPublicEntry {
    /// Winning hit fields.
    hit: SearchHit,
    /// Number of engines that returned the URL.
    engines: usize,
    /// Best rank the URL reached on any engine.
    best_rank: usize,
    /// Insertion order used as the final tie-breaker.
    order: usize,
}

/// Merges per-engine hits, deduplicating by URL and ranking by consensus.
pub(crate) fn merge_public_hits(
    engine_results: &[(usize, Vec<SearchHit>)],
    limit: usize,
) -> Vec<SearchHit> {
    let mut merged: HashMap<String, MergedPublicEntry> = HashMap::new();
    let mut order_seq = 0_usize;
    for (_, hits) in engine_results {
        for (rank, hit) in hits.iter().enumerate() {
            let key = public_dedup_key(&hit.url);
            match merged.entry(key) {
                Entry::Occupied(mut entry) => {
                    let existing = entry.get_mut();
                    existing.engines = existing.engines.saturating_add(1);
                    if rank < existing.best_rank {
                        existing.best_rank = rank;
                        if !hit.title.is_empty() {
                            existing.hit.title.clone_from(&hit.title);
                        }
                        existing.hit.url.clone_from(&hit.url);
                    }
                    if hit.snippet.chars().count() > existing.hit.snippet.chars().count() {
                        existing.hit.snippet.clone_from(&hit.snippet);
                    }
                }
                Entry::Vacant(entry) => {
                    let _: &mut MergedPublicEntry = entry.insert(MergedPublicEntry {
                        hit: hit.clone(),
                        engines: 1,
                        best_rank: rank,
                        order: order_seq,
                    });
                    order_seq = order_seq.saturating_add(1);
                }
            }
        }
    }
    let mut values: Vec<MergedPublicEntry> = merged.into_values().collect();
    values.sort_by(|left, right| {
        right
            .engines
            .cmp(&left.engines)
            .then(left.best_rank.cmp(&right.best_rank))
            .then(left.order.cmp(&right.order))
    });
    values
        .into_iter()
        .take(limit)
        .map(|merged_value| merged_value.hit)
        .collect()
}

/// Builds a normalized deduplication key from a result URL.
fn public_dedup_key(raw: &str) -> String {
    let Ok(url) = Url::parse(raw.trim()) else {
        return raw.trim().to_owned();
    };
    let host = url
        .host_str()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .strip_prefix("www.")
        .map_or_else(
            || url.host_str().unwrap_or_default().to_ascii_lowercase(),
            str::to_owned,
        );
    let mut path = url.path().to_owned();
    if path.len() > 1 && path.ends_with('/') {
        let _: Option<char> = path.pop();
    }
    let query = url
        .query()
        .map(|raw_query| format!("?{raw_query}"))
        .unwrap_or_default();
    format!("{host}{path}{query}")
}
