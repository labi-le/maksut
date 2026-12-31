//! Telegram bot for media download, LLM chat, and the self-improvement pipeline.
#![recursion_limit = "256"]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        reason = "test scaffolding is not product code, and a failing test should abort"
    )
)]

/// Re-exports shared types used across the crate.
mod prelude;
pub(crate) use prelude::*;

/// Process-wide configuration loading and access.
mod config;
/// Typed sections of the configuration file.
mod config_sections;
/// Configuration validation entry points.
mod config_validate;
/// Validation for auxiliary configuration sections.
mod config_validate_extras;
/// Validation for media and download settings.
mod config_validate_media;
/// Structured tracing fields.
mod log_fields;
/// Secret redaction for logged values.
mod log_redact;
/// Bounded sanitization for logged text and JSON values.
mod log_sanitize;
/// Tracing subscriber setup and log rotation.
mod logging;
/// Retry policy, backoff categories, and attempt helpers.
mod retry;
/// Retry of Telegram file operations.
mod telegram_file_retry;
#[cfg(test)]
pub(crate) use config::config;
pub(crate) use config::{Config, config_path, explicit_config_path, install, parse_http_endpoint};
pub(crate) use config_sections::{
    ChatAuditSettings, ChatSettings, CleanupSettings, CodeSettings, CookieSettings, GarageSettings,
    GithubSettings, ImageFetchSettings, ImproveSettings, LlmSettings, LogSettings,
    MediaCacheSettings, MediaSettings, MemorySettings, PathSettings, PythonSandboxSettings,
    ReadUrlSettings, ReasoningSettings, ResearchSettings, RetrySettings, RouterMode,
    RouterSettings, ScheduledSettings, SearchSettings, TelegramSettings, UsageSettings,
    VoiceSettings, WebSettings,
};
/// Disposable Python sandbox client and quotas.
mod python_sandbox;
/// Validation and storage of Python sandbox output artifacts.
mod python_sandbox_artifacts;
pub(crate) use log_fields::{
    chat_context, chat_reply_delivered, code_inspect_finished, content_kind, delivery_batch,
    download_failed, elapsed_ms, llm_request_built, llm_response, llm_round, media_finished,
    media_not_selected, queue_write_failed, read_url_extracted, read_url_response_type,
    search_failed, search_finished, search_request, search_response, telegraph_fallback,
    telegraph_finished, telegraph_start, tool_call_args, tool_finished, tool_outcome,
};
pub(crate) use log_sanitize::json::sanitize_json_text;
pub(crate) use log_sanitize::text::sanitize_text;
pub(crate) use maksut_macros::retryable;
pub(crate) use python_sandbox::{PythonQuota, QuotaDenied};
use reqwest::Error;
#[cfg(test)]
pub(crate) use retry::Plan;
pub(crate) use retry::{AttemptCtx, AttemptFailure, Category, RetryDecision, RetryPolicy};
use std::io::stderr;
use std::process::ExitCode;
use tokio::task::JoinHandle;

/// Persistent cache of downloaded media.
mod media_cache;
/// User-facing diagnostics for HTTP and Telegram failures.
mod user_errors;

pub(crate) use media_cache::{
    CachedMedia, cache_key, init_cache, invalidate_cache, lookup_cache, store_cache,
};

/// Message addressing and mention parsing.
mod addressing;
/// Compile-time embedded prompt catalog.
mod prompts;
/// Sticker request intent and third-party target detection.
mod sticker_intent;
/// Named sticker recipients resolved against current-chat participants.
mod sticker_recipient;
pub(crate) use prompts::{
    CHAT_AUDIT_PROMPT, CHAT_SEARCH_SELECTOR_PROMPT, EXPLICIT_STICKER_PROMPT, FOLLOWUP_PROMPT,
    INSPECT_REMINDER_PROMPT, JEV_INSTRUCTIONS_PROMPT, JEV_REPLY_PROMPT, JEV_SILENT_PROMPT,
    JEV_STICKER_PROMPT, JEV_WAIT_PROMPT, MEDIA_DESCRIBE_PROMPT, MEDIA_DIRECT_PROMPT,
    MEDIA_FOLLOWUP_PROMPT, MEDIA_TRANSCRIBE_PROMPT, MEMORY_FOOTER_PROMPT, OWNER_CODE_PROMPT,
    OWNER_FEATURE_PROMPT, OWNER_SCHEDULED_MANAGE_PROMPT, RESEARCH_MODE_PROMPT,
    SPEAKER_DIRECTIVE_HEADER, STICKER_MODE_PROMPT,
};
#[cfg(test)]
pub(crate) use prompts::{
    COMMUNICATION_GUIDE, FEATURE_TITLE_PROMPT, SYNTHESIS_PROMPT, SYSTEM_PROMPT, trim_prompt,
};

