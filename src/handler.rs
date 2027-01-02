use crate::*;
use teloxide::types::{Chat, User};
use tokio::task::spawn_blocking;

/// The stored chat kind for the `chats` table.
fn chat_kind(chat: &Chat) -> &'static str {
    if chat.is_private() {
        "private"
    } else if chat.is_supergroup() {
        "supergroup"
    } else if chat.is_group() {
        "group"
    } else if chat.is_channel() {
        "channel"
    } else {
        ""
    }
}

/// Returns the deadline `seconds` from now, logging when the clock cannot hold it.
fn deadline_after(seconds: u64) -> time::Instant {
    let now = time::Instant::now();
    now.checked_add(Duration::from_secs(seconds))
        .unwrap_or_else(|| {
            tracing::error!(seconds, "deadline overflows the instant range");
            now
        })
}

/// Replies with the sticker for the first standalone «да»/«нет» in the message.
/// Only the owner can trigger actions; other participants are read-only.
async fn reply_with_sticker(bot: &Bot, message: &Message, cfg: &Settings, text: &str) -> bool {
    if message
        .from
        .as_ref()
        .is_none_or(|user| user.id != cfg.owner_id)
    {
        return false;
    }
    let Some(unique_id) = sticker_rule(text) else {
        return false;
    };
    let Some(file_id) = cfg.sticker_replies.file_id(unique_id) else {
        return false;
    };
    if !message.chat.is_private() {
        if message.reply_to_message().is_some()
            || addressing::address_kind(message, text, &cfg.bot_username)
                != addressing::AddressKind::None
        {
            return false;
        }
        if let Some(chat) = cfg.chat.as_ref()
            && chat
                .followup_active(chat_attention::BranchScope::from_message(message))
                .await
        {
            return false;
        }
        if !group_enabled(&cfg.database, message.chat.id)
            .await
            .is_ok_and(|enabled| enabled)
        {
            return false;
        }
    }
    let (improve_dir, owner_id) = (cfg.self_improve_dir.clone(), cfg.owner_id);
    if spawn_blocking(move || self_improve::has_pending_decision(&improve_dir, owner_id))
        .await
        .unwrap_or(false)
    {
        return false;
    }
    let deadline = rich_message::delivery_deadline();
    let anchor = chat_delivery::StickerAnchor {
        reply_to: message.id,
        allow_missing: true,
        thread_id: reply_target::message_thread_id(message),
    };
    match sticker_once(deadline, bot, message.chat.id, anchor, file_id).await {
        Ok(sent) => {
            let receipt = rich_message::MessageReceipt::from_message(message.chat.id, &sent);
            let record = RecordMessage::new(message.chat.id, 0, "максут", "assistant", "[стикер]")
                .with_message_id(Some(receipt.message_id))
                .with_flags(FLAG_JUNK)
                .with_thread_id(reply_target::topic_key(message).stored())
                .with_dialogue_links(receipt.reply_to, Some(message.id.0));
            if let Err(error) = record_message(&cfg.database, record).await {
                tracing::debug!(%error, "sticker record failed");
            }
        }
        Err(failure) => {
            chat_delivery::log_sticker_failure(message, chat_delivery::sticker_failure(&failure));
        }
    }
    true
}

/// One incoming message after the cheap gates have passed.
struct TurnInput<'turn> {
    /// Bot handle used for downloads and replies.
    bot: &'turn Bot,
    /// Incoming message.
    message: &'turn Message,
    /// Bot settings.
    cfg: &'turn Arc<Settings>,
    /// Verified human sender.
    sender: &'turn User,
    /// Display name of the sender.
    sender_name: &'turn str,
    /// Text or caption that started the turn.
    typed: &'turn str,
    /// Image attached to this message.
    current_media: Option<(FileId, String)>,
    /// Image attached to the quoted message.
    reply_media: Option<(FileId, String)>,
    /// Arrival time of the message.
    now: i64,
    /// Whether the sender is the owner.
    owner: bool,
    /// Whether the sender is currently ignored.
    sender_ignored: bool,
    /// Whether replies to the sender are ignored.
    reply_ignored: bool,
}

