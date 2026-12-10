use crate::elapsed_ms;
use crate::prelude::*;

use crate::chat_client::ChatConfig;
use crate::chat_stub::ThinkingProgress;
use crate::chat_text::{is_bidi_or_control, strip_url_schemes, truncate_text};
use crate::research_attachments::{ResearchAttachment, select};
use crate::research_dossier::{Interrupted, fit_dossier};
use crate::research_progress::{
    answer_progress_text, progress_count_text, progress_start_text, tracker_progress_text,
};
use crate::research_registry::{ResearchJob, ResearchStatus};
use crate::search::{SearchClient, SearchFailure, SearchHit, clean_text};
use crate::torrent::{TorrentHit, search as search_torrents, wants_torrents};
use crate::torrent_parse::hit_snippet;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use tokio::sync::watch::Receiver;
use tokio::task::{Id, JoinError, JoinSet};

/// Suffix appended when the tracker pass fails.
const TRACKER_NOTE: &str = "\n[трекеры: часть источников недоступна]\n";

/// One search hit URL in display and canonical form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NormalizedUrl {
    /// URL as shown to the user: original query order, no tracking parameters.
    pub display: String,
    /// Deduplication key: sorted query parameters.
    pub canonical: String,
    /// Lower-case host without a leading `www.`.
    pub domain: String,
}

/// One deduplicated web or tracker source in the dossier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResearchSource {
    /// 1-based position in the dossier.
    pub id: usize,
    /// Display title.
    pub title: String,
    /// Display URL.
    pub url: String,
    /// Host used for grouping and display.
    pub domain: String,
    /// Sanitized snippet.
    pub snippet: String,
    /// 1-based query numbers that returned this URL.
    pub queries: Vec<usize>,
    /// Best (lowest) result position across queries.
    pub best_position: usize,
}

/// Result of one research pass.
pub(crate) struct ResearchOutcome {
    /// Tool-facing dossier text.
    pub result: String,
    /// Sources that survived ranking and truncation.
    pub sources: Vec<ResearchSource>,
    /// Number of executed queries.
    pub queries_used: usize,
    /// Files the reply attaches after the dossier.
    pub attachments: Vec<ResearchAttachment>,
}

/// Per-chat research state carried between turns.
#[derive(Default)]
pub(crate) struct ResearchState {
    /// Sources from the last pass.
    pub sources: Vec<ResearchSource>,
    /// Attachments from the last pass.
    pub attachments: Vec<ResearchAttachment>,
    /// Whether research ran for the current turn.
    pub used: bool,
    /// Whether the dossier was already announced.
    pub announced: bool,
}

/// Input of one research pass: the caller, the chat, the question, the
/// candidate queries and the live thought-cloud stub when the turn sent one.
pub(crate) struct ResearchRequest<'request> {
    /// Whether the caller is the bot owner.
    pub owner: bool,
    /// Author of the request.
    pub user_id: UserId,
    /// Chat the request belongs to.
    pub chat_id: ChatId,
    /// Raw question from the model.
    pub question: &'request str,
    /// Queries the model proposed.
    pub raw_queries: &'request [String],
    /// Maximum searches this reply may spend.
    pub budget: usize,
    /// Stub writer of the turn, when the chat enabled the stub.
    pub progress: Option<&'request ThinkingProgress>,
}

