use crate::*;
use serde::de::Error as DeError;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
/// Runtime logging level and the in-process line ring exposed by `read_logs`.
pub(crate) struct LogSettings {
    /// trace, debug, info, warn, error or off.
    pub level: String,
    /// Newest formatted lines kept in the in-process ring behind `read_logs`.
    pub ring_lines: usize,
    /// Hard byte cap for that ring; a few multi-line events can exhaust it.
    pub ring_max_bytes: usize,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
/// Display time zone for user-facing timestamps.
pub(crate) struct TimeSettings {
    /// Fixed UTC offset in hours; unset follows the process zone.
    pub utc_offset_hours: Option<i32>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
/// Filesystem locations for persistent state, downloads, and helper binaries.
pub(crate) struct PathSettings {
    /// Connection string of the `SQLite` database.
    pub database_url: String,
    /// Scratch directory for media before it is delivered to Telegram.
    pub download_dir: String,
    /// `yt-dlp` executable, by name on `PATH` or absolute.
    pub ytdlp_bin: String,
    /// Python interpreter that runs the Twitter helper script.
    pub python_bin: String,
    /// Script that turns a tweet into image URLs.
    pub twitter_helper: String,
    /// Root directory `inspect_code` may read from.
    pub code_dir: String,
    /// Directory the self-improvement pipeline reads plans from and writes to.
    pub self_improve_dir: String,
    /// Netscape cookie jar shared by the media downloaders.
    pub cookies_file: Option<String>,
    /// Separate jar for rutracker: the `TikTok` jar is rewritten by the refresh
    /// service and must not carry unrelated tracker sessions.
    pub rutracker_cookies_file: Option<String>,
    /// Service that rewrites the `TikTok` cookie jar; unset disables refresh.
    pub cookie_refresh_url: Option<String>,
    /// List of sticker-set names to index.
    pub sticker_sets_file: String,
    /// JSON cache of sticker descriptions produced by the vision model.
    pub sticker_descriptions_file: String,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
/// Telegram transport timeouts and the Bot API upload ceiling.
pub(crate) struct TelegramSettings {
    /// TCP connect timeout.
    pub connect_timeout_secs: u64,
    /// Deadline for a complete Telegram request.
    pub request_timeout_secs: u64,
    /// Idle lifetime of a pooled HTTP connection.
    pub pool_idle_timeout_secs: u64,
    /// TCP keepalive interval.
    pub tcp_keepalive_secs: u64,
    /// Telegram rejects uploads above 50 MB; a positive `media.max_bytes` is
    /// clamped to it at runtime.
    pub file_limit_bytes: u64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
/// Per-reply budgets, pacing, and cache sizes for chat handling.
pub(crate) struct ChatSettings {
    /// Model/tool round trips allowed in one reply.
    pub tool_rounds: usize,
    /// Token budget for a normal reply.
    pub max_tokens: u32,
    /// Token budget for a short status line.
    pub status_max_tokens: u32,
    /// Token budget for a research reply.
    pub research_max_tokens: u32,
    /// Token budget for naming an improvement feature.
    pub feature_title_max_tokens: u32,
    /// Interval between `typing` refresh calls.
    pub typing_keepalive_secs: u64,
    /// Minimum delay between two replies in one chat.
    pub cooldown_ms: u64,
    /// How long after a reply the bot keeps listening for a follow-up.
    pub followup_window_secs: u64,
    /// Character cap for one Telegram message.
    pub reply_max_chars: usize,
    /// Whether entity-based rich formatting is enabled.
    pub rich_messages: bool,
    /// Show a thought-cloud stub during research and edit it into the answer
    /// instead of sending a second message; per-chat rows override this default.
    pub thinking_stub: bool,
    /// Character cap for a rich-formatted message.
    pub rich_max_chars: usize,
    /// Characters taken by a research answer body.
    pub research_body_chars: usize,
    /// Characters reserved for the research source list.
    pub research_sources_chars: usize,
    /// Total character cap for a research answer.
    pub research_max_chars: usize,
    /// Chats handled concurrently.
    pub concurrency: usize,
    /// Active-chat entries tracked before eviction.
    pub max_active_chats: usize,
    /// Per-chat pacing entries kept before eviction.
    pub max_pace_entries: usize,
    /// Per-chat locks kept before eviction.
    pub max_chat_locks: usize,
    /// Per-user rate-limit buckets kept before eviction.
    pub max_user_rate_limits: usize,
    /// Lifetime of a URL discovered in a chat.
    pub discovered_url_ttl_secs: u64,
    /// Discovered URLs retained per chat.
    pub discovered_urls_per_chat: usize,
    /// Lifetime of a cached chat profile.
    pub profile_cache_ttl_secs: u64,
    /// Cached chat profiles kept before eviction.
    pub profile_cache_max_entries: usize,
    /// Byte cap for one downloaded image.
    pub image_max_bytes: u64,
    /// Concurrent image downloads.
    pub image_concurrency: usize,
    /// Timeout for one image download.
    pub image_timeout_secs: u64,
    /// `read_url` calls allowed per reply.
    pub read_url_calls_per_reply: usize,
    /// `inspect_code` calls allowed per reply.
    pub inspect_code_calls_per_reply: usize,
    /// `chat_profile` calls allowed per reply.
    pub chat_profile_calls_per_reply: usize,
    /// `read_logs` calls allowed per reply.
    pub read_logs_calls_per_reply: usize,
    /// `remember_self` calls allowed per reply.
    pub remember_self_calls_per_reply: usize,
    /// `search` calls allowed per reply.
    pub search_calls_per_reply: usize,
    /// `research` calls allowed per reply.
    pub research_calls_per_reply: usize,
    /// `chat_search` calls allowed per reply.
    pub chat_search_calls_per_reply: usize,
    /// `usage_stats` calls allowed per reply.
    pub usage_stats_calls_per_reply: usize,
    /// `research_status` calls allowed per reply.
    pub research_status_calls_per_reply: usize,
    /// `research_cancel` calls allowed per reply.
    pub research_cancel_calls_per_reply: usize,
    /// GitHub read calls allowed per reply.
    pub github_calls_per_reply: usize,
    /// GitHub comment calls allowed per reply.
    pub github_comment_calls_per_reply: usize,
    /// `send_chat_media` calls allowed per reply.
    pub send_chat_media_calls_per_reply: usize,
    /// `transcribe_image` calls allowed per reply.
    pub transcribe_image_calls_per_reply: usize,
    /// `python` sandbox calls allowed per reply.
    pub python_calls_per_reply: usize,
}

/// The GitHub tools talk to exactly one repository.
///
/// `repo` and `api_base` are operator settings, never model input: a
/// model-chosen `owner/repo` would turn the tool into an arbitrary outbound
/// request and chat-memory exfiltration channel.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct GithubSettings {
    /// `owner/name` slug of the single repository the tools act on.
    pub repo: String,
    /// GitHub API base URL, overridable to route through a proxy.
    pub api_base: String,
    /// Timeout for one GitHub API request.
    pub timeout_secs: u64,
    /// Byte cap for one GitHub response.
    pub max_response_bytes: usize,
    /// Lifetime of a cached GitHub read.
    pub cache_ttl_secs: u64,
}

/// Speech-to-text endpoint and limits for voice messages.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct VoiceSettings {
    /// Whether voice transcription is available.
    pub enabled: bool,
    /// Base URL of the OpenAI-compatible ASR service.
    pub base_url: String,
    /// Model name sent to the ASR service.
    pub model: String,
    /// Timeout for one transcription.
    pub timeout_secs: u64,
    /// Byte cap for an uploaded voice file; defaults below the 1 MiB public
    /// gateway body limit to leave room for multipart framing.
    pub max_bytes: u64,
    /// Duration cap in seconds for a voice message.
    pub max_duration_secs: u64,
    /// Character cap for a stored transcript.
    pub max_transcript_chars: usize,
    /// Concurrent transcriptions.
    pub concurrency: usize,
}

/// The tiny classifier behind `llm.reasoning_effort = "auto"`: one bounded
/// `choice` question per turn against the omp-style judge model.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ReasoningSettings {
    /// Judge model name.
    pub model: String,
    /// Endpoint of the system-one judge.
    pub url: String,
    /// Timeout in milliseconds for one judge call.
    pub timeout_ms: u64,
    /// Byte cap for one judge response.
    pub max_response_bytes: usize,
    /// Minimum selection probability accepted.
    pub min_confidence: f64,
    /// Concurrent judge calls.
    pub concurrency: usize,
    /// Effort level used when the judge is unavailable.
    pub default: String,
    /// Effort level selected for the hardest turns.
    pub max: String,
}

/// Primary chat model endpoint and request limits.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct LlmSettings {
    /// OpenAI-compatible base URL.
    pub base_url: String,
    /// Model identifier requested from the endpoint.
    pub model: String,
    /// Reasoning-effort override; `auto` delegates to the judge.
    pub reasoning_effort: Option<String>,
    /// Judge settings used when effort is `auto`.
    pub reasoning: ReasoningSettings,
    /// Timeout for one completion request.
    pub request_timeout_secs: u64,
    /// Byte cap for one completion response.
    pub max_response_bytes: usize,
}

