use crate::prelude::*;
use crate::prompts::{COMMUNICATION_GUIDE, FEATURE_TITLE_PROMPT, SYNTHESIS_PROMPT, SYSTEM_PROMPT};
use crate::retry::{AttemptCtx, AttemptFailure, Category};
use crate::retryable;
use crate::search::{SearchClient, SearchProvider};
use crate::{
    CompleteError, Completion, CompletionRequest, LlmSettings, PythonQuota, PythonSandboxSettings,
    ReasoningJudge, ReasoningMode, ResearchRegistry, TitleResult, ToolRegistry, Usage,
};
use crate::{llm_request_built, llm_response};
use serde_json::json;
use tokio::sync::{Mutex, OwnedSemaphorePermit};

use crate::attachment_image::{AttachmentFetcher, HttpAttachmentFetcher};
use crate::chat_attention::{self, AttentionState, BranchRelation, BranchScope, ReplyReceipt};
use crate::chat_embeddings;
use crate::chat_profile::ProfileCache;
use crate::chat_selector_store;
use crate::chat_stub::TurnProgress;
use crate::chat_urls::RecentUrls;
use crate::qdrant::QdrantClient;
use std::sync::Mutex as StdMutex;

/// A self-improvement proposal awaiting its generated issue title.
#[derive(Clone)]
pub(crate) struct FeatureProposal {
    /// Directory holding the proposal's research documents.
    pub dir: PathBuf,
    /// User who owns the proposal.
    pub owner_id: UserId,
}

/// Shared client state that serves every chat turn.
#[derive(Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag gates an independent chat subsystem"
)]
pub(crate) struct ChatConfig {
    /// OpenAI-compatible base URL; requests append `/chat/completions`.
    pub base_url: Url,
    /// Rendered system prompt shared by all turns.
    pub system_prompt: Arc<str>,
    /// Bearer token for the LLM endpoint.
    pub api_key: String,
    /// Model name sent in every request body.
    pub model: String,
    /// Search backend behind the `web_search` tool.
    pub search: Arc<SearchClient>,
    /// Tools exposed to the model.
    pub tools: ToolRegistry,
    /// HTTP client used for LLM requests.
    pub http: reqwest::Client,
    /// Bounds the number of in-flight LLM requests.
    pub requests: Arc<Semaphore>,
    /// Last reply time per user, used to pace replies.
    pub last_reply: Arc<Mutex<HashMap<UserId, time::Instant>>>,
    /// Last research time per user, used to gate the research tool.
    pub last_research: Arc<Mutex<HashMap<UserId, time::Instant>>>,
    /// Research dossiers keyed by turn.
    pub research_registry: Arc<ResearchRegistry>,
    /// Branch, initiative, and addressed-stop state.
    pub attention: Arc<Mutex<AttentionState>>,
    /// Recently seen URLs per chat, used by `read_url`.
    pub recent_urls: Arc<Mutex<HashMap<ChatId, RecentUrls>>>,
    /// Sender profiles used for display names.
    pub profile_cache: Arc<Mutex<ProfileCache>>,
    /// Minimum delay between research runs for one user.
    pub research_cooldown: Duration,
    /// Root of the checked-out repository the agent may inspect.
    pub code_dir: PathBuf,
    /// The one seam through which an attachment download leaves the process; a
    /// test swaps it so no case depends on a reachable host.
    pub attachment_fetcher: Arc<dyn AttachmentFetcher>,
    /// Effort classifier applied to `auto` turns.
    pub judge: Arc<ReasoningJudge>,
    /// Per-user and per-chat Python sandbox cooldowns.
    pub python_quota: Arc<Mutex<PythonQuota>>,
    /// Sandbox client settings for this chat client (overridable in tests).
    pub python_sandbox: PythonSandboxSettings,
    /// Whether the operator enabled the python sandbox for this client.
    pub python_enabled: bool,
    /// Read-only vector index used by proactive recall when configured.
    pub qdrant: Option<QdrantClient>,
    /// Whether ordinary turns run proactive history recall.
    pub proactive_recall: bool,
    /// Whether embeddings are configured for recall.
    pub embeddings_enabled: bool,
    /// Whether explicit chat search uses the selector path.
    pub chat_search_selector: bool,
    /// Dedicated selector collection client when configured.
    pub selector_qdrant: Option<QdrantClient>,
}