/// Validated research input: the normalized question, the queries kept by the
/// caps and the count of queries the caps dropped.
struct ResearchPlan {
    /// Normalized question.
    question: String,
    /// Queries that survived validation and the cap.
    queries: Vec<String>,
    /// Number of queries this pass will run.
    execute: usize,
    /// Number of queries dropped by the caps.
    truncated_queries: usize,
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "the research impl is split at this module boundary: its helpers live here"
)]
impl ChatConfig {
    /// Validates input, applies the cooldown, and runs up to `budget` searches.
    ///
    /// # Errors
    ///
    /// Returns an error when the question, queries or budget are invalid, the
    /// cooldown is active, or the research job cannot start.
    pub(crate) async fn research(
        &self,
        request: ResearchRequest<'_>,
    ) -> Result<ResearchOutcome, String> {
        let ResearchRequest {
            owner,
            user_id,
            chat_id,
            question,
            raw_queries,
            budget,
            progress,
        } = request;
        let plan = validate_research_request(question, raw_queries, budget)?;
        tracing::info!(queries = plan.execute, "research plan");
        if !owner {
            self.begin_research(user_id).await?;
        }
        let job = self
            .research_registry
            .start(chat_id, user_id, &plan.question, plan.execute)
            .await?;
        tracing::debug!(
            research_id = job.id(),
            chat_id = chat_id.0,
            queries = plan.execute,
            "research started"
        );
        Ok(self.run_research_plan(plan, job, progress).await)
    }

    /// Runs the validated research plan and assembles its outcome.
    async fn run_research_plan(
        &self,
        plan: ResearchPlan,
        job: ResearchJob<'_>,
        progress: Option<&ThinkingProgress>,
    ) -> ResearchOutcome {
        let research_started = time::Instant::now();
        let (result, sources, attachments) = collect_research(
            Arc::clone(&self.search),
            &plan.question,
            plan.queries.get(..plan.execute).unwrap_or_default(),
            plan.truncated_queries,
            Duration::from_secs(config().research.timeout_secs),
            Some(job),
            progress,
        )
        .await;
        tracing::info!(
            sources = sources.len(),
            attachments = attachments.len(),
            elapsed_ms = elapsed_ms(research_started),
            "research done"
        );
        ResearchOutcome {
            result,
            sources,
            queries_used: plan.execute,
            attachments,
        }
    }

    /// Enforces the per-user research cooldown.
    ///
    /// # Errors
    ///
    /// Returns an error when the user researched within the cooldown window.
    async fn begin_research(&self, user_id: UserId) -> Result<(), String> {
        let mut last = self.last_research.lock().await;
        let now = time::Instant::now();
        if last
            .get(&user_id)
            .is_some_and(|previous| now.duration_since(*previous) < self.research_cooldown)
        {
            return Err("ресерч не чаще раза в 20 секунд".into());
        }
        if last.len() > 1024 {
            last.retain(|_, previous| now.duration_since(*previous) < self.research_cooldown);
        }
        let _: Option<time::Instant> = last.insert(user_id, now);
        drop(last);
        Ok(())
    }
}

/// Normalizes the question and validates the query list and budget.
///
/// # Errors
///
/// Returns an error when the question, query set or budget is invalid.
fn validate_research_request(
    question: &str,
    raw_queries: &[String],
    budget: usize,
) -> Result<ResearchPlan, String> {
    let normalized_question = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let question_max_chars = config().research.question_max_chars;
    if normalized_question.is_empty() || normalized_question.chars().count() > question_max_chars {
        return Err(format!("нужен вопрос до {question_max_chars} символов"));
    }
    let (queries, dropped_queries) = validate_research_queries(raw_queries)?;
    if budget < config().research.min_queries {
        return Err("лимит поиска на ответ".into());
    }
    let execute = queries.len().min(budget);
    let truncated_queries = dropped_queries.saturating_add(queries.len().saturating_sub(execute));
    Ok(ResearchPlan {
        question: normalized_question,
        queries,
        execute,
        truncated_queries,
    })
}