/// LLM chat turn orchestration.
mod chat;
pub(crate) use chat::{chat_reply_with_proposal, reply_with_chat};
/// Chat turn and reply types.
mod chat_turn;
pub(crate) use chat_turn::{ChatReply, ChatTurn, InboundText, TurnMode};
/// Delivery of chat replies.
mod chat_delivery;
pub(crate) use chat_delivery::{
    deliver_chat_reply, send_turn_error_reply, sticker_once, turn_error_text,
};
/// OpenAI-compatible completion client.
mod completion;
pub(crate) use completion::{CompleteError, Completion, CompletionRequest, TitleResult};
/// Reasoning-effort classification.
mod reasoning;
pub(crate) use reasoning::{Effort, ReasoningJudge, ReasoningMode, judge_state};
#[cfg(test)]
pub(crate) use reasoning::{ReasoningPolicy, classify};
/// Bounded per-chat attention and follow-up state.
mod chat_attention;
/// Chat client configuration and proposal state.
mod chat_client;
/// Pre-model router gate and classifier state.
mod router_gate;
pub(crate) use chat_client::{ChatConfig, FeatureProposal};
/// Chat attachment resolution and downloads.
mod chat_media;
#[cfg(test)]
pub(crate) use chat_media::ChatImage;
pub(crate) use chat_media::{
    ResolvedChatInput, base64_encode, download_pending_image, download_raw_file, message_image,
    resolve_chat_input,
};
/// Document attachments in chat.
mod chat_doc;
/// Prompt blocks for document attachments.
mod chat_doc_block;
/// Conversation profile tracking.
mod chat_profile;
/// Status answers for chat requests.
mod chat_status;
/// Office Open XML text extraction for chat attachments.
mod office_doc;
/// Worksheet table scanning for xlsx attachments.
mod office_sheet;
/// Flow text extraction for Word and PowerPoint attachments.
mod office_text;
/// Minimal XML scanning for Office Open XML parts.
mod office_xml;
/// Bounded ZIP reading for Office Open XML parts.
mod office_zip;
pub(crate) use chat_status::{resolve_status_reply, status_answer};
/// Reply styling and addressing rules.
mod chat_style;
#[cfg(test)]
pub(crate) use chat_style::is_stop_followup;
#[cfg(test)]
pub(crate) use chat_style::{chat_prompt, format_reply_context, style_reply};
pub(crate) use chat_style::{
    display_author_name, explicit_feature_request, explicit_sticker_request, is_pass_reply,
    is_repeated_user_spam, is_sticker_placeholder, is_stop_turn, non_owner_system_notice,
    reply_is_empty, sticker_request_query, style_chat_reply, style_research_reply,
};
/// Telegram HTML rendering and text splitting.
mod chat_text;
pub(crate) use chat_text::{
    escape_html, format_weekday_time, render_telegram_html, split_message, truncate_text,
};
/// Tool-call execution for chat turns.
mod chat_tools;
pub(crate) use chat_tools::{ToolContext, ToolState, ack_lookup, run_tool_call};
/// Per-chat router settings.
mod chat_settings;
pub(crate) use chat_settings::{
    ChatRouterSettings, RouterSettingsUpdate, SettingsError, router_settings, run_tool,
};
/// Per-chat display preferences (the thought-cloud stub).
mod chat_prefs;
/// Sanitization of chat input and output.
///
mod chat_sanitize;
/// The thought-cloud reply stub.
mod chat_stub;
/// URL handling in chat messages.
mod chat_urls;
/// Inline-mode queries and chosen results.
mod inline;
/// Inline-mode access list.
mod inline_access;
/// Jev router prompt handling.
mod jev;
/// In-place edits of chat and inline messages.
mod message_edit;
/// Reaction lookups.
mod reaction;
/// Selection and revalidation of an old chat message as the reply target.
mod reply_target;
/// Rich message rendering.
mod rich_message;
/// Chat routing decisions.
mod router;
/// Spend-cap conversion, validation, and display-day boundaries for scheduled tasks.
mod scheduled_budget;
/// Owner chat tools for previewing and creating scheduled tasks.
mod scheduled_chat;
/// Strict cron parsing and next-slot calculation.
mod scheduled_cron;
/// Delivery, chat recording, and terminal error helpers for scheduled runs.
mod scheduled_delivery;
/// Scheduled task isolated execution and delivery.
mod scheduled_exec;
/// Due-task claims, startup reanchor, and defensive disable.
mod scheduled_queue;
/// Background scheduler and isolated scheduled turns.
mod scheduled_runner;
/// Scheduled task run history and joined task views.
mod scheduled_runs;
/// Scheduled run spend totals, previews, and usage cost queries.
mod scheduled_spend;
/// Persistent scheduled chat tasks.
mod scheduled_tasks;
/// Prompt and cron validation for scheduled tasks.
mod scheduled_validation;
/// Wall-clock formatting for user-facing timestamps.
mod time_fmt;
/// Shared phase texts for the thought-cloud progress writer.
mod tool_progress;
/// Voice message transcription.
mod voice;
/// Speech-to-text request, diagnostics, and format fallback.
mod voice_stt;
pub(crate) use router::{Decision, Router, clamp_state, jev_available};
/// Typing indicator keepalive.
mod typing;
pub(crate) use typing::spawn_typing_keepalive;
/// Telegraph page publishing.
mod telegraph;
pub(crate) use reaction::mark_lookup;
/// Research collection and normalization.
mod research;
pub(crate) use research::{ResearchRequest, ResearchSource, ResearchState};
#[cfg(test)]
pub(crate) use research::{
    collect_research, normalize_url, run_search_pass, sanitize_research_text,
};
/// Attachment handling for research.
mod research_attachments;
/// Research dossier rendering.
mod research_dossier;
/// Phase texts for the thought-cloud stub during research.
mod research_progress;
/// Registry of running research jobs.
mod research_registry;
pub(crate) use research_registry::ResearchRegistry;
#[cfg(test)]
pub(crate) use research_registry::{CancelRequest, ResearchStatus, SnapshotFilter};
/// Tool definitions for research.
mod research_tools;
/// Web search providers and result parsing.
mod search;
/// Search result parsing helpers.
mod search_parse;
/// Shared search provider plumbing.
mod search_provider_common;
/// Concrete search provider implementations.
mod search_providers;
/// Torrent handling.
mod torrent;
/// Torrent search result parsing.
mod torrent_parse;
/// Torrent provider implementations.
mod torrent_providers;
pub(crate) use search::{
    DEFAULT_ECOSIA_URL, DEFAULT_EXA_MCP_URL, DEFAULT_FIRECRAWL_URL, DEFAULT_MOJEEK_URL,
    DEFAULT_PARALLEL_MCP_URL, DEFAULT_SEARCH_URL, DEFAULT_STARTPAGE_URL, SearchFailure,
    SearchProvider,
};
#[cfg(test)]
pub(crate) use search::{
    SearchClient, SearchHit, extract_search_results, extract_startpage_results, merge_public_hits,
    parse_exa_mcp_hits, parse_mcp_jsonrpc_result, parse_parallel_mcp_hits,
};
/// Tool definitions and dispatch metadata.
mod tool_registry;
pub(crate) use tool_registry::{ToolKind, ToolMode, ToolRegistry};
#[cfg(test)]
pub(crate) use tool_registry::{ToolSpec, ToolVisibility};
/// GitHub feature dispatch.
mod github_dispatch;
/// GitHub issue rendering.
mod github_render;
/// GitHub owner tools.
mod github_tools;
/// Chat memory storage and injection.
mod memory;
pub(crate) use memory::{
    ChatMessage, FLAG_FORGOTTEN, FLAG_IGNORED, FLAG_INJECTION, FLAG_JUNK, FLAG_SECRET,
    RecordMessage, burst_already_answered, format_line_with_owner, ignore_active, ignore_user,
    memory_maintenance, record_message, reply_ignored, sender_ignored, unix_now, user_record,
    validate_memory_note,
};
#[cfg(test)]
pub(crate) use memory::{IGNORE_REASON, format_line, prune_expired_ignores};
/// Bounded chat author membership backfill.
mod chat_authors;
/// Frozen BM25 candidate scorer.
mod chat_bm25;
/// Chat embedding indexer.
mod chat_embeddings;
/// Bounded canonical reads for selector search.
mod chat_horizon;
/// Proactive chat-history recall retrieval.
mod chat_recall;
/// Conversational chatter filter for proactive recall.
mod chat_recall_filter;
/// Proactive chat-history recall query planning.
mod chat_recall_plan;
/// Proactive chat-history recall row rendering.
mod chat_recall_render;
/// Semantic chat search.
mod chat_search;
/// Chat search query parsing.
mod chat_search_query;
/// Bounded recent exact-phrase rows for selector search.
mod chat_search_recent;
/// Expanded selector chat search.
mod chat_search_selector;
/// Single-shot selector completion client.
mod chat_search_selector_client;
/// Canonical SQLite neighbor loading for selector candidates.
mod chat_search_selector_neighbors;
/// Frozen C01 selector prompt, parser, and render.
mod chat_search_selector_policy;
/// Frozen C01 rendered row ordering and block envelope.
mod chat_search_selector_render;
/// Dense and BM25 selector stream helpers.
mod chat_search_selector_streams;
/// Fair bounded selector chat discovery.
mod chat_selector_discovery;
/// Selector retired GC and orphan sweep.
mod chat_selector_gc;
/// Selector delta indexer and publication.
mod chat_selector_index;
/// Selector lifecycle, collection recovery, and cancellation.
mod chat_selector_lifecycle;
/// Media compatibility for selector search.
mod chat_selector_media;
/// Bounded selector ownership registry.
mod chat_selector_ownership;
/// Pure selector window policy.
mod chat_selector_policy;
/// Selector SQLite publication, forget, and GC helpers.
mod chat_selector_publish;
/// Selector state and mapping snapshots.
mod chat_selector_snapshot;
/// Selector SQLite mapping, allocation, and lease store.
mod chat_selector_store;
/// Qdrant client.
mod qdrant;
/// Qdrant indexing helpers.
mod qdrant_index;
/// Selector Qdrant operations.
mod qdrant_selector;
/// LLM usage accounting.
mod usage;
#[cfg(test)]
pub(crate) use usage::format_cost;
pub(crate) use usage::{
    KIND_CHAT, KIND_CHAT_RETRY, KIND_CHAT_SEARCH_SELECTOR, KIND_FEATURE_TITLE, KIND_MEDIA_DESCRIBE,
    KIND_SCHEDULED_TASK, KIND_STATUS_REPAIR, KIND_VOICE_STT, Usage, UsageQuery, UsageSite, prune,
    report,
};
/// Daily chat audit.
mod chat_audit;
/// Bounded digest for the daily chat audit.
mod chat_audit_digest;
/// Chat audit GitHub duplicate lookup.
mod chat_audit_github;
/// Chat audit model call and JSONL parser.
mod chat_audit_llm;
/// Durable log lines attached to chat-audit issues.
mod chat_audit_logs;
/// Chat audit deterministic rendering.
mod chat_audit_render;
/// Runtime chat incidents.
mod chat_incidents;
/// Repository inspection tool.
mod code_inspect;
/// Inspect path normalization, allowlist, and snapshot confinement checks.
mod code_inspect_path;
/// Staged `inspect_code` pipeline and progress phases.
mod code_inspect_stage;
/// Chat-audit queue writer.
mod improve_audit;
/// Self-improvement commands.
mod improve_commands;
/// Self-improvement persistence.
mod improve_store;
/// Self-improvement views.
mod improve_views;
/// Credential scanner shared by memory flagging and egress sanitizers.
mod memory_credential;
/// Memory injection guard.
mod memory_guard;
/// Self-improvement pipeline.
mod self_improve;
/// Bot self-memory.
mod self_memory;
/// Runtime settings facade.
mod settings;
pub(crate) use settings::Settings;
/// Cookie jar preparation.
mod cookies;
#[cfg(test)]
pub(crate) use cookies::tiktok_page_cookies;
pub(crate) use cookies::{
    process_cookies_async, tiktok_page_cookies_async, validate_cookie_jar_async,
};
/// SQLite access helpers.
mod database;
/// Revalidated destinations for deferred chat actions.
mod dialogue_action;
/// Read-only relation evidence for search and recall.
mod dialogue_evidence;
/// Verified per-turn dialogue links.
mod dialogue_graph;
/// Verified graph context for interactive prompts and routing.
mod dialogue_replay;
/// Bounded dialogue rendering for replay and routing.
mod dialogue_view;
pub(crate) use database::{
    chat_router_row, delete_chat_router_row, group_enabled, open_database, remember_chat,
    set_chat_router_row, set_group_enabled,
};
/// Failure diagnostics and trace events.
mod diagnostics;
pub(crate) use diagnostics::{
    DownloadFailure, FailureDiagnostic, format_failure_context, is_limit_skip,
    limit_selection_detail, log_limit_skip, only_limit_skips, record_failure,
    record_failure_with_events, report_incomplete_delivery, source_user_diagnostic, trace_event,
};
/// Link detection and resolution.
mod links;
pub(crate) use links::{
    allowed_url, first_link, resolve_short_link, short_link_family, short_link_host_allowed,
};
#[cfg(test)]
pub(crate) use links::{canonical_short_target, short_link_contact_allowed};
/// Browser header emulation.
mod browser;
/// Garage object storage.
mod garage;
/// Media discovery and selection.
mod media;
/// Media description calls.
mod media_describe;
/// Media ingestion.
mod media_ingest;
/// Media sending.
mod media_send;
/// Media storage.
mod media_store;
/// On-demand vision transcription of archived images.
mod media_transcribe;
/// Shared vision endpoint transport for descriptions and transcriptions.
mod media_vision;
/// URL reading pipeline.
mod read_url;
/// URL attachment handling.
mod read_url_attachment;
/// URL cache.
mod read_url_cache;
/// HTML extraction.
mod read_url_html;
/// Progress timing and phase texts for the URL reader and attachments.
mod read_url_progress;
/// Site-specific readers.
mod read_url_sites;
/// Telegram page readers.
mod read_url_telegram;
/// Text extraction.
mod read_url_text;
pub(crate) use media::{MediaFile, MediaKind, Selection, disk_usage_async, select_media_async};
#[cfg(test)]
pub(crate) use media::{disk_usage, media_kind, select_media};
/// External process execution helpers.
mod process;
pub(crate) use process::DownloadProcess;
#[cfg(test)]
pub(crate) use process::stderr_detail;
/// Image extraction and metadata.
mod images;
#[cfg(test)]
pub(crate) use images::collect_images;
pub(crate) use images::{
    ImageMetadata, extract_images, extract_tiktok_images, image_cdn_url, image_extension,
    image_source, permitted_ipv4,
};
/// Twitter image extraction.
mod twitter_images;
pub(crate) use twitter_images::{
    TwitterImagesError, extract_twitter_images, twitter_image_extension, twitter_status_id,
};
/// Image fetching and caching.
mod image_fetch;
pub(crate) use image_fetch::{add_images, pinned_client, pinned_client_rotated};
#[cfg(test)]
pub(crate) use image_fetch::{rotate_addresses, save_image_response};
/// `YouTube` probing and filtering.
mod youtube;
#[cfg(test)]
pub(crate) use youtube::{
    choose_youtube_mp4, duration_filter, reject_reason, youtube_reject_reason,
};
pub(crate) use youtube::{probe_youtube_mp4, youtube_duration_filter, youtube_single_video};
/// Download orchestration.
mod download;
pub(crate) use download::{
    DownloadResult, clear_failed_attempt, download_with_timeout, retryable_output,
};
/// Cookie refresh on authentication failure.
mod cookie_refresh;
pub(crate) use cookie_refresh::{
    cookie_source, is_cookie_auth_detail, refresh_after_auth_failure, request_cookie_refresh,
};
/// Sticker catalog and replies.
mod stickers;
#[cfg(test)]
pub(crate) use stickers::{
    BARANKI_GNU, GRUSTNO_VEZDE, MOLODCY, PIDORA_OTVET, PIZDA, RULES, StickerEntry, TRACTORIST,
};
pub(crate) use stickers::{
    StickerCatalog, StickerReplies, load_sticker_catalog, load_sticker_replies, sticker_by_name,
    sticker_rule,
};
/// Video download pipeline.
mod download_videos;
pub(crate) use download_videos::download_videos;
/// Download attempt helpers.
mod download_attempt;
#[cfg(test)]
pub(crate) use download_attempt::{attempt_deadline, attempt_outcome, download_selected_attempt};
pub(crate) use download_attempt::{
    attempt_result, download_bounded, download_default, download_selected, timed_out,
};
/// Media caption composition.
mod caption;
#[cfg(test)]
pub(crate) use caption::escape_html_attribute;
pub(crate) use caption::{caption_text, media_caption, source_comment};
/// Video probing and conversion via ffmpeg.
mod video_convert;
pub(crate) use video_convert::{
    convert_video, convertible_video, require_video_audio, video_dimensions,
};
/// Attachment image preparation.
mod attachment_image;
/// Attachment sending.
mod attachment_send;
/// Vision description of attachments.
mod attachment_vision;
/// Size-bounded HTTP fetches.
mod bounded_fetch;
/// Media delivery batching.
mod delivery;
/// Host cooldown after a server-provided rate-limit window.
mod fetch_cooldown;
/// Fetch failure taxonomy and retry classification.
mod fetch_error;
/// Image downscaling for vision.
mod image_downscale;
pub(crate) use delivery::{
    DeliveryItem, DeliveryReport, DeliveryTarget, deliver_fresh, deliver_items,
    record_media_delivery,
};
#[cfg(test)]
pub(crate) use delivery::{SendPolicy, send_media_to, send_single_media_to};
/// Source message deletion.
mod source_message;
pub(crate) use source_message::delete_source;
/// Update handlers.
mod handler;
pub(crate) use handler::{handle_callback_query, handle_message};
/// Group settings commands.
mod group_settings;
pub(crate) use group_settings::{handle_command, maksut_command};
/// Download directory cleanup.
mod cleanup;
pub(crate) use cleanup::cleanup_old_downloads;
/// Owner-facing chat inventory and per-chat memory.
mod chat_admin;
/// Web server startup.
mod web;
/// Web API endpoints.
mod web_api;
/// `/api/chats` endpoints.
mod web_api_chats;
/// `/api/config` endpoints.
mod web_api_config;
/// Scheduled task web API.
mod web_api_tasks;
/// Web authentication.
mod web_auth;
/// Web configuration editor.
mod web_config;
/// Document persistence and dotted-path edits for the config editor.
mod web_config_file;
/// Metadata (kinds, labels, defaults) of the editable config surface.
mod web_config_meta;
/// Web static assets.
mod web_static;