/// Everything the routing stage needs after voice and document resolution.
struct RoutedMessage<'turn> {
    /// Bot handle used for downloads and replies.
    bot: &'turn Bot,
    /// Incoming message.
    message: &'turn Message,
    /// Bot settings.
    cfg: &'turn Arc<Settings>,
    /// Verified human sender.
    sender: &'turn User,
    /// Display name of the sender.
    sender_name: &'turn str,
    /// Text or caption that started the turn.
    typed: &'turn str,
    /// Text after voice and document resolution.
    resolved_text: &'turn str,
    /// Text checked for prompt injection.
    injection_text: &'turn str,
    /// Raw text recorded in the transcript.
    raw_log_text: &'turn str,
    /// Whether the message was forwarded.
    forwarded: bool,
    /// Message flags computed so far.
    flags: i64,
    /// Strict flags already computed for media and document gates.
    strict_flags: i64,
    /// Image attached to this message.
    current_media: Option<(FileId, String)>,
    /// Image attached to the quoted message.
    reply_media: Option<(FileId, String)>,
    /// Arrival time of the message.
    now: i64,
    /// Whether the sender is currently ignored.
    sender_ignored: bool,
    /// Whether replies to the sender are ignored.
    reply_ignored: bool,
}

/// A link awaiting cache lookup and download.
struct LinkJob<'turn> {
    /// Bot handle used for downloads and replies.
    bot: &'turn Bot,
    /// Message that carried the link.
    message: &'turn Message,
    /// Bot settings.
    cfg: &'turn Arc<Settings>,
    /// Verified human sender.
    sender: &'turn User,
    /// Link to download.
    url: &'turn Url,
    /// Cache key of the link.
    key: &'turn str,
}

/// A link download in progress.
struct DeliveryJob<'turn> {
    /// Bot handle used for downloads and replies.
    bot: &'turn Bot,
    /// Message that carried the link.
    message: &'turn Message,
    /// Bot settings.
    cfg: &'turn Arc<Settings>,
    /// Verified human sender.
    sender: &'turn User,
    /// Link to download.
    url: &'turn Url,
    /// Cache key of the link.
    key: &'turn str,
    /// Overall deadline shared by download and delivery.
    deadline: time::Instant,
    /// Moment the download started, used for timing reports.
    download_started: time::Instant,
}

/// Records one user message, logging storage failures instead of aborting.
async fn record_turn(
    pool: &SqlitePool,
    message: &Message,
    sender: &User,
    sender_name: &str,
    log_text: &str,
    flags: i64,
) {
    let record = user_record(
        message,
        sender.id.0.cast_signed(),
        sender_name,
        log_text,
        flags,
    );
    if let Err(error) = record_message(pool, record).await {
        tracing::debug!(%error, "message record failed");
    }
}

/// Skips downloads when the group has been disabled.
async fn check_group(pool: &SqlitePool, chat_id: ChatId, url: &Url) -> bool {
    match group_enabled(pool, chat_id).await {
        Ok(true) => true,
        Ok(false) => {
            tracing::debug!(reason = "group disabled", "download skipped");
            false
        }
        Err(_) => {
            let diag = FailureDiagnostic::new("settings", "Database unavailable");
            record_failure(pool, url, diag).await;
            false
        }
    }
}

/// Whether the configured owner sent this message.
fn turn_owner(message: &Message, cfg: &Settings) -> bool {
    message
        .from
        .as_ref()
        .is_some_and(|user| user.id == cfg.owner_id)
}

/// Ignores the sender when a group message looks like prompt injection.
async fn ignore_injection(turn: &RoutedMessage<'_>, log_text: &str) -> bool {
    if turn.message.chat.is_private() {
        return false;
    }
    let group = turn.message.chat.is_group() || turn.message.chat.is_supergroup();
    if !group
        || !memory_guard::injection_attempt(turn.injection_text)
        || !group_enabled(&turn.cfg.database, turn.message.chat.id)
            .await
            .is_ok_and(|enabled| enabled)
    {
        return false;
    }
    if let Err(error) = ignore_user(
        &turn.cfg.database,
        turn.sender.id,
        turn.now,
        turn.message.chat.id,
        turn.message.id.0,
    )
    .await
    {
        tracing::error!("Ignore write failed: {error}");
    }
    tracing::info!(reason = "injection", "user ignored");
    record_turn(
        &turn.cfg.database,
        turn.message,
        turn.sender,
        turn.sender_name,
        log_text,
        turn.flags | FLAG_INJECTION | FLAG_IGNORED,
    )
    .await;
    true
}