/// Runs the search queries and renders the dossier with attachments.
pub(crate) async fn collect_research(
    client: Arc<SearchClient>,
    question: &str,
    queries: &[String],
    truncated_queries: usize,
    timeout: Duration,
    job: Option<ResearchJob<'_>>,
    progress: Option<&ThinkingProgress>,
) -> (String, Vec<ResearchSource>, Vec<ResearchAttachment>) {
    if let Some(writer) = progress {
        writer.show(&progress_start_text(queries)).await;
    }
    let (results, status, remaining) =
        run_search_pass(&client, queries, timeout, job.as_ref(), progress).await;
    let (completed_queries, sources_collected) = research_progress(&results);
    let interrupted = (status != ResearchStatus::Completed)
        .then(|| Interrupted::new(completed_queries, queries.len(), sources_collected));
    let (by_key, failures) = merge_search_results(results);
    let (torrent_hits, tracker_failed) =
        tracker_pass(question, queries, remaining, interrupted.as_ref(), progress).await;
    if by_key.is_empty() && torrent_hits.is_empty() {
        let result = empty_dossier(
            interrupted.as_ref(),
            queries,
            failures.len(),
            tracker_failed,
        );
        finish_job(job, status, completed_queries, 0).await;
        if let Some(writer) = progress {
            writer.show_final(&answer_progress_text()).await;
        }
        return (result, Vec::new(), Vec::new());
    }
    let (sources, hidden_sources) = ranked_sources(by_key, &torrent_hits);
    let (mut dossier, displayed) = fit_dossier(
        question,
        queries,
        &sources,
        &failures,
        truncated_queries,
        hidden_sources,
        interrupted.as_ref(),
    );
    if tracker_failed {
        dossier.push_str(TRACKER_NOTE);
    }
    let shown_hits: Vec<TorrentHit> = torrent_hits
        .iter()
        .filter(|hit| displayed.iter().any(|source| source.url == hit.page_url))
        .cloned()
        .collect();
    let attachments = select(&displayed, &shown_hits, config().research.max_attachments);
    let sources_total = sources.len();
    finish_job(job, status, completed_queries, sources_total).await;
    if let Some(writer) = progress {
        writer.show_final(&answer_progress_text()).await;
    }
    (dossier, sources, attachments)
}

/// Runs the queries within the pass deadline and records their outcomes.
///
/// Returns the search budget left unspent, which becomes the tracker window;
/// progress edits do not count against it.
pub(crate) async fn run_search_pass(
    client: &Arc<SearchClient>,
    queries: &[String],
    timeout: Duration,
    job: Option<&ResearchJob<'_>>,
    progress: Option<&ThinkingProgress>,
) -> (
    Vec<(usize, Result<Vec<SearchHit>, SearchFailure>)>,
    ResearchStatus,
    Duration,
) {
    let mut tasks = JoinSet::new();
    let mut task_indices = HashMap::new();
    let results_per_query = config().research.results_per_query;
    for (index, query) in queries.iter().cloned().enumerate() {
        let task_client = Arc::clone(client);
        let handle = tasks.spawn(async move {
            (
                index,
                task_client
                    .public_web_search(&query, results_per_query, None)
                    .await,
            )
        });
        let _: Option<usize> = task_indices.insert(handle.id(), index);
    }
    let mut completed = vec![false; queries.len()];
    let mut results = Vec::new();
    let mut receiver = job.map(ResearchJob::receiver);
    let mut remaining = timeout;
    #[expect(
        clippy::integer_division_remainder_used,
        reason = "tokio::select! expansion uses modulo on an internal counter"
    )]
    let collected = async {
        loop {
            // Only waiting for queries spends the pass budget: the progress
            // edits below are not search time and must not shorten it.
            let waited_at = time::Instant::now();
            let joined = match receiver.as_mut() {
                Some(cancel_receiver) => tokio::select! {
                    awaited = time::timeout(remaining, tasks.join_next()) => match awaited {
                        Ok(joined) => joined,
                        Err(_) => return Err(ResearchStatus::TimedOut),
                    },
                    () = wait_cancel(cancel_receiver) => return Err(ResearchStatus::Canceled),
                },
                None => match time::timeout(remaining, tasks.join_next()).await {
                    Ok(joined) => joined,
                    Err(_) => return Err(ResearchStatus::TimedOut),
                },
            };
            remaining = remaining.saturating_sub(waited_at.elapsed());
            let Some(task_result) = joined else {
                return Ok(());
            };
            record_research_task(task_result, &task_indices, &mut completed, &mut results);
            if job.is_some() || progress.is_some() {
                let (done, sources) = research_progress(&results);
                if let Some(active_job) = job {
                    active_job.progress(done, sources).await;
                }
                if let Some(writer) = progress {
                    writer
                        .show(&progress_count_text(done, queries.len(), sources))
                        .await;
                }
            }
        }
    }
    .await;
    let status = match collected {
        Ok(()) => ResearchStatus::Completed,
        Err(status) => status,
    };
    if status != ResearchStatus::Completed {
        tasks.abort_all();
        while let Some(joined) = tasks.join_next().await {
            record_research_task(joined, &task_indices, &mut completed, &mut results);
        }
    }
    for (index, done) in completed.iter().enumerate() {
        if !done {
            results.push((index, Err(SearchFailure::Canceled)));
        }
    }
    results.sort_by_key(|(index, _)| *index);
    (results, status, remaining)
}