impl ChatConfig {
    /// Builds the production client from the loaded settings.
    pub(crate) fn new(
        base_url: Url,
        api_key: String,
        model: String,
        search_url: Url,
        search_provider: SearchProvider,
        tavily_key: Option<String>,
    ) -> Self {
        let settings = config();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(settings.llm.request_timeout_secs))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        // Never follow redirects for search: the target host is fixed and a
        // redirect must not become a request to an internal service.
        let search_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(settings.search.http_timeout_secs))
            .redirect(Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let system_prompt: Arc<str> =
            Arc::from(format!("{COMMUNICATION_GUIDE}\n\n---\n\n{SYSTEM_PROMPT}"));
        let judge = Arc::new(ReasoningJudge {
            mode: ReasoningMode::from_settings(&settings.llm),
            classifier: None,
            slots: None,
        });
        let qdrant = QdrantClient::from_config();
        let selector_qdrant = chat_selector_store::selector_client_from_config();
        let proactive_recall = settings.memory.proactive_recall;
        let embeddings_enabled = chat_embeddings::enabled();
        let chat_search_selector = settings.memory.chat_search_selector;
        Self {
            base_url,
            system_prompt,
            api_key,
            model,
            search: Arc::new(SearchClient {
                url: search_url,
                provider: search_provider,
                tavily_key,
                http: search_http,
                engine_cooldowns: Arc::new(StdMutex::new(HashMap::new())),
            }),
            tools: ToolRegistry::builtin(),
            http,
            requests: Arc::new(Semaphore::new(settings.chat.concurrency)),
            last_reply: Arc::new(Mutex::new(HashMap::new())),
            last_research: Arc::new(Mutex::new(HashMap::new())),
            research_registry: Arc::new(ResearchRegistry::from_config()),
            attention: Arc::new(Mutex::new(AttentionState::default())),
            recent_urls: Arc::new(Mutex::new(HashMap::new())),
            profile_cache: Arc::new(Mutex::new(ProfileCache::default())),
            research_cooldown: Duration::from_secs(settings.research.cooldown_secs),
            code_dir: PathBuf::from(&settings.paths.code_dir),
            attachment_fetcher: Arc::new(HttpAttachmentFetcher),
            judge,
            python_quota: Arc::new(Mutex::new(PythonQuota::default())),
            python_sandbox: settings.python_sandbox.clone(),
            python_enabled: settings.python_sandbox.enabled,
            qdrant,
            proactive_recall,
            embeddings_enabled,
            chat_search_selector,
            selector_qdrant,
        }
    }

    /// Enables the `auto` classifier. Production attaches it once from the
    /// loaded settings; a chat config without it keeps the policy default, which
    /// also keeps the test suite off the network.
    pub(crate) fn with_reasoning_classifier(self, settings: &LlmSettings) -> Self {
        self.with_classifier(ReasoningJudge::from_settings(settings))
    }

    /// The testable half of the attachment seam: it takes an already built
    /// judge and never reads the environment or the global config.
    pub(crate) fn with_classifier(mut self, judge: ReasoningJudge) -> Self {
        self.judge = Arc::new(judge);
        self
    }

    /// A cheap handle a turn can move into a spawned task: it carries only the
    /// mode, the client and the semaphore, never the tool registry or the pool.
    pub(crate) fn judge(&self) -> Arc<ReasoningJudge> {
        Arc::clone(&self.judge)
    }

    /// Takes a permit for one in-flight LLM request; `None` when the pool closed.
    pub(crate) async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.requests).acquire_owned().await.ok()
    }

    /// Spaces replies of one user by `chat.cooldown_ms` instead of dropping a
    /// quick follow-up question.
    pub(crate) async fn pace(&self, user_id: UserId) {
        loop {
            let cooldown = Duration::from_millis(config().chat.cooldown_ms);
            let max_entries = config().chat.max_pace_entries;
            let wait = {
                let mut last = self.last_reply.lock().await;
                let now = time::Instant::now();
                let wait = last
                    .get(&user_id)
                    .map(|previous| cooldown.saturating_sub(now.duration_since(*previous)))
                    .unwrap_or_default();
                if wait.is_zero() {
                    if last.len() > max_entries {
                        last.retain(|_, previous| now.duration_since(*previous) < cooldown);
                    }
                    let _: Option<time::Instant> = last.insert(user_id, now);
                }
                wait
            };
            if wait.is_zero() {
                return;
            }
            time::sleep(wait).await;
        }
    }

    /// Full URL of the chat-completions endpoint derived from `base_url`.
    fn endpoint(&self) -> Url {
        let mut url = self.base_url.clone();
        url.set_path(&format!(
            "{}/chat/completions",
            url.path().trim_end_matches('/')
        ));
        url
    }

    /// One model call with no tools, for the internal title generator and the
    /// inline answer (which has no chat context and no tool rounds).
    ///
    /// # Errors
    ///
    /// Returns the request failure rendered with its debug form.
    pub(crate) async fn one_shot(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<Completion, String> {
        let msgs = [
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user}),
        ];
        let mut req = CompletionRequest::new(&msgs, true, max_tokens).without_reasoning();
        req.temperature = 0.2_f64;
        self.complete_with(&req, false, false)
            .await
            .map_err(|error| format!("request: {error:?}"))
    }

    /// The GitHub issue title is written by the owner's approval, because the
    /// host orchestrator that creates the issue stays agent-free.
    pub(crate) async fn feature_title(&self, goal: &str) -> TitleResult {
        let user = format!("заявка:\n{goal}");
        let completion = match self
            .one_shot(
                FEATURE_TITLE_PROMPT,
                &user,
                config().chat.feature_title_max_tokens,
            )
            .await
        {
            Ok(completion) => completion,
            Err(reason) => {
                return TitleResult {
                    title: Err(reason),
                    usage: None,
                };
            }
        };
        let usage = completion.usage;
        let raw = completion
            .message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let line = raw
            .lines()
            .map(str::trim)
            .find(|line_text| !line_text.is_empty())
            .unwrap_or("");
        if line.is_empty() {
            return TitleResult {
                title: Err("empty".into()),
                usage,
            };
        }
        let title = line
            .trim_matches(|ch: char| ch.is_whitespace() || "\"'«»`*#".contains(ch))
            .trim_end_matches(['.', '!', '?', ':', ';', ','])
            .trim();
        let mut short: String = title.chars().take(70).collect();
        if title.chars().count() > 70
            && let Some(cut) = short.rfind(' ')
        {
            short.truncate(cut);
        }
        let trimmed = short.trim().to_owned();
        let final_title = if trimmed.is_empty() {
            Err("empty".to_owned())
        } else {
            Ok(trimmed)
        };
        TitleResult {
            title: final_title,
            usage,
        }
    }

    /// Sends one request, retrying without tools and with reasoning when the host rejects them.
    ///
    /// # Errors
    ///
    /// Returns the transport, timeout, status or payload failure of the last attempt.
    pub(crate) async fn complete(
        &self,
        request: &CompletionRequest<'_>,
    ) -> Result<Completion, CompleteError> {
        match self.complete_with(request, true, request.reasoning).await {
            Err(CompleteError::Rejected) if self.judge.mode.is_configured() => {
                let mut fallback = *request;
                fallback.reasoning = true;
                match self.complete_with(&fallback, true, false).await {
                    Err(CompleteError::Rejected) => {
                        self.complete_with(&fallback, false, false).await
                    }
                    other => other,
                }
            }
            Err(CompleteError::Rejected) => self.complete_with(request, false, false).await,
            other => other,
        }
    }

    /// One model call with the requested tool and reasoning switches.
    ///
    /// # Errors
    ///
    /// Returns the transport, timeout, status or payload failure of the last attempt.
    #[tracing::instrument(skip_all, fields(model = %self.model, max_tokens = request.max_tokens, tools = with_tools, reasoning = with_reasoning))]
    pub(crate) async fn complete_with(
        &self,
        request: &CompletionRequest<'_>,
        with_tools: bool,
        with_reasoning: bool,
    ) -> Result<Completion, CompleteError> {
        let per_attempt = Duration::from_secs(config().llm.request_timeout_secs);
        let attempts = config().retry.llm.attempts;
        let now = time::Instant::now();
        let deadline = now
            .checked_add(per_attempt.saturating_mul(attempts))
            .unwrap_or(now);
        let body = completion_body(self, request, with_tools, with_reasoning).to_string();
        llm_request_built(request.messages.len(), body.len(), request.temperature);
        completion_once(deadline, self, &body, with_reasoning, per_attempt)
            .await
            .map_err(|failure| failure.error)
    }

    /// Runs the `web_search` tool against the configured providers.
    pub(crate) async fn web_search_with(
        &self,
        query: &str,
        recency: Option<&str>,
        limit: usize,
        progress: Option<&TurnProgress>,
    ) -> String {
        self.search
            .web_search_with(query, recency, limit, progress)
            .await
    }

    /// Records one confirmed delivered reply and returns whether it was accepted.
    pub(crate) async fn record_reply(&self, receipt: ReplyReceipt) -> bool {
        chat_attention::record_reply(self, receipt).await
    }

    /// Resolves a message against live exchanges in its scope.
    pub(crate) async fn branch_relation(
        &self,
        scope: BranchScope,
        sender: Option<UserId>,
        explicit_bot_reply: Option<MessageId>,
    ) -> BranchRelation {
        chat_attention::branch_relation(self, scope, sender, explicit_bot_reply).await
    }

    /// Whether a same-speaker initiative reply is still open to clarification.
    pub(crate) async fn initiative_clarification_active(
        &self,
        scope: BranchScope,
        sender: Option<UserId>,
    ) -> bool {
        chat_attention::initiative_clarification_active(self, scope, sender).await
    }

    /// Forgets follow-up exchanges and clarification windows in `scope`.
    pub(crate) async fn clear_followup(&self, scope: BranchScope) {
        chat_attention::clear_followup(self, scope).await;
    }

    /// Forgets `speaker`'s exchange and clarification window in `scope`.
    pub(crate) async fn clear_followup_for(&self, scope: BranchScope, speaker: Option<UserId>) {
        chat_attention::clear_followup_for(self, scope, speaker).await;
    }

    /// Whether `scope` has a live continuation branch.
    pub(crate) async fn followup_active(&self, scope: BranchScope) -> bool {
        chat_attention::followup_active(self, scope).await
    }

    /// Records an addressed stop and clears only that speaker's exchange in `scope`.
    pub(crate) async fn record_stop_at(
        &self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
    ) {
        chat_attention::record_stop_at(self, scope, sender, now).await;
    }

    /// Clears an old stop while retaining its stale-completion barrier.
    pub(crate) async fn clear_stop_before(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        before: time::Instant,
    ) {
        chat_attention::clear_stop_before(self, chat_id, sender, before).await;
    }

    /// Reads the stop and initiative timers without mutating them.
    pub(crate) async fn attention_status(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> chat_attention::AttentionStatus {
        chat_attention::attention_status(self, chat_id, sender, now).await
    }

    /// Atomically claims the group's unsolicited-intervention slot.
    pub(crate) async fn claim_initiative_at(
        &self,
        chat_id: ChatId,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> bool {
        chat_attention::claim_initiative_at(self, chat_id, sender, now).await
    }

    /// Records a standalone `@peer` ping for `(scope, sender)`.
    pub(crate) async fn record_peer_ping_at(
        &self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
    ) {
        chat_attention::record_peer_ping_at(self, scope, sender, now).await;
    }

    /// Consumes and returns whether `(scope, sender)` has an active `@peer` ping.
    pub(crate) async fn take_peer_ping_at(
        &self,
        scope: BranchScope,
        sender: Option<UserId>,
        now: time::Instant,
    ) -> bool {
        chat_attention::take_peer_ping_at(self, scope, sender, now).await
    }

    /// Clears any pending `@peer` ping for `(scope, sender)`.
    pub(crate) async fn clear_peer_ping(&self, scope: BranchScope, sender: Option<UserId>) {
        chat_attention::clear_peer_ping(self, scope, sender).await;
    }
}

/// Builds the JSON request body for one completion call.
fn completion_body(
    chat: &ChatConfig,
    request: &CompletionRequest<'_>,
    with_tools: bool,
    with_reasoning: bool,
) -> Value {
    let mut body = serde_json::Map::new();
    drop(body.insert("model".to_owned(), json!(chat.model)));
    drop(body.insert("messages".to_owned(), json!(request.messages)));
    if request.synthesis
        && let Some(items) = body.get_mut("messages").and_then(Value::as_array_mut)
    {
        items.push(json!({"role": "system", "content": SYNTHESIS_PROMPT}));
    }
    drop(body.insert("max_tokens".to_owned(), json!(request.max_tokens)));
    drop(body.insert("temperature".to_owned(), json!(request.temperature)));
    let effort = match (&chat.judge.mode, with_reasoning) {
        (ReasoningMode::Fixed(effort), true) => Some(effort.as_str()),
        (ReasoningMode::Auto(policy), true) => Some(policy.resolve(request.effort).as_str()),
        _ => None,
    };
    match effort {
        Some(selected_effort) => {
            drop(body.insert("reasoning_effort".to_owned(), json!(selected_effort)));
        }
        None if !with_reasoning && chat.judge.mode.is_configured() => {
            drop(body.insert("reasoning_effort".to_owned(), json!("none")));
        }
        None => {}
    }
    if with_tools && let Some(tools) = chat.tools.payload_for_mode(request.tool_mode()) {
        drop(body.insert("tools".to_owned(), tools));
        drop(body.insert("tool_choice".to_owned(), json!("auto")));
    }
    Value::Object(body)
}

#[retryable(plan = Llm, at_least_once)]
async fn completion_once(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    chat: &ChatConfig,
    body: &str,
    with_reasoning: bool,
    per_attempt: Duration,
) -> Result<Completion, AttemptFailure<CompleteError>> {
    let policy = &config().retry.llm;
    let max_bytes = config().llm.max_response_bytes;
    let started = time::Instant::now();
    let endpoint = chat.endpoint();
    let remaining = ctx
        .deadline
        .min(deadline)
        .saturating_duration_since(time::Instant::now());
    if remaining.is_zero() {
        return Err(AttemptFailure::stop(CompleteError::Timeout, "deadline"));
    }
    let attempt_timeout = remaining.min(per_attempt);
    let sent = chat
        .http
        .post(endpoint)
        .bearer_auth(&chat.api_key)
        .header("content-type", "application/json")
        .body(body.to_owned());
    let response = match time::timeout(attempt_timeout, sent.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => {
            let timed_out = err.is_timeout();
            if timed_out {
                tracing::warn!(
                    attempt = ctx.attempt.saturating_add(1),
                    timeout = true,
                    connect = err.is_connect(),
                    "LLM request timed out"
                );
            } else {
                tracing::warn!(
                    attempt = ctx.attempt.saturating_add(1),
                    timeout = false,
                    connect = err.is_connect(),
                    body = err.is_body(),
                    "LLM transport error"
                );
            }
            let (failure, detail) = if timed_out {
                (CompleteError::Timeout, "timeout")
            } else {
                (CompleteError::Failed, "transport")
            };
            return Err(if policy.retry_transport {
                AttemptFailure::retry(failure, detail)
            } else {
                AttemptFailure::stop(failure, detail)
            });
        }
        Err(_) => {
            tracing::warn!(
                attempt = ctx.attempt.saturating_add(1),
                "LLM request timed out"
            );
            let failure = CompleteError::Timeout;
            return Err(if policy.retry_transport {
                AttemptFailure::retry(failure, "timeout")
            } else {
                AttemptFailure::stop(failure, "timeout")
            });
        }
    };
    let status = response.status();
    if matches!(status.as_u16(), 400 | 404 | 422) {
        tracing::warn!(status = status.as_u16(), "LLM rejected request");
        return Err(AttemptFailure::stop(CompleteError::Rejected, "rejected"));
    }
    if !status.is_success() {
        tracing::warn!(
            status = status.as_u16(),
            attempt = ctx.attempt.saturating_add(1),
            "LLM HTTP error"
        );
        let failure = CompleteError::Status(status.as_u16());
        return Err(if policy.retry_statuses.contains(&status.as_u16()) {
            AttemptFailure::retry(failure, "status")
        } else {
            AttemptFailure::stop(failure, "status")
        });
    }
    let body_remaining = ctx
        .deadline
        .min(deadline)
        .saturating_duration_since(time::Instant::now());
    if body_remaining.is_zero() {
        return Err(AttemptFailure::stop(CompleteError::Timeout, "deadline"));
    }
    let Ok(Ok(bytes)) = time::timeout(body_remaining.min(per_attempt), response.bytes()).await
    else {
        let failure = CompleteError::Timeout;
        return Err(if policy.retry_transport {
            AttemptFailure::retry(failure, "body")
        } else {
            AttemptFailure::stop(failure, "body")
        });
    };
    if bytes.len() > max_bytes {
        tracing::warn!(
            bytes = bytes.len(),
            max = max_bytes,
            "LLM response too large"
        );
        return Err(AttemptFailure::stop(CompleteError::Failed, "too_large"));
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        tracing::warn!(bytes = bytes.len(), "LLM response is not JSON");
        return Err(AttemptFailure::stop(CompleteError::Failed, "json"));
    };
    let usage = Usage::from_response(&value);
    let Some(mut msg) = value.pointer("/choices/0/message").cloned() else {
        tracing::warn!("LLM response has no message");
        return Err(AttemptFailure::stop(CompleteError::Failed, "message"));
    };
    let finish_reason = value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    llm_response(
        started,
        finish_reason,
        usage.map(|reported| u64::try_from(reported.input_tokens).unwrap_or_default()),
        usage.map(|reported| u64::try_from(reported.output_tokens).unwrap_or_default()),
    );
    if with_reasoning
        && chat.judge.mode.is_configured()
        && let (Some(obj), Some(fr)) = (
            msg.as_object_mut(),
            value
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str),
        )
    {
        drop(obj.insert("finish_reason".to_owned(), Value::String(fr.to_owned())));
    }
    Ok(Completion {
        message: msg,
        usage,
    })
}