/// Routes a resolved message to a command, the chat turn or the download path.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn route_message(
    mut turn: RoutedMessage<'_>,
    original_prompt_blank: bool,
) -> ResponseResult<()> {
    let raw_log_text = turn.raw_log_text;
    let log_body = turn
        .forwarded
        .then(|| format!("[переслано] {raw_log_text}"));
    let log_text = log_body.as_deref().unwrap_or(raw_log_text);
    if skip_ignored(&turn, log_text).await {
        return Ok(());
    }
    let media = take_media(&mut turn);
    if turn.resolved_text.is_empty() && media.is_none() && turn.message.sticker().is_none() {
        tracing::debug!(reason = "empty after reply filter", "message skipped");
        return Ok(());
    }
    if turn.typed.trim_start().starts_with('/') {
        return command_turn(&mut turn, log_text).await;
    }
    if !chat_routable(&turn, log_text).await {
        return Ok(());
    }
    record_turn(
        &turn.cfg.database,
        turn.message,
        turn.sender,
        turn.sender_name,
        log_text,
        turn.flags,
    )
    .await;
    media_ingest::spawn(
        turn.bot,
        turn.cfg,
        turn.message,
        turn.strict_flags | turn.flags,
    );
    if owner_text_handled(&turn).await {
        return Ok(());
    }
    reply_or_link(&turn, original_prompt_blank).await
}

/// Records and reports messages that must be skipped before routing.
async fn skip_ignored(turn: &RoutedMessage<'_>, log_text: &str) -> bool {
    if turn.sender_ignored {
        tracing::info!(reason = "ignored", "message skipped");
        record_turn(
            &turn.cfg.database,
            turn.message,
            turn.sender,
            turn.sender_name,
            log_text,
            turn.flags | FLAG_IGNORED,
        )
        .await;
        return true;
    }
    !turn_owner(turn.message, turn.cfg) && ignore_injection(turn, log_text).await
}

/// Picks the media the turn reacts to, preferring the current message.
fn take_media(turn: &mut RoutedMessage<'_>) -> Option<(FileId, String)> {
    let media = turn.current_media.take();
    if media.is_some() || turn.reply_ignored {
        return media;
    }
    turn.reply_media.take()
}

/// Records and reports a chat that cannot be routed, reporting whether routing continues.
async fn chat_routable(turn: &RoutedMessage<'_>, log_text: &str) -> bool {
    if turn.message.chat.is_private() {
        if turn.sender.id == turn.cfg.owner_id {
            return true;
        }
        tracing::info!(reason = "private non-owner", "message skipped");
        record_turn(
            &turn.cfg.database,
            turn.message,
            turn.sender,
            turn.sender_name,
            log_text,
            turn.flags,
        )
        .await;
        return false;
    }
    if !turn.message.chat.is_group() && !turn.message.chat.is_supergroup() {
        tracing::debug!(reason = "unsupported chat kind", "message skipped");
        return false;
    }
    true
}

/// Runs the self-improvement owner hook for a private owner message.
async fn owner_text_handled(turn: &RoutedMessage<'_>) -> bool {
    turn_owner(turn.message, turn.cfg)
        && turn.message.chat.is_private()
        && self_improve::handle_owner_text(turn.bot, turn.message, turn.cfg, turn.typed).await
}

/// Sends the sticker or chat reply for a text-only message, or starts a download.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn reply_or_link(
    turn: &RoutedMessage<'_>,
    original_prompt_blank: bool,
) -> ResponseResult<()> {
    let Some(url) = first_link(turn.typed) else {
        if reply_with_sticker(turn.bot, turn.message, turn.cfg, turn.typed).await {
            tracing::debug!(reason = "owner sticker", "message handled");
            return Ok(());
        }
        tracing::debug!(followup = turn.reply_ignored, "routing: chat turn");
        reply_with_chat(
            turn.bot,
            turn.message,
            turn.cfg,
            turn.sender,
            turn.sender_name,
            InboundText {
                text: turn.resolved_text,
                original_prompt_blank,
            },
            turn.reply_ignored,
        )
        .await;
        return Ok(());
    };
    let key = cache_key(turn.bot.token(), &url);
    let job = LinkJob {
        bot: turn.bot,
        message: turn.message,
        cfg: turn.cfg,
        sender: turn.sender,
        url: &url,
        key: &key,
    };
    handle_link(&job).await
}