/// Merges per-query hits into deduplicated sources and records failures.
fn merge_search_results(
    results: Vec<(usize, Result<Vec<SearchHit>, SearchFailure>)>,
) -> (HashMap<String, ResearchSource>, Vec<(usize, SearchFailure)>) {
    let mut failures = Vec::new();
    let mut by_key: HashMap<String, ResearchSource> = HashMap::new();
    for (index, result) in results {
        let query_number = index.saturating_add(1);
        match result {
            Ok(hits) => {
                tracing::debug!(
                    query = query_number,
                    hits = hits.len(),
                    "research query hits"
                );
                for (position, hit) in hits.into_iter().enumerate() {
                    let Some((key, source)) = research_source(&hit, query_number, position) else {
                        continue;
                    };
                    match by_key.entry(key) {
                        Entry::Occupied(mut entry) => {
                            let existing = entry.get_mut();
                            if !existing.queries.contains(&query_number) {
                                existing.queries.push(query_number);
                            }
                            existing.best_position = existing.best_position.min(position);
                            if existing.snippet.is_empty() && !source.snippet.is_empty() {
                                existing.snippet = source.snippet;
                            }
                            if existing.title == existing.domain && source.title != source.domain {
                                existing.title = source.title;
                            }
                        }
                        Entry::Vacant(entry) => {
                            let _inserted = entry.insert(source);
                        }
                    }
                }
            }
            Err(failure) => {
                tracing::debug!(query = query_number, failure = ?failure, "research query failed");
                failures.push((query_number, failure));
            }
        }
    }
    (by_key, failures)
}

/// Runs the tracker pass when the question asks for media and time remains.
///
/// `remaining` is the search budget `run_search_pass` left unspent, so slow
/// progress edits never shrink the tracker window.
async fn tracker_pass(
    question: &str,
    queries: &[String],
    remaining: Duration,
    interrupted: Option<&Interrupted>,
    progress: Option<&ThinkingProgress>,
) -> (Vec<TorrentHit>, bool) {
    if interrupted.is_some() || !wants_torrents(question, queries) {
        return (Vec::new(), false);
    }
    let tracker_query = queries.first().map_or(question, String::as_str);
    let bounded_query = truncate_text(tracker_query.trim(), config().research.query_max_chars);
    if let Some(writer) = progress {
        writer.show(&tracker_progress_text()).await;
    }
    match time::timeout(
        remaining,
        search_torrents(&bounded_query, config().research.torrent_hits),
    )
    .await
    {
        Ok(found) => (found.hits, found.failed),
        Err(_) => (Vec::new(), true),
    }
}

/// Reply text for a pass that produced no sources.
fn empty_dossier(
    interrupted: Option<&Interrupted>,
    queries: &[String],
    failures: usize,
    tracker_failed: bool,
) -> String {
    let mut result = match interrupted {
        Some(partial) => partial.header(),
        None if !queries.is_empty() && failures == queries.len() => "поиск недоступен".to_owned(),
        None => "ничего не найдено".to_owned(),
    };
    if tracker_failed {
        result.push_str(TRACKER_NOTE);
    }
    result
}