/// User agent for `TikTok` requests.
const TIKTOK_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:147.0) Gecko/20100101 Firefox/147.0";

/// Builds the Telegram bot client.
///
/// # Errors
///
/// Returns an error when the HTTP client cannot be built.
pub(crate) fn telegram_bot(token: String) -> Result<Bot, Error> {
    // Proxy tunnels close idle sockets before reqwest's 90s pool default.
    // Don't use teloxide's default_reqwest_settings because it hardcodes a 17s timeout.
    let telegram = &config().telegram;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(telegram.connect_timeout_secs))
        .timeout(Duration::from_secs(telegram.request_timeout_secs))
        .pool_idle_timeout(Duration::from_secs(telegram.pool_idle_timeout_secs))
        .tcp_keepalive(Duration::from_secs(telegram.tcp_keepalive_secs))
        .tcp_nodelay(true)
        .build()?;
    Ok(Bot::with_client(token, client))
}

/// Runs the bot until shutdown.
///
/// # Panics
///
/// Panics when the Tokio runtime cannot be built.
#[tokio::main]
async fn main() -> ExitCode {
    let mut cfg = match Settings::load().await {
        Ok(cfg) => cfg,
        Err(reason) => {
            writeln!(stderr(), "{reason}").unwrap_or_else(|error| {
                tracing::error!(%error, "unable to report configuration error");
            });
            return ExitCode::FAILURE;
        }
    };
    let token = match env::var("BOT_TOKEN") {
        Ok(token) if !token.trim().is_empty() => token,
        _ => {
            tracing::error!("BOT_TOKEN is required");
            return ExitCode::FAILURE;
        }
    };
    cleanup_old_downloads(&cfg.download_dir);
    let Ok(bot) = telegram_bot(token.clone()) else {
        tracing::error!("Unable to initialize Telegram HTTP client");
        return ExitCode::FAILURE;
    };
    cfg.bot_username = loop {
        match bot.get_me().await {
            Ok(me) => {
                // Inline mode is a BotFather switch; this flag only reports it,
                // so an operator can see why `@bot <question>` stays silent.
                tracing::info!(
                    supports_inline_queries = me.supports_inline_queries,
                    "telegram bot capabilities"
                );
                break me.user.username.unwrap_or_default();
            }
            Err(teloxide::RequestError::Network(err)) => {
                tracing::warn!(
                    timeout = err.is_timeout(),
                    connect = err.is_connect(),
                    "unable to identify bot, retrying in 3s"
                );
                time::sleep(Duration::from_secs(3)).await;
            }
            Err(teloxide::RequestError::RetryAfter(wait)) => {
                time::sleep(wait.duration()).await;
            }
            Err(_) => {
                tracing::error!(kind = "request", "unable to identify bot");
                return ExitCode::FAILURE;
            }
        }
    };
    cfg.sticker_replies = load_sticker_replies(&bot).await;
    cfg.bot = Some(bot.clone());
    tracing::info!(
        username = %cfg.bot_username,
        owner_id = cfg.owner_id.0,
        chat_enabled = cfg.chat.is_some(),
        router = ?config().router.mode,
        "bot identified"
    );
    let settings = Arc::new(cfg);
    let catalog_cfg = Arc::clone(&settings);
    let catalog_bot = bot.clone();
    let _catalog_task: JoinHandle<()> = tokio::spawn(async move {
        let catalog = load_sticker_catalog(&catalog_bot).await;
        *catalog_cfg.sticker_catalog.write().await = catalog;
    });
    let _maintenance_task: JoinHandle<()> = tokio::spawn(memory_maintenance(Arc::clone(&settings)));
    let _authors_task = tokio::spawn(chat_authors::maintenance(Arc::clone(&settings)));
    let _indexer_task = tokio::spawn(chat_embeddings::chat_indexer(Arc::clone(&settings)));
    let _selector_indexer_task = tokio::spawn(chat_selector_lifecycle::selector_indexer(
        Arc::clone(&settings),
    ));
    let _notifier_task: JoinHandle<()> = tokio::spawn(self_improve::improvement_notifier(
        bot.clone(),
        Arc::clone(&settings),
    ));
    let _audit_task: JoinHandle<()> = tokio::spawn(chat_audit::daily(Arc::clone(&settings)));
    let _scheduled_task: JoinHandle<()> =
        tokio::spawn(scheduled_runner::worker(Arc::clone(&settings)));
    tracing::info!("background tasks started");
    web::start(Arc::clone(&settings));
    let handler = dptree::entry()
        .branch(Update::filter_message().endpoint(message_endpoint))
        .branch(Update::filter_callback_query().endpoint(callback_endpoint))
        .branch(Update::filter_inline_query().endpoint(inline_endpoint))
        .branch(Update::filter_chosen_inline_result().endpoint(chosen_inline_endpoint));
    Dispatcher::builder(bot, handler)
        // Distribute by nothing (rather than chat id): a slow download in one
        // chat must not serialize unrelated messages or conversations.
        .distribution_function(|_| None::<i64>)
        .dependencies(teloxide::dptree::deps![settings])
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;
    ExitCode::SUCCESS
}