/// Records and runs a slash command, which always ends the turn.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn command_turn(turn: &mut RoutedMessage<'_>, log_text: &str) -> ResponseResult<()> {
    tracing::debug!("routing: command");
    turn.flags |= FLAG_JUNK;
    record_turn(
        &turn.cfg.database,
        turn.message,
        turn.sender,
        turn.sender_name,
        log_text,
        turn.flags,
    )
    .await;
    if self_improve::handle_improve(turn.bot, turn.message, turn.cfg, turn.typed).await {
        return Ok(());
    }
    if chat_audit::handle_command(turn.bot, turn.message, turn.cfg, turn.typed).await {
        return Ok(());
    }
    if web::handle_settings_command(turn.bot, turn.message, turn.cfg).await {
        return Ok(());
    }
    if let Some(command) = maksut_command(turn.typed, &turn.cfg.bot_username) {
        handle_command(turn.bot, turn.message, turn.cfg, command).await;
    }
    Ok(())
}

/// Hands a downloaded link to the download queue under the configured limits.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn handle_link(job: &LinkJob<'_>) -> ResponseResult<()> {
    let user_semaphore = job.cfg.user_rate_limit(job.sender.id).await;
    let Ok(_user_permit) = user_semaphore.try_acquire_owned() else {
        tracing::warn!(
            host = job.url.host_str(),
            path = job.url.path(),
            reason = "rate limit",
            "download rejected"
        );
        record_failure(
            &job.cfg.database,
            job.url,
            FailureDiagnostic::new("queue", "Rate limit"),
        )
        .await;
        return Ok(());
    };
    if !job.message.chat.is_private()
        && !check_group(&job.cfg.database, job.message.chat.id, job.url).await
    {
        return Ok(());
    }
    let Ok(_permit) = job.cfg.downloads.acquire().await else {
        tracing::warn!(
            host = job.url.host_str(),
            path = job.url.path(),
            reason = "download slot closed",
            "download rejected"
        );
        record_failure(
            &job.cfg.database,
            job.url,
            FailureDiagnostic::new("queue", "Download unavailable"),
        )
        .await;
        return Ok(());
    };
    if !job.message.chat.is_private()
        && !check_group(&job.cfg.database, job.message.chat.id, job.url).await
    {
        return Ok(());
    }
    if try_cached_delivery(job).await {
        return Ok(());
    }
    download_and_deliver(job).await
}

/// Delivers a cached publication; reports whether the message was handled.
async fn try_cached_delivery(job: &LinkJob<'_>) -> bool {
    let Ok(Some(cached)) = lookup_cache(&job.cfg.database, job.message.chat.id.0, job.key).await
    else {
        return false;
    };
    tracing::debug!(items = cached.len(), "media cache hit");
    let Some(items) = cached_delivery_items(job, &cached).await else {
        return true;
    };
    let delivery_deadline = deadline_after(config().telegram.request_timeout_secs);
    let mut report = deliver_items(
        DeliveryTarget {
            bot: job.bot,
            chat_id: job.message.chat.id,
            thread_id: reply_target::message_thread_id(job.message),
            reply_to: None,
            allow_missing: false,
        },
        items,
        job.cfg.max_media_bytes,
        false,
        delivery_deadline,
    )
    .await;
    finish_cached_delivery(job, &mut report).await
}

/// Builds cached delivery items, reporting a caption failure to the chat.
async fn cached_delivery_items<'cache>(
    job: &LinkJob<'_>,
    cached: &'cache [CachedMedia],
) -> Option<Vec<DeliveryItem<'cache>>> {
    let mut items = Vec::with_capacity(cached.len());
    for item in cached {
        let caption = match media_caption(job.sender, job.url, item.description.as_deref()) {
            Ok(caption) => caption,
            Err(reason) => {
                record_failure(
                    &job.cfg.database,
                    job.url,
                    FailureDiagnostic::new("caption", "Caption too long"),
                )
                .await;
                let _: bool =
                    rich_message::send_quiet_message(job.bot, job.message.chat.id, reason).await;
                return None;
            }
        };
        items.push(DeliveryItem {
            input: Some(InputFile::file_id(FileId(item.file_id.clone()))),
            kind: item.kind,
            caption,
            description: item.description.as_deref(),
        });
    }
    Some(items)
}