/// Orders sources by query coverage and position, then appends tracker rows.
fn ranked_sources(
    by_key: HashMap<String, ResearchSource>,
    torrent_hits: &[TorrentHit],
) -> (Vec<ResearchSource>, usize) {
    let mut sources: Vec<ResearchSource> = by_key.into_values().collect();
    sources.sort_by(|left, right| {
        right
            .queries
            .len()
            .cmp(&left.queries.len())
            .then(left.best_position.cmp(&right.best_position))
            .then(left.url.cmp(&right.url))
    });
    let max_sources = config().research.max_sources;
    let hidden_sources = sources.len().saturating_sub(max_sources);
    sources.truncate(max_sources);
    sources.extend(torrent_sources(torrent_hits));
    for (index, source) in sources.iter_mut().enumerate() {
        source.id = index.saturating_add(1);
        source.queries.sort_unstable();
        source.queries.dedup();
    }
    (sources, hidden_sources)
}

/// Tracker rows are dossier sources without a query number: `queries` stays
/// empty and the renderer labels them as tracker finds instead of `qN`.
fn torrent_sources(hits: &[TorrentHit]) -> Vec<ResearchSource> {
    hits.iter()
        .enumerate()
        .map(|(position, hit)| {
            let domain = normalize_url(&hit.page_url)
                .map_or_else(|| hit.provider.to_owned(), |normalized| normalized.domain);
            ResearchSource {
                id: 0,
                title: sanitize_research_text(&hit.title, config().research.title_chars),
                url: hit.page_url.clone(),
                domain,
                snippet: sanitize_research_text(&hit_snippet(hit), config().research.snippet_chars),
                queries: Vec::new(),
                best_position: position,
            }
        })
        .collect()
}

/// Terminal state is recorded even when the pass was canceled or timed out:
/// `ResearchJob::finish` keeps the earlier `canceled` status set by
/// `research_cancel` and only fills in the final counts.
async fn finish_job(
    job: Option<ResearchJob<'_>>,
    status: ResearchStatus,
    completed_queries: usize,
    sources: usize,
) {
    if let Some(finished_job) = job {
        finished_job
            .finish(status, completed_queries, sources)
            .await;
    }
}

/// Waits until the job is canceled, ignoring the watch result.
async fn wait_cancel(receiver: &mut Receiver<bool>) {
    drop(receiver.wait_for(|canceled| *canceled).await);
}

/// Completed queries and distinct source URLs gathered so far; the running
/// pass publishes both to the registry after every finished query.
fn research_progress(results: &[(usize, Result<Vec<SearchHit>, SearchFailure>)]) -> (usize, usize) {
    let mut done = 0_usize;
    let mut seen = HashSet::new();
    for (_, result) in results {
        let Ok(hits) = result else {
            continue;
        };
        done = done.saturating_add(1);
        for hit in hits {
            if let Some(normalized) = normalize_url(&hit.url) {
                let _: bool = seen.insert(normalized.canonical);
            }
        }
    }
    (done, seen.len())
}

/// Records one joined search task, mapping a join error to its query index.
fn record_research_task(
    joined: Result<(usize, Result<Vec<SearchHit>, SearchFailure>), JoinError>,
    task_indices: &HashMap<Id, usize>,
    completed: &mut [bool],
    results: &mut Vec<(usize, Result<Vec<SearchHit>, SearchFailure>)>,
) {
    match joined {
        Ok((index, result)) => {
            if let Some(done) = completed.get_mut(index) {
                *done = true;
            }
            results.push((index, result));
        }
        Err(error) => {
            if let Some(index) = task_indices.get(&error.id()).copied()
                && let Some(done) = completed.get_mut(index)
                && !*done
            {
                *done = true;
                results.push((index, Err(SearchFailure::Canceled)));
            }
        }
    }
}