/// Handles one incoming message update.
///
/// # Errors
///
/// Returns the handler's error when replying through Telegram fails.
async fn message_endpoint(bot: Bot, message: Message, cfg: Arc<Settings>) -> ResponseResult<()> {
    Box::pin(handle_message(bot, message, cfg)).await
}

/// Handles one incoming callback query.
///
/// # Errors
///
/// Returns the handler's error when answering through Telegram fails.
async fn callback_endpoint(
    bot: Bot,
    query: CallbackQuery,
    cfg: Arc<Settings>,
) -> ResponseResult<()> {
    handle_callback_query(bot, query, cfg).await
}

/// Answers one inline query (no model call; Telegram waits seconds).
///
/// # Errors
///
/// Returns the Telegram error when `answerInlineQuery` fails.
async fn inline_endpoint(bot: Bot, query: InlineQuery, cfg: Arc<Settings>) -> ResponseResult<()> {
    inline::handle_query(&bot, query, &cfg).await
}

/// Starts the answer for a sent inline result; the update returns at once.
///
/// # Errors
///
/// Never fails: the answer is generated and edited in a detached task.
async fn chosen_inline_endpoint(
    bot: Bot,
    chosen: ChosenInlineResult,
    cfg: Arc<Settings>,
) -> ResponseResult<()> {
    inline::handle_chosen(&bot, chosen, &cfg).await;
    Ok(())
}

