use crate::improve_store::{
    atomic_write, decision_marker, find_in_tasks, read_queue_tasks, record_decision, short_task_id,
    task_path, valid_id,
};
use crate::prelude::*;
use core::slice::from_ref;
use serde_json::json;
use std::collections::HashSet;
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};

/// A gate that still needs the owner's explicit button press.
///
/// The model can read these values, but only `handle_callback` may turn one
/// into a marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecisionGate {
    /// Creating the GitHub issue needs the owner's press.
    Issue,
}

/// Decision the owner has not answered yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingDecision {
    /// Task id that must still be valid when the button is pressed.
    pub id: String,
    /// Gate the button resolves.
    pub gate: DecisionGate,
}

/// Pure button builder. Callback data is validated here as well as in the
/// callback handler, so a malformed id can never produce a button.
pub(crate) fn decision_markup(decision: &PendingDecision) -> Option<InlineKeyboardMarkup> {
    if !valid_id(&decision.id) {
        return None;
    }
    let approve = format!("approve:{}", decision.id);
    let reject = format!("reject:{}", decision.id);
    if approve.len() > 64 || reject.len() > 64 {
        return None;
    }
    let (approve_label, reject_label) = match decision.gate {
        DecisionGate::Issue => ("В issue", "В помойку"),
    };
    Some(InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::callback(approve_label, approve),
        InlineKeyboardButton::callback(reject_label, reject),
    ]]))
}

/// Goal text after an `/improve` mention addressed to `username`.
pub(crate) fn command_goal<'text>(text: &'text str, username: &str) -> Option<&'text str> {
    let mut parts = text.splitn(2, char::is_whitespace);
    let name = parts.next()?;
    let addressed = name == "/improve"
        || name
            .strip_prefix("/improve@")
            .is_some_and(|target| !target.is_empty() && target.eq_ignore_ascii_case(username));
    addressed.then(|| parts.next().unwrap_or("").trim())
}

/// Owner command parsed from a chat message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerAction {
    /// Approve the targeted proposal.
    Approve,
    /// Reject the targeted proposal.
    Reject,
    /// Remove queued tasks or reject proposed ones.
    Cancel,
    /// Move the task above every other priority.
    PriorityTop,
    /// Move the task below every other priority.
    PriorityBottom,
    /// Set an explicit priority value.
    PrioritySet(i64),
}

/// Action and targets parsed from one owner message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnerCommand {
    /// Parsed action.
    pub action: OwnerAction,
    /// Task tokens as typed, without a leading `#`.
    pub targets: Vec<String>,
}

/// Maps one command word to its action.
pub(crate) fn action_word(word: &str) -> Option<OwnerAction> {
    match word {
        "одобри" | "одобряю" | "апрув" | "approve" => Some(OwnerAction::Approve),
        "отклони" | "отклоняю" | "reject" => Some(OwnerAction::Reject),
        "отмени" | "отменяю" | "cancel" => Some(OwnerAction::Cancel),
        "подними" | "поднять" | "вверх" | "top" => {
            Some(OwnerAction::PriorityTop)
        }
        "опусти" | "опустить" | "вниз" | "bottom" => {
            Some(OwnerAction::PriorityBottom)
        }
        "приоритет" | "priority" => Some(OwnerAction::PrioritySet(0)),
        _ => None,
    }
}

/// Trims whitespace and surrounding punctuation off one command word.
fn trim_owner_word(word: &str) -> &str {
    word.trim_matches(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                ',' | ';' | ':' | '!' | '?' | '.' | '…' | '«' | '»' | '"' | '\''
            )
    })
}

/// Lowercases a command word after stripping surrounding punctuation.
pub(crate) fn clean_word(word: &str) -> String {
    trim_owner_word(word).to_lowercase()
}

/// Targets keep the case the owner typed, so replies echo the token exactly as
/// written; `lookup_in_tasks` lowercases it for the comparison.
fn clean_target(word: &str) -> String {
    trim_owner_word(word).trim_start_matches('#').to_owned()
}

