use crate::chat_text::split_message;
use crate::prelude::*;
use crate::retry::{AttemptCtx, AttemptFailure, Category};
use crate::retryable;
use crate::rich_message::{delivery_deadline, delivery_failure, send_quiet_message};
use crate::settings::Settings;
use crate::{KIND_FEATURE_TITLE, UsageSite};
use teloxide::types::InlineKeyboardMarkup;
use tokio::task::spawn_blocking;

pub(crate) use crate::improve_commands::*;
pub(crate) use crate::improve_store::*;
pub(crate) use crate::improve_views::*;

const IMPROVEMENT_POLL: Duration = Duration::from_secs(5);

/// Telegram handlers and the notifier talk to the queue from async code, so
/// every storage call hops off the Tokio workers.
async fn run_blocking<T, F>(task: F) -> Option<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_blocking(task).await.ok()
}

/// The model writes the issue title at the owner's approval; the host
/// orchestrator that creates the issue stays agent-free, so the bot is the only
/// place with a model client.
async fn approval_title(
    cfg: &Settings,
    dir: &Path,
    target: &str,
    site: Option<UsageSite>,
) -> String {
    let Some(chat) = cfg.chat.as_ref() else {
        return String::new();
    };
    let dir_owned = dir.to_owned();
    let target_owned = target.to_owned();
    let goal = run_blocking(move || approval_goal(&dir_owned, &target_owned))
        .await
        .flatten();
    let Some(goal_text) = goal else {
        return String::new();
    };
    let result = chat.feature_title(&goal_text).await;
    if let Some(site_ref) = site.as_ref() {
        site_ref
            .record(&cfg.database, &chat.model, KIND_FEATURE_TITLE, result.usage)
            .await;
    }
    result.title.unwrap_or_default()
}

async fn command_approval_title(
    cfg: &Settings,
    dir: &Path,
    command: &OwnerCommand,
    site: Option<UsageSite>,
) -> String {
    match command.action {
        OwnerAction::Approve => match command.targets.first() {
            Some(target) => approval_title(cfg, dir, target, site).await,
            None => String::new(),
        },
        OwnerAction::Reject
        | OwnerAction::Cancel
        | OwnerAction::PriorityTop
        | OwnerAction::PriorityBottom
        | OwnerAction::PrioritySet(_) => String::new(),
    }
}