/// Normalizes, deduplicates and caps the requested queries.
///
/// The returned count is the number of queries dropped by the cap.
///
/// # Errors
///
/// Returns an error when fewer than the configured minimum remain.
fn validate_research_queries(raw: &[String]) -> Result<(Vec<String>, usize), String> {
    let query_min_chars = config().research.query_min_chars;
    let query_max_chars = config().research.query_max_chars;
    let max_queries = config().research.max_queries;
    let mut seen = HashSet::new();
    let mut queries = Vec::new();
    for candidate in raw {
        let query = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
        let length = query.chars().count();
        if !(query_min_chars..=query_max_chars).contains(&length) {
            continue;
        }
        let key = query.to_lowercase();
        if seen.insert(key) {
            queries.push(query);
        }
    }
    if queries.len() < config().research.min_queries {
        return Err("нужно 2-4 разных запроса".into());
    }
    let dropped = queries.len().saturating_sub(max_queries);
    queries.truncate(max_queries);
    Ok((queries, dropped))
}

/// Builds a source from a hit, or `None` when the URL is unusable.
fn research_source(
    hit: &SearchHit,
    query: usize,
    position: usize,
) -> Option<(String, ResearchSource)> {
    let normalized = normalize_url(&hit.url)?;
    let title = sanitize_research_text(&hit.title, config().research.title_chars);
    let display_title = if title.is_empty() {
        normalized.domain.clone()
    } else {
        title
    };
    let snippet = sanitize_research_text(&hit.snippet, config().research.snippet_chars);
    Some((
        normalized.canonical.clone(),
        ResearchSource {
            id: 0,
            title: display_title,
            url: normalized.display,
            domain: normalized.domain,
            snippet,
            queries: vec![query],
            best_position: position,
        },
    ))
}

/// Canonical form for deduplication and a display form for the user.
///
/// Query
/// parameters keep their original order in `display`; only `canonical` sorts
/// them. Tracking parameters are removed case-insensitively.
pub(crate) fn normalize_url(raw: &str) -> Option<NormalizedUrl> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_fragment(None);
    if matches!(
        (url.scheme(), url.port()),
        ("http", Some(80)) | ("https", Some(443))
    ) {
        url.set_port(None).ok()?;
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (key, value) in url.query_pairs() {
        if is_tracking_parameter(&key) {
            continue;
        }
        let pair = (key.into_owned(), value.into_owned());
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }
    url.set_query(None);
    if !pairs.is_empty() {
        let mut query = url.query_pairs_mut();
        for (key, value) in &pairs {
            let _appended = query.append_pair(key, value);
        }
    }
    let display = url.to_string();
    if display.chars().count() > config().research.url_max_chars {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let domain = host
        .strip_prefix("www.")
        .filter(|rest| rest.contains('.'))
        .unwrap_or(host.as_str())
        .to_owned();
    let mut canonical = url;
    let mut sorted = pairs;
    sorted.sort();
    canonical.set_query(None);
    if !sorted.is_empty() {
        let mut query = canonical.query_pairs_mut();
        for (key, value) in &sorted {
            let _appended = query.append_pair(key, value);
        }
    }
    Some(NormalizedUrl {
        display,
        canonical: canonical.to_string(),
        domain,
    })
}

/// Reports whether a query parameter is a known tracking parameter.
fn is_tracking_parameter(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    lowered.starts_with("utm_")
        || matches!(
            lowered.as_str(),
            "fbclid" | "gclid" | "yclid" | "mc_cid" | "mc_eid" | "igshid"
        )
}

/// Removes markup, decodes HTML entities, strips bidi/control characters,
/// neutralizes citation brackets and mentions, and cuts on a word boundary.
pub(crate) fn sanitize_research_text(raw: &str, max_chars: usize) -> String {
    let raw_limit = max_chars.saturating_mul(8).max(512);
    let bounded = truncate_text(raw, raw_limit);
    let cleaned = clean_text(&bounded);
    let mut text = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        if is_bidi_or_control(ch) {
            continue;
        }
        match ch {
            '[' => text.push('('),
            ']' => text.push(')'),
            '@' => text.push(' '),
            _ => text.push(ch),
        }
    }
    let stripped = strip_url_schemes(&text);
    truncate_text(
        &stripped.split_whitespace().collect::<Vec<_>>().join(" "),
        max_chars,
    )
}