/// Where the pre-model reply decision comes from. `off` keeps the historical
/// behavior, and `jev` asks the `TypeSafe` System One API with a deterministic
/// fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RouterMode {
    /// Rules table only; no model call.
    #[default]
    Off,
    /// Ask System One, falling back to the rules table.
    Jev,
}

impl RouterMode {
    /// Parses a configured mode name, returning `None` for an unknown one.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "off" => Self::Off,
            "jev" => Self::Jev,
            _ => return None,
        })
    }

    /// Every accepted mode name, in display order.
    pub(crate) const fn names() -> &'static [&'static str] {
        &["off", "jev"]
    }

    /// Wire and storage name. Round-trips through [`RouterMode::from_name`].
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Jev => "jev",
        }
    }
}

impl<'de> serde::Deserialize<'de> for RouterMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::from_name(&raw)
            .ok_or_else(|| DeError::custom(format!("must be one of {}", Self::names().join(", "))))
    }
}

impl serde::Serialize for RouterMode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// Pre-model reply router: rules table or the System One judge.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RouterSettings {
    /// Selected router implementation.
    pub mode: RouterMode,
    /// System One endpoint.
    pub jev_url: String,
    /// System One model name.
    pub jev_model: String,
    /// Timeout in milliseconds for one router call.
    pub jev_timeout_ms: u64,
    /// Byte cap for one router response.
    pub jev_max_response_bytes: usize,
    /// Concurrent jev requests; excess messages fall back to the rules table
    /// instead of queueing in front of a 400 ms call.
    pub jev_concurrency: usize,
    /// Minimum probability of the selected choice; below it the rules
    /// decision wins instead of a shaky model answer.
    pub jev_min_confidence: f64,
}