#[cfg(test)]
mod addressing_test;
#[cfg(test)]
mod attachment_image_test;
#[cfg(test)]
mod attachment_vision_test;
#[cfg(test)]
mod bounded_fetch_test;
#[cfg(test)]
mod browser_test;
#[cfg(test)]
mod caption_test;
#[cfg(test)]
mod chat_admin_test;
#[cfg(test)]
mod chat_audit_github_test;
#[cfg(test)]
mod chat_audit_test;
#[cfg(test)]
mod chat_authors_test;
#[cfg(test)]
mod chat_bm25_test;
#[cfg(test)]
mod chat_delivery_test;
#[cfg(test)]
mod chat_doc_test;
#[cfg(test)]
mod chat_embeddings_test;
#[cfg(test)]
mod chat_incidents_test;
#[cfg(test)]
mod chat_profile_test;
#[cfg(test)]
mod chat_recall_orchestration_test;
#[cfg(test)]
mod chat_recall_plan_test;
#[cfg(test)]
mod chat_recall_test;
#[cfg(test)]
mod chat_search_recent_test;
#[cfg(test)]
mod chat_search_selector_client_test;
#[cfg(test)]
mod chat_search_selector_neighbors_test;
#[cfg(test)]
mod chat_search_selector_policy_test;
#[cfg(test)]
mod chat_search_selector_test;
#[cfg(test)]
mod chat_selector_discovery_test;
#[cfg(test)]
mod chat_selector_index_test;
#[cfg(test)]
mod chat_selector_lifecycle_test;
#[cfg(test)]
mod chat_selector_policy_test;
#[cfg(test)]
mod chat_settings_test;