/// Parses an owner command from message text, ignoring an optional bot name.
pub(crate) fn parse_owner_command(text: &str) -> Option<OwnerCommand> {
    let normalized = text.replacen(':', " ", 1);
    let mut words = normalized.split_whitespace();
    let mut head = clean_word(words.next()?);
    if matches!(head.as_str(), "максут" | "максутка" | "максутик" | "maksut")
    {
        head = clean_word(words.next()?);
    }
    let parsed_action = action_word(&head)?;
    let mut targets: Vec<String> = words
        .map(clean_target)
        .filter(|target| !target.is_empty())
        .collect();
    if targets.is_empty() {
        return None;
    }
    let action = match parsed_action {
        OwnerAction::PrioritySet(_) => {
            let value = targets
                .last()
                .filter(|_| targets.len() > 1)
                .and_then(|last| last.parse::<i64>().ok());
            value.map_or(OwnerAction::PrioritySet(0), |priority| {
                let _popped: Option<String> = targets.pop();
                OwnerAction::PrioritySet(priority.clamp(-1000, 1000))
            })
        }
        OwnerAction::Approve
        | OwnerAction::Reject
        | OwnerAction::Cancel
        | OwnerAction::PriorityTop
        | OwnerAction::PriorityBottom => parsed_action,
    };
    let command = OwnerCommand { action, targets };
    tracing::debug!(
        command = ?command.action,
        targets = command.targets.len(),
        batch = command.targets.len() > 1,
        "owner command parsed"
    );
    Some(command)
}

/// Short `#N` form shown in replies and buttons.
pub(crate) fn display_id(id: &str) -> String {
    format!("#{}", short_task_id(id))
}

/// Result of resolving one id token against the queue.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskIdMatch {
    /// Exact task id.
    Found(String),
    /// Several ids share the token.
    Ambiguous(Vec<String>),
    /// No task matches.
    Missing,
}

/// Strips whitespace, a leading `#` and trailing punctuation from an id token.
pub(crate) fn id_token(token: &str) -> &str {
    let trimmed = token.trim().trim_start_matches('#');
    trimmed.trim_end_matches(['.', ',', ';', ':', '!', '?', '…', '»', '"', '\''])
}

/// An exact full id wins.
///
/// A numeric prefix or suffix of the displayed id is accepted only when it
/// selects one task; several matches stay ambiguous so the reply can ask which
/// one instead of claiming the task is absent.
pub(crate) fn lookup_in_tasks(
    tasks: &[(i64, String, Value, bool)],
    token: &str,
    allowed: &dyn Fn(&Value) -> bool,
) -> TaskIdMatch {
    let outcome = resolve_in_tasks(tasks, token, allowed);
    match &outcome {
        TaskIdMatch::Found(id) => {
            tracing::debug!(result = "found", task_id = %id, "task id resolved");
        }
        TaskIdMatch::Ambiguous(ids) => {
            tracing::debug!(
                result = "ambiguous",
                matches = ids.len(),
                "task id resolved"
            );
        }
        TaskIdMatch::Missing => {
            tracing::debug!(result = "missing", "task id resolved");
        }
    }
    outcome
}