/// Records a cached delivery, reporting whether the message was handled.
async fn finish_cached_delivery(job: &LinkJob<'_>, report: &mut DeliveryReport) -> bool {
    let Some(error) = report.error.take() else {
        record_media_delivery(
            &job.cfg.database,
            job.message.chat.id,
            job.url,
            report,
            Some(job.message.id.0),
            reply_target::topic_key(job.message).stored(),
        )
        .await;
        delete_source(job.bot, job.message).await;
        return true;
    };
    if error.invalid_cached_file
        && let Err(failure) =
            invalidate_cache(&job.cfg.database, job.message.chat.id.0, job.key).await
    {
        tracing::warn!(%failure, "media cache invalidation failed");
    }
    if report.delivered != 0 {
        record_media_delivery(
            &job.cfg.database,
            job.message.chat.id,
            job.url,
            report,
            Some(job.message.id.0),
            reply_target::topic_key(job.message).stored(),
        )
        .await;
    }
    if !error.invalid_cached_file || report.delivered != 0 {
        record_failure(&job.cfg.database, job.url, error.diagnostic).await;
        let warning = format!(
            "Не все медиа доставлены; исходная ссылка сохранена. {}",
            error.reason
        );
        let _: bool = rich_message::send_quiet_message(job.bot, job.message.chat.id, warning).await;
        return true;
    }
    false
}

/// Downloads a link and delivers the result.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn download_and_deliver(job: &LinkJob<'_>) -> ResponseResult<()> {
    let deadline = deadline_after(config().media.download_timeout_secs);
    let download_started = time::Instant::now();
    let delivery = DeliveryJob {
        bot: job.bot,
        message: job.message,
        cfg: job.cfg,
        sender: job.sender,
        url: job.url,
        key: job.key,
        deadline,
        download_started,
    };
    let Some((_dir, result)) = download_media(&delivery).await else {
        return Ok(());
    };
    finish_delivery(&delivery, result).await
}

/// Runs the download, reporting failures to the user along the way.
async fn download_media(job: &DeliveryJob<'_>) -> Option<(tempfile::TempDir, DownloadResult)> {
    let Ok(dir) = tempfile::Builder::new()
        .prefix("post-")
        .tempdir_in(&job.cfg.download_dir)
    else {
        record_failure(
            &job.cfg.database,
            job.url,
            FailureDiagnostic::new("storage", "Download directory unavailable"),
        )
        .await;
        let _: bool = rich_message::send_quiet_message(
            job.bot,
            job.message.chat.id,
            "Не удалось создать папку загрузки.",
        )
        .await;
        return None;
    };
    let download_result = download_with_timeout(
        job.url,
        job.cfg,
        dir.path(),
        job.deadline.saturating_duration_since(time::Instant::now()),
    )
    .await;
    let result = match download_result {
        Ok(result) => result,
        Err(failure) => {
            download_failed(
                failure.diagnostic.stage,
                failure.diagnostic.detail,
                job.url,
                &failure.reason,
                job.download_started,
            );
            record_failure_with_events(
                &job.cfg.database,
                job.url,
                failure.diagnostic,
                &failure.events,
            )
            .await;
            let shown = source_user_diagnostic(failure.diagnostic, &failure.events);
            if is_limit_skip(&failure.diagnostic) {
                log_limit_skip(job.url, &failure.diagnostic);
                return None;
            }
            let mut reply = if failure.diagnostic.detail == "Download failed"
                && failure.diagnostic.stage != "metadata"
            {
                failure.reason
            } else {
                user_errors::diagnostic_message(shown, job.cfg.max_media_bytes)
            };
            reply.push_str(&format_failure_context(job.url));
            let _: bool =
                rich_message::send_quiet_message(job.bot, job.message.chat.id, reply).await;
            return None;
        }
    };
    Some((dir, result))
}