#[cfg(test)]
mod chat_stub_test;

#[cfg(test)]
mod tool_progress_test;

#[cfg(test)]
mod message_edit_test;

#[cfg(test)]
mod chat_prefs_test;

#[cfg(test)]
mod inline_access_test;

#[cfg(test)]
mod chat_status_test;
#[cfg(test)]
mod time_fmt_test;

#[cfg(test)]
mod attention_test;
#[cfg(test)]
mod chat_test;
#[cfg(test)]
mod chat_tools_test;
#[cfg(test)]
mod cleanup_test;
#[cfg(test)]
mod code_inspect_test;
#[cfg(test)]
mod config_test;
#[cfg(test)]
mod cookie_refresh_test;
#[cfg(test)]
mod cookies_test;
#[cfg(test)]
mod database_test;
#[cfg(test)]
mod delivery_test;
#[cfg(test)]
mod diagnostics_test;
#[cfg(test)]
mod dialogue_action_test;
#[cfg(test)]
mod dialogue_evidence_test;
#[cfg(test)]
mod dialogue_graph_test;
#[cfg(test)]
mod dialogue_replay_test;
#[cfg(test)]
mod dialogue_view_test;
#[cfg(test)]
mod download_test;
#[cfg(test)]
mod download_videos_test;
#[cfg(test)]
mod feature_support;
#[cfg(test)]
mod fetch_cooldown_test;
#[cfg(test)]
mod fetch_error_test;
#[cfg(test)]
mod github_tools_test;
#[cfg(test)]
mod handler_test;
#[cfg(test)]
mod ignore_window_test;
#[cfg(test)]
mod image_downscale_test;
#[cfg(test)]
mod image_fetch_test;
#[cfg(test)]
mod images_test;
#[cfg(test)]
mod inline_test;
#[cfg(test)]
mod links_test;
#[cfg(test)]
mod log_fields_test;
#[cfg(test)]
mod log_redact_test;
#[cfg(test)]
mod logging_test;
#[cfg(test)]
mod media_cache_test;
#[cfg(test)]
mod media_ingest_test;
#[cfg(test)]
mod media_store_test;
#[cfg(test)]
mod media_test;
#[cfg(test)]
mod media_transcribe_test;
#[cfg(test)]
mod memory_test;
#[cfg(test)]
mod office_doc_test;
#[cfg(test)]
mod office_xml_test;
#[cfg(test)]
mod office_zip_test;
#[cfg(test)]
mod process_test;
#[cfg(test)]
mod python_sandbox_test;
#[cfg(test)]
mod qdrant_selector_test;
#[cfg(test)]
mod qdrant_test;
#[cfg(test)]
mod read_url_attachment_test;
#[cfg(test)]
mod read_url_test;
#[cfg(test)]
mod reasoning_test;
#[cfg(test)]
mod reply_target_regression_test;
#[cfg(test)]
mod reply_target_test;
#[cfg(test)]
mod research_attachments_test;
#[cfg(test)]
mod research_registry_test;
#[cfg(test)]
mod research_test;
#[cfg(test)]
mod retry_macro_test;
#[cfg(test)]
mod retry_test;
#[cfg(test)]
mod rich_message_test;
#[cfg(test)]
mod router_test;
#[cfg(test)]
mod scheduled_chat_manage_test;
#[cfg(test)]
mod scheduled_chat_test;
#[cfg(test)]
mod scheduled_cron_test;
#[cfg(test)]
mod scheduled_tasks_test;
#[cfg(test)]
mod search_retry_test;
#[cfg(test)]
mod self_improve_test;
#[cfg(test)]
mod sticker_recipient_delivery_test;
#[cfg(test)]
mod sticker_recipient_test;
#[cfg(test)]
mod stickers_test;
#[cfg(test)]
mod telegram_file_retry_test;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tool_registry_test;
#[cfg(test)]
mod torrent_test;
#[cfg(test)]
mod usage_test;
#[cfg(test)]
mod user_errors_test;
#[cfg(test)]
mod video_convert_test;
#[cfg(test)]
mod voice_stt_test;
#[cfg(test)]
mod voice_test;
#[cfg(test)]
mod web_api_test;
#[cfg(test)]
mod web_auth_test;
#[cfg(test)]
mod web_config_test;
#[cfg(test)]
mod youtube_test;