pub(crate) async fn handle_improve(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    text: &str,
) -> bool {
    let Some(rest) = command_goal(text, &cfg.bot_username) else {
        return false;
    };
    tracing::info!(
        chat_id = message.chat.id.0,
        command = "improve",
        "owner command recognized"
    );
    if !message.chat.is_private()
        || !message
            .from
            .as_ref()
            .is_some_and(|user| user.id == cfg.owner_id)
    {
        return true;
    }
    let as_owner_message = async move |reply: String| {
        let _: bool = send_quiet_message(bot, message.chat.id, reply).await;
    };
    if message.forward_origin().is_some() {
        as_owner_message("Форварды не используются для решений по очереди.".to_owned()).await;
        return true;
    }
    let dir = queue_dir(cfg);
    let owner = cfg.owner_id;
    if rest == "off" {
        let write_dir = dir.clone();
        let reply = if run_blocking(move || write_off_marker(&write_dir))
            .await
            .unwrap_or(false)
        {
            "Самоулучшение выключено.".to_owned()
        } else {
            "Не удалось выключить самоулучшение.".to_owned()
        };
        as_owner_message(reply).await;
        return true;
    }
    // Approve/reject/cancel/priority are command words, never goals. Even a
    // malformed id must not fall through and create an inbox task.
    let (head, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let tail_trimmed = tail.trim();
    if action_word(&clean_word(head.split(':').next().unwrap_or(head))).is_some() {
        let command_text = rest.replacen(':', " ", 1);
        let reply = match parse_owner_command(&command_text) {
            Some(command) => {
                let title = command_approval_title(
                    cfg,
                    &dir,
                    &command,
                    Some(UsageSite::from_message(message, owner)),
                )
                .await;
                let command_dir = dir.clone();
                run_blocking(move || apply_owner_command(&command_dir, owner, command, &title))
                    .await
                    .unwrap_or_else(|| "Не смог обработать команду.".to_owned())
            }
            None => "Укажи действие и id: /improve approve|reject|cancel|priority <id>.".to_owned(),
        };
        as_owner_message(reply).await;
        return true;
    }
    if head == "status" || head.starts_with("status:") {
        let id = if head == "status" {
            tail_trimmed
        } else {
            head.strip_prefix("status:").unwrap_or("").trim()
        };
        let raw_id = id_token(id);
        let reply = if !valid_id(raw_id) {
            "Укажите корректный id: /improve status <id>.".to_owned()
        } else {
            let owned_id = raw_id.to_owned();
            let status_dir = dir.clone();
            let snapshot =
                run_blocking(move || status_snapshot(&status_dir, owner, Some(owned_id.as_str())))
                    .await
                    .unwrap_or(Value::Null);
            let key = cfg
                .chat
                .as_ref()
                .map(|chat| chat.api_key.as_str())
                .unwrap_or("");
            redact_secret(&format_snapshot(&snapshot), key)
        };
        as_owner_message(reply).await;
        return true;
    }
    let goal = rest;
    let reply = if goal.is_empty() {
        "Используйте /improve <задача>.".to_owned()
    } else if goal.chars().count() > config().improve.goal_max_chars {
        format!(
            "Задача длиннее {} символов.",
            config().improve.goal_max_chars
        )
    } else {
        let chat_id = message.chat.id.0;
        let username = message.from.as_ref().and_then(|user| user.username.clone());
        let owned_goal = goal.to_owned();
        let query_dir = dir.clone();
        match run_blocking(move || {
            queue_owner_goal(&query_dir, owner, chat_id, username.as_deref(), &owned_goal)
        })
        .await
        {
            Some(Ok(id)) => format!("принял, задача #{id}"),
            _ => "Не удалось записать задачу.".to_owned(),
        }
    };
    as_owner_message(reply).await;
    true
}

pub(crate) async fn handle_owner_text(
    bot: &Bot,
    message: &Message,
    cfg: &Settings,
    text: &str,
) -> bool {
    if !message.chat.is_private()
        || !message
            .from
            .as_ref()
            .is_some_and(|user| user.id == cfg.owner_id)
        || message.forward_origin().is_some()
    {
        return false;
    }
    let Some(command) = parse_owner_command(text) else {
        return false;
    };
    tracing::info!(
        chat_id = message.chat.id.0,
        command = "owner",
        "owner command recognized"
    );
    let dir = queue_dir(cfg);
    let owner = cfg.owner_id;
    let title = command_approval_title(
        cfg,
        &dir,
        &command,
        Some(UsageSite::from_message(message, owner)),
    )
    .await;
    let reply = run_blocking(move || apply_owner_command(&dir, owner, command, &title))
        .await
        .unwrap_or_else(|| "Не смог обработать команду.".to_owned());
    let _: bool = send_quiet_message(bot, message.chat.id, reply).await;
    true
}

fn format_snapshot(value: &Value) -> String {
    value
        .get("tasks")
        .and_then(Value::as_array)
        .and_then(|tasks| tasks.first())
        .map_or_else(|| "Задача не найдена.".to_owned(), format_status)
}

fn compact_goal_line(goal: &str) -> String {
    let first = goal
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let clipped = truncate_chars(first, 140);
    if clipped.len() < first.len() || goal.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
        format!("{}…", clipped.trim_end())
    } else {
        clipped
    }
}