/// Delivers a completed download or reports why nothing could be sent.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn finish_delivery(job: &DeliveryJob<'_>, result: DownloadResult) -> ResponseResult<()> {
    if result.selection.files.is_empty() {
        return reject_empty_selection(job, result).await;
    }
    let report = deliver_fresh(
        DeliveryTarget {
            bot: job.bot,
            chat_id: job.message.chat.id,
            thread_id: reply_target::message_thread_id(job.message),
            reply_to: None,
            allow_missing: false,
        },
        &result,
        job.sender,
        job.url,
        job.cfg.max_media_bytes,
        job.deadline,
    )
    .await;
    if report.delivered > 0 {
        record_media_delivery(
            &job.cfg.database,
            job.message.chat.id,
            job.url,
            &report,
            Some(job.message.id.0),
            reply_target::topic_key(job.message).stored(),
        )
        .await;
    }
    let found = result.selection.files.len();
    let skipped = result.selection.skipped;
    media_finished(found, skipped, report.delivered, job.download_started);
    let complete = result.process_ok
        && !result.limited
        && !result.twitter_photos_failed
        && result.diagnostic.is_none()
        && skipped == 0
        && report.delivered == found
        && report.error.is_none();
    if complete {
        if let Some(items) = report.cached_items
            && let Err(error) =
                store_cache(&job.cfg.database, job.message.chat.id.0, job.key, &items).await
        {
            tracing::warn!(%error, "media cache store failed");
        }
        delete_source(job.bot, job.message).await;
        return Ok(());
    }
    report_incomplete_delivery(
        job.bot,
        job.message.chat.id,
        job.cfg,
        job.url,
        result,
        report,
    )
    .await;
    Ok(())
}

/// Reports a download that selected no sendable media.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn reject_empty_selection(
    job: &DeliveryJob<'_>,
    result: DownloadResult,
) -> ResponseResult<()> {
    let diagnostic = result.diagnostic.unwrap_or_else(|| {
        FailureDiagnostic::new(
            "selection",
            limit_selection_detail(&result.selection).unwrap_or(if result.selection.skipped != 0 {
                "Media skipped"
            } else {
                "No sendable media"
            }),
        )
    });
    let mut events = result.events;
    media_not_selected(diagnostic.stage, diagnostic.detail, job.url);
    if events.is_empty() {
        trace_event(&mut events, diagnostic);
    }
    record_failure_with_events(&job.cfg.database, job.url, diagnostic, &events).await;
    let shown = source_user_diagnostic(diagnostic, &events);
    if is_limit_skip(&diagnostic)
        && only_limit_skips(&result.selection)
        && !result.twitter_photos_failed
    {
        log_limit_skip(job.url, &diagnostic);
        return Ok(());
    }
    let mut reply = user_errors::diagnostic_message(shown, job.cfg.max_media_bytes);
    reply.push_str(&format_failure_context(job.url));
    let _: bool = rich_message::send_quiet_message(job.bot, job.message.chat.id, reply).await;
    Ok(())
}

/// Resolves voice and document text, then routes the turn.
///
/// # Errors
///
/// Returns the Telegram error surfaced by the message handlers.
async fn run_turn(turn: TurnInput<'_>) -> ResponseResult<()> {
    let TurnInput {
        bot,
        message,
        cfg,
        sender,
        sender_name,
        typed,
        current_media,
        reply_media,
        now,
        owner,
        sender_ignored,
        reply_ignored,
    } = turn;
    let forwarded = message.forward_origin().is_some();
    let voice = voice::turn(
        bot,
        message,
        cfg,
        typed,
        owner,
        sender_ignored,
        reply_ignored,
    )
    .await;
    let after_voice = voice.text.as_deref().unwrap_or(typed);
    let doc = chat_doc::turn(
        bot,
        message,
        cfg,
        after_voice,
        owner,
        sender_ignored,
        reply_ignored,
    )
    .await;
    let resolved_text = doc.text.as_deref().unwrap_or(after_voice);
    let original_prompt_blank = !has_meaningful_input(typed, &voice, &doc);
    let has_sticker = message.sticker().is_some();
    tracing::debug!(
        voice = voice.text.is_some(),
        doc = doc.text.is_some(),
        quoted = voice.quoted || doc.quoted,
        has_media = current_media.is_some() || reply_media.is_some(),
        has_sticker,
        text_len = resolved_text.chars().count(),
        forwarded,
        "message received"
    );
    let injection_text = chat_doc::select_injection_text(
        typed,
        voice.text.as_deref(),
        voice.quoted,
        doc.text.as_deref(),
        doc.quoted,
        resolved_text,
    );
    let raw_log_text = if resolved_text.trim().is_empty() {
        "[вложение]"
    } else {
        resolved_text
    };
    let strict_flags = memory_guard::detect_flags(raw_log_text);
    let mut flags = memory_guard::detect_memory_flags(raw_log_text);
    if doc.text.is_some()
        && (strict_flags & (FLAG_INJECTION | FLAG_SECRET) != 0)
        && (!owner || (strict_flags & FLAG_SECRET != 0))
    {
        chat_doc::clear_recent_doc(message.chat.id).await;
    }
    if resolved_text.trim().is_empty()
        && (current_media.is_some() || reply_media.is_some() || has_sticker)
    {
        flags |= FLAG_JUNK;
    }
    route_message(
        RoutedMessage {
            bot,
            message,
            cfg,
            sender,
            sender_name,
            typed,
            resolved_text,
            injection_text: injection_text.as_ref(),
            raw_log_text,
            forwarded,
            flags,
            strict_flags,
            current_media,
            reply_media,
            now,
            sender_ignored,
            reply_ignored,
        },
        original_prompt_blank,
    )
    .await
}