/// Web search provider, endpoints, and response deadlines.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SearchSettings {
    /// Search provider; `auto` picks one per query.
    pub provider: SearchProvider,
    /// Overrides the provider default endpoint when set.
    pub url: Option<String>,
    /// Timeout for one provider request.
    pub http_timeout_secs: u64,
    /// Byte cap for one provider response.
    pub max_bytes: usize,
    /// Characters of each result passed to the model.
    pub result_chars: usize,
    /// Overall deadline for an automatic search.
    pub auto_deadline_secs: u64,
    /// Deadline after which partial results are used as-is.
    pub public_soft_deadline_secs: u64,
    /// Deadline after which the search is abandoned.
    pub public_hard_deadline_secs: u64,
}

/// Query, source, and dossier budgets for a research run.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ResearchSettings {
    /// Minimum gap between research runs in one chat.
    pub cooldown_secs: u64,
    /// Fewest search queries in a research run.
    pub min_queries: usize,
    /// Most search queries in a research run.
    pub max_queries: usize,
    /// Results kept per query.
    pub results_per_query: usize,
    /// Sources kept in the dossier.
    pub max_sources: usize,
    /// Character cap for a source title.
    pub title_chars: usize,
    /// Character cap for a result snippet.
    pub snippet_chars: usize,
    /// Character cap for the assembled dossier.
    pub dossier_chars: usize,
    /// Deadline for waiting on the query tasks of one pass; thought-cloud progress
    /// edits are not charged to it.
    pub timeout_secs: u64,
    /// Shortest accepted query.
    pub query_min_chars: usize,
    /// Longest accepted query.
    pub query_max_chars: usize,
    /// Character cap for the research question.
    pub question_max_chars: usize,
    /// Character cap for a source URL.
    pub url_max_chars: usize,
    /// Research runs tracked at once.
    pub max_tracked: usize,
    /// Lifetime of a tracked research run.
    pub tracked_ttl_secs: u64,
    /// Release hits merged into the dossier when the question asks for media.
    pub torrent_hits: usize,
    /// Byte cap for one tracker response, HTML or JSON.
    pub torrent_max_bytes: usize,
    /// Files a reply may attach after the text (`research` and `read_url`).
    pub max_attachments: usize,
    /// Byte cap for one attachment download; Telegram rejects 50 MB uploads,
    /// so the default leaves headroom for 20+ MiB wallpapers and big scans.
    pub attachment_max_bytes: u64,
}

/// Fetch and extraction limits for one URL.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ReadUrlSettings {
    /// Byte cap for one fetched page.
    pub max_bytes: usize,
    /// Character cap for the extracted text.
    pub max_chars: usize,
    /// Character cap for the page title.
    pub title_chars: usize,
    /// Timeout for one request.
    pub timeout_secs: u64,
    /// Overall timeout across redirects.
    pub total_timeout_secs: u64,
    /// Redirects followed per fetch.
    pub max_redirects: usize,
    /// Lifetime of a cached page.
    pub cache_ttl_secs: u64,
    /// Pages cached before eviction.
    pub cache_entries: usize,
    /// Character cap per cache entry.
    pub cache_chars: usize,
    /// Links collected from a page.
    pub max_discovered_links: usize,
    /// Character cap for a discovered link.
    pub max_link_chars: usize,
    /// Characters reserved for the link footer.
    pub footer_budget_chars: usize,
    /// HTML elements parsed before giving up.
    pub max_html_elements: usize,
    /// Maximum HTML nesting depth parsed.
    pub max_html_depth: usize,
}