pub(crate) fn notification_text(value: &Value) -> Option<String> {
    let id = value.get("id").and_then(Value::as_str)?;
    let status = value.get("status").and_then(Value::as_str)?;
    let goal = value.get("goal").and_then(Value::as_str).unwrap_or("");
    let proposer = value
        .get("proposed_by_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let proposed_by = value
        .get("proposed_by")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let owner_id = value
        .get("requested_by")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let attribution = if proposed_by != 0 && proposed_by != owner_id && !proposer.is_empty() {
        format!("предложил: {proposer}\n")
    } else {
        String::new()
    };
    let issue = value.get("issue_url").and_then(Value::as_str).unwrap_or("");
    let mut text = match status {
        "proposed" => {
            format!("хотелка #{id}\n{attribution}цель: {goal}\n\nсоздаём issue или в помойку?")
        }
        "issue_created" | "planned" if !issue.is_empty() => {
            let short = compact_goal_line(goal);
            format!("хотелка #{id}: issue создана\n{attribution}цель: {short}\n{issue}")
        }
        "issue_created" => {
            let short = compact_goal_line(goal);
            format!("хотелка #{id}: issue создана\n{attribution}цель: {short}")
        }
        "planned" => format!("план #{id} готов\n{attribution}цель: {goal}"),
        "deployed" => format!("задача #{id} задеплоена"),
        "failed" => format!(
            "задача #{id} провалилась: {}",
            value
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("без деталей")
        ),
        "rejected" => format!("задача #{id} отклонена"),
        _ => return None,
    };
    let (prefix, clipped) = truncate_utf16(&text, 3700);
    if clipped {
        text = format!("{prefix}\n...[обрезано]");
    }
    Some(text)
}

pub(crate) fn notification_markup(value: &Value) -> Option<InlineKeyboardMarkup> {
    let status = value.get("status").and_then(Value::as_str)?;
    let gate = match status {
        "proposed" => DecisionGate::Issue,
        _ => return None,
    };
    let id = value.get("id").and_then(Value::as_str)?;
    decision_markup(&PendingDecision {
        id: id.to_owned(),
        gate,
    })
}
struct QueuedUpdate {
    marker: PathBuf,
    chat_id: i64,
    status: String,
    value: Value,
}

fn collect_updates(dir: &Path) -> Vec<QueuedUpdate> {
    let Ok(entries) = fs::read_dir(dir.join("outbox")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    let notified = dir.join("notified");
    let mut updates = Vec::new();
    for path in paths {
        let Some(value) = read_json(&path) else {
            continue;
        };
        let Some(chat_id) = value
            .get("chat_id")
            .and_then(Value::as_i64)
            .filter(|id| *id != 0)
        else {
            continue;
        };
        let Some(status) = value.get("status").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            continue;
        };
        let marker = notified.join(format!("{id}-{status}"));
        if marker.exists() {
            continue;
        }
        updates.push(QueuedUpdate {
            marker,
            chat_id,
            status: status.to_owned(),
            value,
        });
    }
    updates
}

/// Polls the outbox and sends proposal/issue updates to the chat that started
/// the task. The orchestrator never talks to Telegram directly.
pub(crate) async fn improvement_notifier(bot: Bot, cfg: Arc<Settings>) {
    loop {
        let dir = cfg.self_improve_dir.clone();
        let updates = run_blocking(move || collect_updates(&dir))
            .await
            .unwrap_or_default();
        for update in updates {
            let Some(mut text) = notification_text(&update.value) else {
                continue;
            };
            let key = cfg
                .chat
                .as_ref()
                .map(|chat| chat.api_key.as_str())
                .unwrap_or("");
            if !key.is_empty() && text.contains(key) {
                tracing::warn!(
                    chat_id = update.chat_id,
                    status = %update.status,
                    "Improvement update withheld: credential in output"
                );
            } else {
                let markup = notification_markup(&update.value);
                if update.status == "proposed" && markup.is_none() {
                    text.push_str("\nкнопка недоступна для этого id");
                }
                if !send_update(&bot, update.chat_id, &text, markup).await {
                    continue;
                }
                tracing::info!(
                    chat_id = update.chat_id,
                    status = %update.status,
                    "improvement update sent"
                );
            }
            let marker = update.marker;
            drop(run_blocking(move || atomic_write(&marker, b"1")).await);
        }
        time::sleep(IMPROVEMENT_POLL).await;
    }
}

#[retryable(plan = Delivery, at_most_once)]
async fn update_once(
    _ctx: AttemptCtx,
    _deadline: time::Instant,
    bot: &Bot,
    chat_id: i64,
    chunk: &str,
    markup: &Option<InlineKeyboardMarkup>,
) -> Result<(), AttemptFailure<teloxide::RequestError>> {
    let mut request = bot
        .send_message(ChatId(chat_id), chunk.to_owned())
        .disable_notification(true);
    if let Some(reply_markup) = markup.clone() {
        request = request.reply_markup(reply_markup);
    }
    request.await.map(|_| ()).map_err(delivery_failure)
}

async fn send_update(
    bot: &Bot,
    chat_id: i64,
    text: &str,
    markup: Option<InlineKeyboardMarkup>,
) -> bool {
    let deadline = delivery_deadline();
    for (index, chunk) in split_message(text).into_iter().enumerate() {
        let chunk_markup = (index == 0).then(|| markup.clone()).flatten();
        if update_once(deadline, bot, chat_id, &chunk, &chunk_markup)
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

pub(crate) async fn handle_callback(bot: &Bot, query: &CallbackQuery, cfg: &Settings) -> bool {
    let answer = async move |text: &'static str| {
        drop(bot.answer_callback_query(query.id.clone()).text(text).await);
    };
    if query.from.id != cfg.owner_id {
        answer("только владелец решает").await;
        return true;
    }
    let Some(data) = query.data.as_deref() else {
        return true;
    };
    let Some((action, id)) = data.split_once(':') else {
        return true;
    };
    if !valid_id(id) {
        answer("не понял кнопку").await;
        return true;
    }
    let dir = queue_dir(cfg);
    let owner = cfg.owner_id;
    let owned_id = id.to_owned();
    let owned_action = action.to_owned();
    let title = if owned_action == "approve" {
        approval_title(cfg, &dir, &owned_id, UsageSite::from_callback(query)).await
    } else {
        String::new()
    };
    let decision = run_blocking(move || {
        let Some((value, _)) = find_task(&dir, &owned_id) else {
            return "задача уже неактуальна";
        };
        let status = value.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "proposed" {
            return "задача уже неактуальна";
        }
        match record_decision(&dir, &owned_id, status, &owned_action, owner, &title) {
            Ok(text) | Err(text) => text,
        }
    })
    .await
    .unwrap_or("не понял кнопку");
    answer(decision).await;
    true
}