/// Matches `token` against full ids, display ids and issue numbers.
fn resolve_in_tasks(
    tasks: &[(i64, String, Value, bool)],
    token: &str,
    allowed: &dyn Fn(&Value) -> bool,
) -> TaskIdMatch {
    let trimmed = id_token(token);
    if !valid_id(trimmed) {
        return TaskIdMatch::Missing;
    }
    let needle = trimmed.to_lowercase();
    let ids: Vec<String> = tasks
        .iter()
        .filter(|(_, _, value, _)| allowed(value))
        .map(|(_, id, _, _)| id.clone())
        .collect();
    if let Some(id) = ids.iter().find(|id| id.as_str() == needle.as_str()) {
        return TaskIdMatch::Found(id.clone());
    }
    let exact: Vec<String> = ids
        .iter()
        .filter(|id| short_task_id(id) == needle.as_str())
        .cloned()
        .collect();
    match exact.len() {
        1 => return TaskIdMatch::Found(exact.into_iter().next().unwrap_or_default()),
        2.. => return TaskIdMatch::Ambiguous(exact),
        _ => {}
    }
    let numeric = needle.chars().all(|ch| ch.is_ascii_digit());
    let mut candidates: Vec<String> = ids
        .iter()
        .filter(|id| {
            let shown = short_task_id(id);
            numeric && (shown.starts_with(needle.as_str()) || shown.ends_with(needle.as_str()))
        })
        .cloned()
        .collect();
    if candidates.is_empty() {
        let suffix = format!("-{needle}");
        let issue_suffix = format!("/issues/{needle}");
        candidates = tasks
            .iter()
            .filter(|(_, _, value, _)| allowed(value))
            .filter(|(_, id, value, _)| {
                id.ends_with(&suffix)
                    || (numeric
                        && value
                            .get("issue_url")
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.ends_with(&issue_suffix)))
            })
            .map(|(_, id, _, _)| id.clone())
            .collect();
    }
    candidates.sort();
    candidates.dedup();
    match candidates.len() {
        0 => TaskIdMatch::Missing,
        1 => TaskIdMatch::Found(candidates.pop().unwrap_or_default()),
        _ => TaskIdMatch::Ambiguous(candidates),
    }
}

/// Reads the queue under `dir` and resolves `token` in it.
pub(crate) fn lookup_task_id(
    dir: &Path,
    token: &str,
    allowed: &dyn Fn(&Value) -> bool,
) -> TaskIdMatch {
    lookup_in_tasks(&read_queue_tasks(dir), token, allowed)
}

/// Reply that lists the first candidates for an ambiguous token.
pub(crate) fn ambiguous_reply(token: &str, ids: &[String]) -> String {
    let shown: Vec<String> = ids.iter().take(4).map(|id| display_id(id)).collect();
    format!(
        "Не понял, какая задача #{token}: подходит {}. Уточни.",
        shown.join(", ")
    )
}

/// Reads the `priority` field of a queue task.
fn priority_of(task: &(i64, String, Value, bool)) -> Option<i64> {
    task.2.get("priority").and_then(Value::as_i64)
}

/// The goal an approve command resolves to, unless a decision was recorded.
///
/// The bot summarizes it into the issue title before the marker is written, so
/// the host orchestrator stays free of model calls.
pub(crate) fn approval_goal(dir: &Path, target: &str) -> Option<String> {
    let tasks = read_queue_tasks(dir);
    let TaskIdMatch::Found(id) = lookup_in_tasks(&tasks, target, &|_| true) else {
        return None;
    };
    let (value, _) = find_in_tasks(&tasks, &id)?;
    let status = value.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "proposed" || decision_marker(dir, &id, status).is_some() {
        return None;
    }
    value
        .get("goal")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|goal| !goal.is_empty())
}