/// Download limits for chat media.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MediaSettings {
    /// Per-file byte cap; `-1` and `0` mean no configured ceiling, so only
    /// `telegram.file_limit_bytes` bounds an upload.
    pub max_bytes: i64,
    /// Files accepted from one link or message.
    pub max_files: usize,
    /// Photos accepted from one `TikTok` post.
    pub max_tiktok_photos: usize,
    /// Concurrent downloads started by one user.
    pub user_download_limit: usize,
    /// Global concurrent downloads.
    pub concurrent_downloads: usize,
    /// Timeout for one download.
    pub download_timeout_secs: u64,
    /// Video duration ceiling in seconds; `-1` and `0` mean no duration limit.
    pub max_video_duration_secs: i64,
    /// Timeout for the yt-dlp metadata probe.
    pub youtube_probe_timeout_secs: u64,
    /// Byte cap for extracted metadata.
    pub max_metadata_bytes: u64,
    /// Extra bytes reserved when muxing audio and video.
    pub mp4_mux_headroom: u64,
    /// Byte cap for a Twitter API response.
    pub max_twitter_json_bytes: u64,
    /// Maximum video width or height in pixels.
    pub max_video_dimension: u32,
    /// Maximum total video pixels.
    pub max_video_pixels: u32,
    /// Timeout for a cookie-jar refresh.
    pub cookie_refresh_timeout_secs: u64,
}

/// Chat memory retention, compaction, embedding, and search.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MemorySettings {
    /// Window after a message during which the chat is ignored.
    pub ignore_secs: i64,
    /// Character cap for a stored summary.
    pub summary_max_chars: usize,
    /// Recent messages loaded into the prompt.
    pub recent_messages: usize,
    /// Character budget for the recent-message block.
    pub recent_max_chars: usize,
    /// Newest messages always kept when compacting.
    pub keep_newest: usize,
    /// Fresh messages kept in addition to the newest.
    pub keep_fresh: usize,
    /// Age after which messages become eligible for compaction.
    pub compact_after_secs: i64,
    /// Messages compacted in one batch.
    pub compact_batch_messages: usize,
    /// Character budget for one compaction batch.
    pub compact_batch_chars: usize,
    /// Character cap for one message fed to compaction.
    pub compact_message_chars: usize,
    /// Summary passes per compaction cycle.
    pub compact_passes: usize,
    /// Interval between compaction cycles.
    pub compact_interval_secs: u64,
    /// Rows loaded by a memory query.
    pub load_limit: i64,
    /// Embedding service URL; empty disables embeddings.
    pub embedding_url: String,
    /// Embedding model name.
    pub embedding_model: String,
    /// Vector dimension expected from the embedding model.
    pub embedding_dim: usize,
    /// Texts embedded in one batch.
    pub embedding_batch: usize,
    /// Character cap for one embedded text.
    pub embedding_max_chars: usize,
    /// Byte cap for one embedding response.
    pub embedding_max_response_bytes: usize,
    /// Embedding passes per cycle.
    pub embedding_passes: usize,
    /// Interval between embedding cycles.
    pub embedding_interval_secs: u64,
    /// Rows scanned by a memory search.
    pub search_scan_rows: i64,
    /// Results returned by a memory search.
    pub search_limit: usize,
    /// Minimum similarity for a memory search hit.
    pub search_min_score: f32,
    /// Character cap for one search chunk.
    pub search_chunk_chars: usize,
    /// Character budget for search output.
    pub search_max_chars: usize,
    /// Recent messages included in a search.
    pub search_recent_messages: usize,
    /// Whether ordinary chat turns proactively retrieve older history.
    pub proactive_recall: bool,
    /// Enables the expanded selector path for explicit `chat_search` calls.
    pub chat_search_selector: bool,
    /// Selector collection override; empty derives the per-dimension name.
    pub selector_collection: String,
    /// Maximum rows in the selector horizon.
    pub chat_search_window_rows: usize,
    /// Maximum UTF-8 bytes of message text in the selector horizon.
    pub chat_search_window_bytes: usize,
    /// Model used for one selector completion.
    pub selector_model: String,
    /// Qdrant URL; empty disables the vector index.
    pub qdrant_url: String,
    /// Qdrant collection name.
    pub qdrant_collection: String,
    /// Timeout for one Qdrant request.
    pub qdrant_timeout_secs: u64,
    /// Byte cap for one Qdrant response.
    pub qdrant_max_response_bytes: usize,
    /// Self facts considered before ranked eviction.
    pub self_fact_limit: usize,
}

/// Retention of cached media publications.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct MediaCacheSettings {
    /// Lifetime of a cached publication.
    pub ttl_seconds: i64,
    /// Publications kept before eviction.
    pub max_publications: i64,
    /// UTF-16 length cap for a stored description.
    pub max_description_utf16: usize,
    /// Byte cap for a stored Telegram file id.
    pub max_file_id_bytes: usize,
}

/// Content-addressed store for chat media. An empty `endpoint` disables ingest
/// entirely, so the bot keeps running when no Garage is reachable.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct GarageSettings {
    /// S3 endpoint; empty disables the store.
    pub endpoint: String,
    /// Bucket that holds media objects.
    pub bucket: String,
    /// S3 region used for signing.
    pub region: String,
    /// Hard cap per object; Bot API `getFile` never hands over more than 20 MiB.
    pub max_bytes: u64,
    /// Longest video accepted into the store, in seconds.
    pub max_video_secs: u64,
    /// Concurrent downloads and uploads; every object can be 20 MiB.
    pub concurrency: usize,
    /// Timeout for one Garage request.
    pub timeout_secs: u64,
    /// Vision model on `llm.base_url` for short image descriptions; empty disables VLM descriptions.
    pub describe_model: String,
    /// Character cap for a generated image description.
    pub describe_max_chars: usize,
    /// Character cap for an on-demand image transcription.
    pub transcribe_max_chars: usize,
}