/// Whether raw input or resolved voice/document content carried meaningful text.
fn has_meaningful_input(typed: &str, voice: &voice::VoiceTurn, doc: &chat_doc::DocTurn) -> bool {
    !typed.trim().is_empty()
        || (!voice.failure_notice
            && voice
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()))
        || (!doc.failure_notice
            && doc
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()))
}

/// Handles one incoming Telegram message.
///
/// # Errors
///
/// Returns a Telegram error when a downstream handler fails.
#[tracing::instrument(skip_all, fields(chat_id = message.chat.id.0, message_id = message.id.0, user_id = message.from.as_ref().map(|user| user.id.0), owner = message.from.as_ref().is_some_and(|user| user.id == cfg.owner_id)))]
pub(crate) async fn handle_message(
    bot: Bot,
    message: Message,
    cfg: Arc<Settings>,
) -> ResponseResult<()> {
    let text = message.text().or_else(|| message.caption()).unwrap_or("");
    let current_media = message_image(&message);
    let reply_media = message.reply_to_message().and_then(message_image);
    let has_sticker = message.sticker().is_some();
    let has_voice = voice::pending(&message);
    let has_doc = chat_doc::pending(&message);
    if text.is_empty()
        && current_media.is_none()
        && reply_media.is_none()
        && !has_sticker
        && !has_voice
        && !has_doc
    {
        tracing::debug!("skip: no text, media, sticker, voice or doc");
        return Ok(());
    }
    let Some(sender) = message.from.as_ref().filter(|user| !user.is_bot) else {
        tracing::debug!("skip: sender is a bot");
        return Ok(());
    };
    let owner = sender.id == cfg.owner_id;
    let sender_name = display_author_name(sender);
    let chat_title = message
        .chat
        .title()
        .map_or_else(|| sender_name.clone(), String::from);
    if let Err(error) = remember_chat(
        &cfg.database,
        message.chat.id,
        &chat_title,
        chat_kind(&message.chat),
    )
    .await
    {
        tracing::debug!(%error, "chat record failed");
    }
    let now = unix_now();
    let reply_ignored = reply_ignored(&cfg.database, &message, cfg.owner_id, now).await;
    let sender_ignored = sender_ignored(&cfg.database, sender.id, owner, now).await;
    run_turn(TurnInput {
        bot: &bot,
        message: &message,
        cfg: &cfg,
        sender,
        sender_name: &sender_name,
        typed: text,
        current_media,
        reply_media,
        now,
        owner,
        sender_ignored,
        reply_ignored,
    })
    .await
}

#[tracing::instrument(skip_all, fields(chat_id = query.message.as_ref().map(|message| message.chat().id.0), user_id = query.from.id.0, callback_id = ?query.id))]
/// Handles one inline-keyboard callback from the owner.
///
/// # Errors
///
/// Returns the Telegram error when the bot is not running.
pub(crate) async fn handle_callback_query(
    bot: Bot,
    query: CallbackQuery,
    cfg: Arc<Settings>,
) -> ResponseResult<()> {
    if query.from.id != cfg.owner_id
        && ignore_active(&cfg.database, query.from.id, unix_now())
            .await
            .is_ok_and(|active| active)
    {
        tracing::info!(reason = "ignored", "callback skipped");
        return Ok(());
    }
    tracing::debug!("routing: callback");
    let _: bool = self_improve::handle_callback(&bot, &query, &cfg).await;
    Ok(())
}