/// Applies a parsed owner command to the queue and returns the reply text.
pub(crate) fn apply_owner_command(
    dir: &Path,
    owner: UserId,
    command: OwnerCommand,
    title: &str,
) -> String {
    let OwnerCommand { action, targets } = command;
    if action == OwnerAction::Cancel {
        return cancel_tasks(dir, owner, &targets);
    }
    let Some(target) = targets.first() else {
        return "Укажи действие и id.".to_owned();
    };
    let tasks = read_queue_tasks(dir);
    let id = match lookup_in_tasks(&tasks, target, &|_| true) {
        TaskIdMatch::Found(id) => id,
        TaskIdMatch::Ambiguous(ids) => return ambiguous_reply(target, &ids),
        TaskIdMatch::Missing => return format!("Не нашёл задачу #{target}."),
    };
    let Some((value, queued)) = find_in_tasks(&tasks, &id) else {
        return format!("Не нашёл задачу #{target}.");
    };
    let status = if queued {
        "queued"
    } else {
        value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
    };
    match action {
        OwnerAction::Approve => match record_decision(dir, &id, status, "approve", owner, title) {
            Ok(reply) => format!("{reply}: #{id}"),
            Err(reason) => format!("#{id}: {reason}."),
        },
        OwnerAction::Reject => match record_decision(dir, &id, status, "reject", owner, "") {
            Ok(reply) => format!("{reply}: #{id}"),
            Err(reason) => format!("#{id}: {reason}."),
        },
        OwnerAction::Cancel => cancel_tasks(dir, owner, from_ref(&id)),
        OwnerAction::PriorityTop | OwnerAction::PriorityBottom | OwnerAction::PrioritySet(_) => {
            let priority = match action {
                OwnerAction::PrioritySet(set_priority) => set_priority,
                OwnerAction::PriorityTop => tasks
                    .iter()
                    .filter_map(priority_of)
                    .max()
                    .unwrap_or(0)
                    .saturating_add(1),
                OwnerAction::PriorityBottom => tasks
                    .iter()
                    .filter_map(priority_of)
                    .min()
                    .unwrap_or(0)
                    .saturating_sub(1),
                OwnerAction::Approve | OwnerAction::Reject | OwnerAction::Cancel => 0,
            };
            let mut updated = value;
            match updated.as_object_mut() {
                Some(object) => {
                    let _previous: Option<Value> =
                        object.insert("priority".to_owned(), json!(priority));
                }
                None => updated = json!({ "priority": priority }),
            }
            match atomic_write(&task_path(dir, &id, queued), updated.to_string().as_bytes()) {
                Ok(()) => format!("Приоритет #{id}: {priority}."),
                Err(_) => format!("Не смог изменить приоритет #{id}"),
            }
        }
    }
}

/// Cancels or rejects every resolvable target and reports each outcome.
pub(crate) fn cancel_tasks(dir: &Path, owner: UserId, targets: &[String]) -> String {
    let tasks = read_queue_tasks(dir);
    let mut cancelled: Vec<String> = Vec::new();
    let mut cancelled_ids: HashSet<String> = HashSet::new();
    let mut missing: Vec<String> = Vec::new();
    let mut ambiguous: Vec<String> = Vec::new();
    let mut blocked: Vec<String> = Vec::new();
    for target in targets {
        let id = match lookup_in_tasks(&tasks, target, &|_| true) {
            TaskIdMatch::Found(id) => id,
            TaskIdMatch::Ambiguous(ids) => {
                ambiguous.push(ambiguous_reply(target, &ids));
                continue;
            }
            TaskIdMatch::Missing => {
                missing.push(format!("#{target}"));
                continue;
            }
        };
        if cancelled_ids.contains(&id) {
            continue;
        }
        let Some((value, queued)) = find_in_tasks(&tasks, &id) else {
            missing.push(display_id(&id));
            continue;
        };
        if queued {
            match fs::remove_file(task_path(dir, &id, true)) {
                Ok(()) => {
                    let _inserted: bool = cancelled_ids.insert(id.clone());
                    cancelled.push(id);
                }
                Err(_) => blocked.push(format!("{} — не смог убрать из очереди", display_id(&id))),
            }
            continue;
        }
        let status = value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if status != "proposed" {
            blocked.push(format!(
                "{} — уже выполняется или завершена",
                display_id(&id)
            ));
            continue;
        }
        match record_decision(dir, &id, status, "reject", owner, "") {
            Ok(_) => {
                let _inserted: bool = cancelled_ids.insert(id.clone());
                cancelled.push(id);
            }
            Err(reason) => blocked.push(format!("{} — {reason}", display_id(&id))),
        }
    }
    let mut lines = Vec::new();
    if !cancelled.is_empty() {
        let shown: Vec<String> = cancelled.iter().map(|id| display_id(id)).collect();
        lines.push(format!("Отменил {}: {}", cancelled.len(), shown.join(", ")));
    }
    if !missing.is_empty() {
        lines.push(format!("Не нашёл: {}", missing.join(", ")));
    }
    if !ambiguous.is_empty() {
        lines.push(ambiguous.join("\n"));
    }
    if !blocked.is_empty() {
        lines.push(format!("Не вышло: {}", blocked.join("; ")));
    }
    if lines.is_empty() {
        return "Нечего отменять.".to_owned();
    }
    lines.join("\n")
}