/// Limits for reading source and managing stored code facts.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CodeSettings {
    /// Byte cap for one inspected source file.
    pub max_file_bytes: u64,
    /// Character cap for tool output.
    pub max_output_chars: usize,
    /// Matches returned by one search.
    pub max_matches: usize,
    /// Character cap for one matched line.
    pub max_line_chars: usize,
    /// Rows kept in the memory table.
    pub memory_max_rows: i64,
    /// Character cap for one memory row.
    pub memory_max_chars: usize,
    /// Character cap for a stored topic.
    pub topic_max_chars: usize,
    /// Character cap for a stored fact.
    pub fact_max_chars: usize,
    /// Character cap for a stored URL.
    pub url_max_chars: usize,
}

/// Character budgets for the self-improvement pipeline.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ImproveSettings {
    /// Character cap for a feature goal.
    pub goal_max_chars: usize,
    /// Character cap for operator feedback.
    pub feedback_max_chars: usize,
    /// Character cap for the previous plan text.
    pub previous_spec_max_chars: usize,
    /// Character cap for the previous review text.
    pub previous_review_max_chars: usize,
    /// Character cap for a rendered status.
    pub status_max_chars: usize,
    /// Character cap for the result goal.
    pub result_goal_max_chars: usize,
    /// Character cap for the result summary.
    pub result_summary_max_chars: usize,
    /// Files listed in a result.
    pub result_files: usize,
    /// Tasks listed in a result.
    pub result_tasks: usize,
    /// Character cap for the whole result.
    pub result_max_chars: usize,
}

/// Daily chat audit schedule and digest bounds.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ChatAuditSettings {
    /// Whether the daily audit task runs.
    pub enabled: bool,
    /// Chat whose messages and incidents are audited.
    pub chat_id: i64,
    /// Display-zone hour when the daily run fires.
    pub hour: u8,
    /// Window read by one run.
    pub lookback_hours: u64,
    /// Fewest actionable structured signals (incidents, download failures, and
    /// deduplicated empty/undescribed facts) that still spend one model call; a
    /// non-empty WARN/ERROR log block or unanswered burst bypasses the threshold.
    pub min_incidents: usize,
    /// Character cap for the digest sent to the model.
    pub max_digest_chars: usize,
}

/// Scheduled chat tasks: limits, defaults, and per-turn budgets.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ScheduledSettings {
    /// Whether the background worker claims due tasks.
    pub enabled: bool,
    /// Maximum enabled tasks per chat.
    pub max_tasks_per_chat: usize,
    /// Minimum spacing between consecutive cron slots, in minutes.
    pub min_interval_minutes: u32,
    /// Maximum prompt length in characters.
    pub max_prompt_chars: usize,
    /// Default per-task daily spend cap in USD; zero blocks task spending.
    pub task_spend_cap_usd: f64,
    /// Daily spend cap across all tasks of one chat in USD; zero blocks chat spending.
    pub chat_spend_cap_usd: f64,
    /// Tool/model rounds allowed in one scheduled turn.
    pub max_tool_rounds: usize,
    /// Web search calls allowed in one scheduled turn.
    pub max_search_calls: usize,
    /// Maximum concurrent scheduled/manual turns.
    pub max_concurrency: usize,
    /// Runs kept per task.
    pub history_limit: usize,
    /// Days of run history retained.
    pub retention_days: u64,
}

/// Size caps for cookie jars and headers.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CookieSettings {
    /// Byte cap for one cookie jar.
    pub max_jar_bytes: u64,
    /// Byte cap for one cookie header.
    pub max_header_bytes: usize,
}

/// Pool of pinned HTTP clients used for image fetches.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ImageFetchSettings {
    /// Pinned clients kept before eviction.
    pub max_pinned_clients: usize,
    /// Lifetime of a pinned client.
    pub pinned_client_ttl_secs: u64,
}

/// Age threshold for the periodic file cleanup.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CleanupSettings {
    /// Files older than this are deleted.
    pub max_age_secs: u64,
}

/// LLM spend accounting. Prices are USD per 1M tokens and turn reported token
/// counts into `llm_usage.cost_microdollars`; zero disables the money column.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct UsageSettings {
    /// Days of usage rows retained.
    pub retention_days: u64,
    /// USD per 1M input tokens.
    pub input_price_per_m: f64,
    /// USD per 1M cached input tokens.
    pub cached_input_price_per_m: f64,
    /// USD per 1M output tokens.
    pub output_price_per_m: f64,
}

/// HTTP surface for the web settings page.
///
/// The process serves plain HTTP on `listen`; TLS terminates at the host
/// reverse proxy, and `public_url` is the public address the page is reached
/// at. `enabled = false` keeps the listener closed, which is the default.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WebSettings {
    /// Whether the listener is started.
    pub enabled: bool,
    /// Address the HTTP server binds to.
    pub listen: String,
    /// Public https URL the web settings page is served at.
    pub public_url: Option<String>,
    /// Lifetime of the web session cookie, in seconds.
    pub auth_max_age_secs: u64,
    /// Cap for a JSON request body; every endpoint takes one small object.
    pub max_body_bytes: usize,
}

/// Per-operation retry policies.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetrySettings {
    /// Retries for LLM completion requests.
    #[serde(default = "RetryPolicy::llm")]
    pub llm: RetryPolicy,
    /// Retries for URL fetches.
    #[serde(default = "RetryPolicy::read_url")]
    pub read_url: RetryPolicy,
    /// Retries for search requests.
    #[serde(default = "RetryPolicy::search")]
    pub search: RetryPolicy,
    /// Retries for the primary download path.
    #[serde(default = "RetryPolicy::download")]
    pub download: RetryPolicy,
    /// Retries for the fallback download path.
    #[serde(default = "RetryPolicy::download_fallback")]
    pub download_fallback: RetryPolicy,
    /// Retries for delivering a finished reply.
    #[serde(default = "RetryPolicy::delivery")]
    pub delivery: RetryPolicy,
    /// Retries for Telegram file transfers.
    #[serde(default = "RetryPolicy::telegram_file")]
    pub telegram_file: RetryPolicy,
    /// Retries for the selector completion; strictly single-shot.
    #[serde(default = "RetryPolicy::selector")]
    pub selector: RetryPolicy,
    /// Retries for voice transcription uploads; strictly single-shot.
    #[serde(default = "RetryPolicy::voice_stt")]
    pub voice_stt: RetryPolicy,
}

/// Disposable Python sandbox client and quota bounds.
///
/// The wall deadline, image, runtime and container limits live in the host
/// supervisor; the bot only chooses the socket, its own reply/timeout bounds,
/// and the per-user/per-chat cooldowns. `enabled` stays false until the
/// supervisor, pinned image and hostile tests are in place.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PythonSandboxSettings {
    /// Whether the `python` tool is offered to the model and executable.
    pub enabled: bool,
    /// Whether sandbox calls opt into the host's public-only TCP/UDP egress.
    ///
    /// The host supervisor owns the Docker network and firewall policy; this
    /// flag only tells the supervisor which container network the bot expects.
    /// With `false` calls keep `--network=none` and the supervisor changes
    /// neither Docker networks nor firewall rules.
    pub public_egress: bool,
    /// Host Unix socket of the sandbox supervisor mounted into the container.
    pub socket_path: String,
    /// Client-side deadline for one request, including supervisor cleanup.
    pub request_timeout_secs: u64,
    /// Largest accepted `code` argument in UTF-8 bytes.
    pub max_code_bytes: usize,
    /// Largest combined stdout/stderr returned to the model.
    pub max_output_bytes: usize,
    /// Minimum seconds between two executions by the same user.
    pub user_cooldown_secs: u64,
    /// Minimum seconds between two executions in the same chat.
    pub chat_cooldown_secs: u64,
    /// Cap for each cooldown map; older entries are evicted first.
    pub max_rate_entries: usize,
}

/// Implements `Default` for a settings type from a field-literal list.
macro_rules! defaults {
    ($ty:ty { $($field:ident: $value:expr),* $(,)? }) => {
        impl Default for $ty {
            fn default() -> Self {
                Self { $($field: $value),* }
            }
        }
    };
}

defaults!(LogSettings {
    level: "info".into(),
    ring_lines: 500,
    ring_max_bytes: 0x0004_0000
});

defaults!(TimeSettings {
    utc_offset_hours: None
});

defaults!(PathSettings {
    database_url: "sqlite:///data/maksut.db".into(),
    download_dir: "/tmp/maksut".into(),
    ytdlp_bin: "yt-dlp".into(),
    python_bin: "/opt/yt-dlp/bin/python".into(),
    twitter_helper: "/opt/maksut/twitter_images.py".into(),
    code_dir: "/var/lib/maksut/code".into(),
    self_improve_dir: "/var/lib/maksut/self-improve".into(),
    cookies_file: None,
    rutracker_cookies_file: None,
    cookie_refresh_url: None,
    sticker_sets_file: "sticker_sets.txt".into(),
    sticker_descriptions_file: "sticker_descriptions.json".into(),
});

defaults!(TelegramSettings {
    connect_timeout_secs: 15,
    request_timeout_secs: 180,
    pool_idle_timeout_secs: 15,
    tcp_keepalive_secs: 15,
    file_limit_bytes: 50_000_000,
});

defaults!(ChatSettings {
    tool_rounds: 128,
    max_tokens: 4000,
    status_max_tokens: 1500,
    research_max_tokens: 4000,
    feature_title_max_tokens: 500,
    typing_keepalive_secs: 4,
    cooldown_ms: 3000,
    followup_window_secs: 180,
    reply_max_chars: 3900,
    rich_messages: true,
    thinking_stub: false,
    rich_max_chars: 16000,
    research_body_chars: 4800,
    research_sources_chars: 1200,
    research_max_chars: 6000,
    concurrency: 4,
    max_active_chats: 1024,
    max_pace_entries: 1024,
    max_chat_locks: 1024,
    max_user_rate_limits: 2048,
    discovered_url_ttl_secs: 1800,
    discovered_urls_per_chat: 32,
    profile_cache_ttl_secs: 300,
    profile_cache_max_entries: 1024,
    image_max_bytes: 8 * 1024 * 1024,
    image_concurrency: 4,
    image_timeout_secs: 20,
    read_url_calls_per_reply: 25,
    inspect_code_calls_per_reply: 5,
    chat_profile_calls_per_reply: 3,
    read_logs_calls_per_reply: 3,
    remember_self_calls_per_reply: 3,
    search_calls_per_reply: 6,
    research_calls_per_reply: 1,
    chat_search_calls_per_reply: 3,
    usage_stats_calls_per_reply: 3,
    research_status_calls_per_reply: 3,
    research_cancel_calls_per_reply: 2,
    github_calls_per_reply: 4,
    github_comment_calls_per_reply: 1,
    send_chat_media_calls_per_reply: 3,
    transcribe_image_calls_per_reply: 2,
    python_calls_per_reply: 32,
});

defaults!(ScheduledSettings {
    enabled: true,
    max_tasks_per_chat: 5,
    min_interval_minutes: 30,
    max_prompt_chars: 10 * 1024,
    task_spend_cap_usd: 0.20,
    chat_spend_cap_usd: 0.50,
    max_tool_rounds: 64,
    max_search_calls: 2,
    max_concurrency: 1,
    history_limit: 50,
    retention_days: 30,
});

defaults!(GithubSettings {
    repo: "labi-le/maksut".into(),
    api_base: "https://api.github.com".into(),
    timeout_secs: 15,
    max_response_bytes: 512 * 1024,
    cache_ttl_secs: 60,
});

defaults!(VoiceSettings {
    enabled: true,
    base_url: "https://llm.labile.cc/v1".into(),
    model: "stt".into(),
    timeout_secs: 90,
    max_bytes: 960 * 1024,
    max_duration_secs: 300,
    max_transcript_chars: 2000,
    concurrency: 2,
});

defaults!(ReasoningSettings {
    model: "jev-latest".into(),
    url: "https://api.typesafe.ai/v1/systemone".into(),
    timeout_ms: 800,
    max_response_bytes: 16 * 1024,
    min_confidence: 0.6,
    concurrency: 4,
    default: "low".into(),
    max: "high".into(),
});

defaults!(LlmSettings {
    base_url: "https://llm.labile.cc/v1".into(),
    model: "deepseek-v4.1-flash".into(),
    reasoning_effort: Some("auto".into()),
    reasoning: ReasoningSettings::default(),
    request_timeout_secs: 25,
    max_response_bytes: 64 * 1024,
});

defaults!(RouterSettings {
    mode: RouterMode::Off,
    jev_url: "https://api.typesafe.ai/v1/systemone".into(),
    jev_model: "jev-latest".into(),
    jev_timeout_ms: 800,
    jev_max_response_bytes: 16 * 1024,
    jev_concurrency: 8,
    jev_min_confidence: 0.6,
});

defaults!(SearchSettings {
    provider: SearchProvider::Auto,
    url: None,
    http_timeout_secs: 10,
    max_bytes: 512 * 1024,
    result_chars: 2500,
    auto_deadline_secs: 15,
    public_soft_deadline_secs: 5,
    public_hard_deadline_secs: 12,
});

defaults!(ResearchSettings {
    cooldown_secs: 20,
    min_queries: 2,
    max_queries: 4,
    results_per_query: 4,
    max_sources: 8,
    title_chars: 160,
    snippet_chars: 300,
    dossier_chars: 5000,
    timeout_secs: 15,
    query_min_chars: 3,
    query_max_chars: 200,
    question_max_chars: 500,
    url_max_chars: 2048,
    max_tracked: 256,
    tracked_ttl_secs: 3600,
    torrent_hits: 5,
    torrent_max_bytes: 512 * 1024,
    max_attachments: 3,
    attachment_max_bytes: 45 * 1024 * 1024,
});

defaults!(ReadUrlSettings {
    max_bytes: 2 * 1024 * 1024,
    max_chars: 24_000,
    title_chars: 200,
    timeout_secs: 15,
    total_timeout_secs: 20,
    max_redirects: 5,
    cache_ttl_secs: 600,
    cache_entries: 16,
    cache_chars: 64 * 1024,
    max_discovered_links: 32,
    max_link_chars: 500,
    footer_budget_chars: 4000,
    max_html_elements: 20_000,
    max_html_depth: 128,
});

defaults!(MediaSettings {
    max_bytes: 200 * 1024 * 1024,
    max_files: 10,
    max_tiktok_photos: 35,
    user_download_limit: 3,
    concurrent_downloads: 2,
    download_timeout_secs: 180,
    max_video_duration_secs: 17 * 60,
    youtube_probe_timeout_secs: 25,
    max_metadata_bytes: 4 * 1024 * 1024,
    mp4_mux_headroom: 64 * 1024,
    max_twitter_json_bytes: 16 * 1024,
    max_video_dimension: 3840,
    max_video_pixels: 3840 * 2160,
    cookie_refresh_timeout_secs: 30,
});

defaults!(MemorySettings {
    ignore_secs: 24 * 60 * 60,
    summary_max_chars: 1500,
    recent_messages: 60,
    recent_max_chars: 12_000,
    keep_newest: 5,
    keep_fresh: 40,
    compact_after_secs: 12 * 60 * 60,
    compact_batch_messages: 200,
    compact_batch_chars: 12_000,
    compact_message_chars: 500,
    compact_passes: 3,
    compact_interval_secs: 10 * 60,
    load_limit: 2000,
    embedding_url: String::new(),
    embedding_model: "intfloat/multilingual-e5-small".into(),
    embedding_dim: 384,
    embedding_batch: 32,
    embedding_max_chars: 1200,
    embedding_max_response_bytes: 4 * 1024 * 1024,
    embedding_passes: 3,
    embedding_interval_secs: 120,
    search_scan_rows: 1000,
    search_limit: 5,
    search_min_score: 0.25,
    search_chunk_chars: 400,
    search_max_chars: 4000,
    search_recent_messages: 5,
    proactive_recall: true,
    chat_search_selector: false,
    selector_collection: String::new(),
    chat_search_window_rows: 5000,
    chat_search_window_bytes: 0x0010_0000,
    selector_model: "deepseek-v4.1-flash".into(),
    qdrant_url: String::new(),
    qdrant_collection: "maksut_memory".into(),
    qdrant_timeout_secs: 5,
    qdrant_max_response_bytes: 1024 * 1024,
    self_fact_limit: 10,
});

defaults!(MediaCacheSettings {
    ttl_seconds: 24 * 60 * 60,
    max_publications: 200,
    max_description_utf16: 1024,
    max_file_id_bytes: 1024,
});

defaults!(GarageSettings {
    endpoint: String::new(),
    bucket: "maksut".into(),
    region: "garage".into(),
    max_bytes: 20 * 1024 * 1024,
    max_video_secs: 60,
    concurrency: 2,
    timeout_secs: 20,
    describe_model: "deepseek-v4.1-flash".into(),
    describe_max_chars: 400,
    transcribe_max_chars: 4000,
});

defaults!(CodeSettings {
    max_file_bytes: 256 * 1024,
    max_output_chars: 8000,
    max_matches: 40,
    max_line_chars: 300,
    memory_max_rows: 50,
    memory_max_chars: 4000,
    topic_max_chars: 80,
    fact_max_chars: 1000,
    url_max_chars: 300,
});

defaults!(ImproveSettings {
    goal_max_chars: 2000,
    feedback_max_chars: 4000,
    previous_spec_max_chars: 16_000,
    previous_review_max_chars: 8000,
    status_max_chars: 3200,
    result_goal_max_chars: 2000,
    result_summary_max_chars: 500,
    result_files: 20,
    result_tasks: 20,
    result_max_chars: 6000,
});

defaults!(ChatAuditSettings {
    enabled: false,
    chat_id: 0,
    hour: 10,
    lookback_hours: 24,
    min_incidents: 3,
    max_digest_chars: 40_000,
});

defaults!(CookieSettings {
    max_jar_bytes: 4 * 1024 * 1024,
    max_header_bytes: 8192,
});

defaults!(ImageFetchSettings {
    max_pinned_clients: 256,
    pinned_client_ttl_secs: 3600,
});

defaults!(CleanupSettings {
    max_age_secs: 24 * 60 * 60
});

defaults!(UsageSettings {
    retention_days: 90,
    input_price_per_m: 0.27,
    cached_input_price_per_m: 0.07,
    output_price_per_m: 1.10,
});

defaults!(WebSettings {
    enabled: false,
    listen: "0.0.0.0:8090".into(),
    public_url: None,
    auth_max_age_secs: 24 * 60 * 60,
    max_body_bytes: 16 * 1024,
});

defaults!(PythonSandboxSettings {
    enabled: false,
    public_egress: false,
    socket_path: "/run/maksut-python-sandbox/sandbox.sock".into(),
    request_timeout_secs: 15,
    max_code_bytes: 32 * 1024,
    max_output_bytes: 32 * 1024,
    user_cooldown_secs: 15,
    chat_cooldown_secs: 5,
    max_rate_entries: 2048,
});

defaults!(RetrySettings {
    llm: RetryPolicy::llm(),
    read_url: RetryPolicy::read_url(),
    search: RetryPolicy::search(),
    download: RetryPolicy::download(),
    download_fallback: RetryPolicy::download_fallback(),
    delivery: RetryPolicy::delivery(),
    telegram_file: RetryPolicy::telegram_file(),
    selector: RetryPolicy::selector(),
    voice_stt: RetryPolicy::voice_stt(),
});
