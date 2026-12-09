use crate::improve_commands::{TaskIdMatch, ambiguous_reply, lookup_task_id};
use crate::improve_views::{owned_by_owner, superseded_parent_ids};
use crate::memory::unix_now;
use crate::prelude::*;
use crate::queue_write_failed;
use crate::settings::Settings;
use crate::time_fmt::format_issue_time;
use core::sync::atomic::{AtomicU64, Ordering};
use serde_json::json;
use std::collections::HashSet;
use std::io;
use std::process;
use std::sync::{Mutex, PoisonError};

/// Several Tokio tasks may write the same queue file, so the temp name carries
/// a process-wide sequence to keep concurrent renames on distinct inodes.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The only writer of the queue: `inbox/`, `outbox/`, decision markers, and
/// the notifier's `notified/` markers all go through this module.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Queue root for the self-improvement pipeline.
pub(crate) fn queue_dir(cfg: &Settings) -> PathBuf {
    cfg.self_improve_dir.clone()
}

/// Publishes `bytes` at `path` atomically.
///
/// # Errors
///
/// Returns the underlying I/O error when any write, permission, or rename step fails.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).inspect_err(|error| queue_write_failed(path, error))?;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", process::id()));
    fs::write(&tmp, bytes).inspect_err(|error| queue_write_failed(path, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        drop(fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)));
    }
    fs::rename(tmp, path).inspect_err(|error| queue_write_failed(path, error))
}

/// Signals the orchestrator to stop consuming the queue.
pub(crate) fn write_off_marker(dir: &Path) -> bool {
    atomic_write(&dir.join("off"), b"stop").is_ok()
}

/// Parses a JSON file, treating unreadable or invalid content as absent.
pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Cuts `text` to at most `max` characters.
pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max).collect()
}

/// Cuts `text` at a UTF-16 boundary and reports whether anything was cut.
pub(crate) fn truncate_utf16(text: &str, max_units: usize) -> (&str, bool) {
    let mut units = 0_usize;
    for (index, ch) in text.char_indices() {
        units = units.saturating_add(ch.len_utf16());
        if units > max_units {
            return (text.get(..index).unwrap_or_default(), true);
        }
    }
    (text, false)
}

/// Serializes id allocation with the inbox write, so two proposals from the
/// same author cannot pick the same file name.
pub(crate) static ID_ALLOC: Mutex<()> = Mutex::new(());

/// `propose-<handle>` is both the queue key and the id the owner types back, so
/// the handle is the proposer's username (case-folded) or their numeric id.
fn proposal_handle(username: Option<&str>, user_id: UserId) -> String {
    let cleaned: String = username
        .unwrap_or("")
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    if cleaned.is_empty() {
        user_id.0.to_string()
    } else {
        cleaned.to_ascii_lowercase()
    }
}

/// Reports whether `id` already exists in any queue stage.
pub(crate) fn id_taken(dir: &Path, id: &str) -> bool {
    ["inbox", "outbox", "approvals", "rejections"]
        .iter()
        .any(|name| dir.join(name).join(format!("{id}.json")).exists())
}

/// Allocates an id that does not collide with any existing queue entry.
///
/// The owner may keep several requests pending, so a repeat proposal from the
/// same author gets `-2`, `-3`, and so on; the timestamp fallback keeps the id
/// unique even after 99 repeats.
fn next_proposal_id(dir: &Path, username: Option<&str>, user_id: UserId) -> String {
    let base = format!("propose-{}", proposal_handle(username, user_id));
    for n in 1_i32..=99_i32 {
        let candidate = if n == 1_i32 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        if !id_taken(dir, &candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", unix_now())
}

/// Stamps a task with its allocated id and writes it into `inbox`.
///
/// # Errors
///
/// Returns an error when `task` is not a JSON object or the queue file cannot be written.
fn write_task(
    dir: &Path,
    username: Option<&str>,
    user_id: UserId,
    mut task: Value,
) -> io::Result<String> {
    let _guard = ID_ALLOC.lock().unwrap_or_else(PoisonError::into_inner);
    let id = next_proposal_id(dir, username, user_id);
    let Some(fields) = task.as_object_mut() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "task is not an object",
        ));
    };
    let _replaced_id: Option<Value> = fields.insert("id".to_owned(), Value::String(id.clone()));
    let _replaced_username: Option<Value> = fields.insert(
        "username".to_owned(),
        Value::String(username.unwrap_or("").to_owned()),
    );
    atomic_write(
        &dir.join("inbox").join(format!("{id}.json")),
        task.to_string().as_bytes(),
    )?;
    Ok(id)
}

/// Queues the owner's `/improve <goal>` request without model tool context.
///
/// # Errors
///
/// Returns an I/O error when the queue file cannot be written.
pub(crate) fn queue_owner_goal(
    dir: &Path,
    owner: UserId,
    chat_id: i64,
    username: Option<&str>,
    goal: &str,
) -> io::Result<String> {
    let created_at = unix_now();
    let task = json!({
        "requested_by": owner.0,
        "chat_id": chat_id,
        "proposed_by": owner.0,
        "goal": goal,
        "created_at": created_at,
        "display_time": format_issue_time(created_at),
    });
    write_task(dir, username, owner, task)
}

/// Inputs for queueing one plan proposal.
pub(crate) struct PlanProposal<'plan> {
    /// Queue root.
    pub dir: &'plan Path,
    /// Owner whose approval the plan waits on.
    pub owner: UserId,
    /// Chat that receives the plan notification.
    pub chat_id: i64,
    /// Chat the proposal came from.
    pub source_chat_id: i64,
    /// User who proposed the plan.
    pub proposed_by: UserId,
    /// Display name of the proposer.
    pub proposer: &'plan str,
    /// Telegram username of the proposer, when known.
    pub username: Option<&'plan str>,
    /// Message that triggered the proposal.
    pub message_id: i32,
    /// Plan goal text.
    pub goal: &'plan str,
    /// Parent plan id when this plan revises another.
    pub parent: Option<&'plan str>,
    /// Owner feedback for a revised plan.
    pub feedback: &'plan str,
    /// Spec inherited from the parent plan.
    pub previous_spec: &'plan str,
    /// Review inherited from the parent plan.
    pub previous_review: &'plan str,
}

/// Queues a new plan proposal for the orchestrator.
///
/// # Errors
///
/// Returns an error when the goal exceeds the configured limit or the queue file cannot be written.
#[expect(
    clippy::needless_pass_by_value,
    reason = "a Copy-only parameter object reads better by value and callers build it inline"
)]
pub(crate) fn queue_plan(proposal: PlanProposal<'_>) -> io::Result<String> {
    let PlanProposal {
        dir,
        owner,
        chat_id,
        source_chat_id,
        proposed_by,
        proposer,
        username,
        message_id,
        goal,
        parent,
        feedback,
        previous_spec,
        previous_review,
    } = proposal;
    if goal.chars().count() > config().improve.goal_max_chars {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "goal too long"));
    }
    let created_at = unix_now();
    let task = json!({
        "requested_by": owner.0,
        "chat_id": chat_id,
        "source_chat_id": source_chat_id,
        "proposed_by": proposed_by.0,
        "proposed_by_name": proposer,
        "message_id": message_id,
        "goal": goal,
        "stage": "plan",
        "parent": parent.unwrap_or(""),
        "feedback": truncate_chars(feedback, config().improve.feedback_max_chars),
        "previous_spec": truncate_chars(previous_spec, config().improve.previous_spec_max_chars),
        "previous_review": truncate_chars(
            previous_review,
            config().improve.previous_review_max_chars,
        ),
        "created_at": created_at,
        "display_time": format_issue_time(created_at),
    });
    write_task(dir, username, proposed_by, task)
}

/// Inputs for queueing a new plan or a revision of an existing one.
pub(crate) struct RefineProposal<'plan> {
    /// Queue root.
    pub dir: &'plan Path,
    /// Owner whose approval the plan waits on.
    pub owner: UserId,
    /// Chat the proposal came from.
    pub source_chat_id: i64,
    /// User who proposed the plan.
    pub proposed_by: UserId,
    /// Display name of the proposer.
    pub proposer: &'plan str,
    /// Telegram username of the proposer, when known.
    pub username: Option<&'plan str>,
    /// Message that triggered the proposal.
    pub message_id: i32,
    /// Plan goal text.
    pub goal: &'plan str,
    /// Parent plan id when this proposal revises another plan.
    pub refines: Option<&'plan str>,
}

/// Queues a new plan or a plan that revises an existing one.
///
/// # Errors
///
/// Returns a user-facing message when the proposal is invalid, already pending, or cannot be written.
#[expect(
    clippy::needless_pass_by_value,
    reason = "a Copy-only parameter object reads better by value and callers build it inline"
)]
pub(crate) fn queue_feature_refined(proposal: RefineProposal<'_>) -> Result<String, String> {
    let trimmed_goal = proposal.goal.trim();
    if trimmed_goal.is_empty() {
        return Err("пустая заявка".to_owned());
    }
    if trimmed_goal.chars().count() > config().improve.goal_max_chars && proposal.refines.is_none()
    {
        return Err("заявка слишком длинная".to_owned());
    }
    if proposal.proposed_by != proposal.owner
        && has_pending_proposal(proposal.dir, proposal.proposed_by)
    {
        return Err("уже есть активная заявка".to_owned());
    }
    let notify_chat = if proposal.proposed_by == proposal.owner {
        proposal.source_chat_id
    } else {
        i64::try_from(proposal.owner.0).unwrap_or(i64::MAX)
    };
    let Some(parent_id) = proposal.refines else {
        return queue_plan(PlanProposal {
            dir: proposal.dir,
            owner: proposal.owner,
            chat_id: notify_chat,
            source_chat_id: proposal.source_chat_id,
            proposed_by: proposal.proposed_by,
            proposer: proposal.proposer,
            username: proposal.username,
            message_id: proposal.message_id,
            goal: trimmed_goal,
            parent: None,
            feedback: "",
            previous_spec: "",
            previous_review: "",
        })
        .map_err(|error| {
            tracing::warn!(error = %error, "plan queue write failed");
            "не смог поставить план в очередь".to_owned()
        });
    };
    if proposal.proposed_by != proposal.owner {
        return Err("дорабатывать план может только владелец".to_owned());
    }
    queue_refinement(&proposal, notify_chat, trimmed_goal, parent_id)
}

/// Resolves the parent plan and queues a child plan that carries the owner's feedback.
///
/// # Errors
///
/// Returns a user-facing message when the parent is missing, closed, or cannot be written.
fn queue_refinement(
    proposal: &RefineProposal<'_>,
    notify_chat: i64,
    trimmed_goal: &str,
    parent_id: &str,
) -> Result<String, String> {
    let dir = proposal.dir;
    let owner = proposal.owner;
    let source_chat_id = proposal.source_chat_id;
    let proposed_by = proposal.proposed_by;
    let proposer = proposal.proposer;
    let username = proposal.username;
    let message_id = proposal.message_id;
    let resolved_id = match lookup_task_id(dir, parent_id, &|_| true) {
        TaskIdMatch::Found(id) => id,
        TaskIdMatch::Ambiguous(ids) => return Err(ambiguous_reply(parent_id, &ids)),
        TaskIdMatch::Missing => return Err("план не найден".to_owned()),
    };
    let Some((parent, _)) = find_task(dir, &resolved_id) else {
        return Err("план не найден".to_owned());
    };
    if !owned_by_owner(&parent, owner) {
        return Err("план не найден".to_owned());
    }
    let status = parent.get("status").and_then(Value::as_str).unwrap_or("");
    if !matches!(status, "proposed" | "failed" | "rejected") {
        return Err("план уже закрыт".to_owned());
    }
    let parent_goal = parent
        .get("goal")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if parent_goal.is_empty() {
        return Err("план не найден".to_owned());
    }
    let previous_spec = parent
        .get("spec")
        .and_then(Value::as_str)
        .filter(|spec| !spec.trim().is_empty())
        .or_else(|| parent.get("research").and_then(Value::as_str))
        .unwrap_or("");
    let previous_review = parent.get("review").and_then(Value::as_str).unwrap_or("");
    // The orchestrator only shows `feedback` next to a previous spec, so a
    // remark on a spec-less failed plan has to ride in the child goal.
    let half_parent = parent_goal
        .chars()
        .count()
        .checked_div(2)
        .unwrap_or_default();
    let child_goal = if previous_spec.trim().is_empty()
        || (status == "rejected" && trimmed_goal.chars().count() >= half_parent)
    {
        truncate_chars(trimmed_goal, config().improve.goal_max_chars)
    } else {
        parent_goal.to_owned()
    };
    queue_plan(PlanProposal {
        dir,
        owner,
        chat_id: notify_chat,
        source_chat_id,
        proposed_by,
        proposer,
        username,
        message_id,
        goal: &child_goal,
        parent: Some(resolved_id.as_str()),
        feedback: trimmed_goal,
        previous_spec,
        previous_review,
    })
    .map_err(|error| {
        tracing::warn!(error = %error, "plan queue write failed");
        "не смог поставить план в очередь".to_owned()
    })
}

/// Reports whether `proposer` has a plan still awaiting the owner's decision.
pub(crate) fn has_pending_proposal(dir: &Path, proposer: UserId) -> bool {
    let raw = read_queue_tasks(dir);
    let superseded = superseded_parent_ids(&raw);
    raw.iter().any(|(_, id, value, queued)| {
        !*queued
            && !superseded.contains(id)
            && value.get("proposed_by").and_then(Value::as_i64)
                == Some(i64::try_from(proposer.0).unwrap_or(i64::MAX))
            && matches!(
                value.get("status").and_then(Value::as_str),
                Some("proposed")
            )
    })
}

/// Directory holding approval markers.
pub(crate) const fn approval_dir(_status: &str) -> &'static str {
    "approvals"
}

/// Encodes the approval marker written when the owner accepts a plan.
///
/// # Errors
///
/// Returns a serialization error when the marker cannot be encoded.
pub(crate) fn marker(id: &str, owner: UserId, title: &str) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&json!({
        "id": id,
        "requested_by": owner.0,
        "approved_at": unix_now(),
        "title": title,
    }))
}

/// Reports the decision already recorded for `id`, if any.
pub(crate) fn decision_marker(dir: &Path, id: &str, status: &str) -> Option<&'static str> {
    if dir.join("rejections").join(format!("{id}.json")).exists() {
        return Some("reject");
    }
    if dir
        .join(approval_dir(status))
        .join(format!("{id}.json"))
        .exists()
    {
        return Some("approve");
    }
    None
}

/// Reads outbox and inbox without ever creating, deleting, or rewriting a
/// file. Inbox tasks that the orchestrator has not picked up yet are `queued`.
pub(crate) fn read_queue_tasks(dir: &Path) -> Vec<(i64, String, Value, bool)> {
    let mut tasks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let outbox = fs::read_dir(dir.join("outbox")).ok();
    if let Some(entries) = outbox {
        for entry in entries.filter_map(Result::ok) {
            let Some(value) = read_json(&entry.path()) else {
                continue;
            };
            let Some(id) = value.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            if !valid_id(&id) {
                continue;
            }
            let _: bool = seen.insert(id.clone());
            let created = value.get("created_at").and_then(Value::as_i64).unwrap_or(0);
            tasks.push((created, id, value, false));
        }
    }
    let inbox = fs::read_dir(dir.join("inbox")).ok();
    if let Some(entries) = inbox {
        for entry in entries.filter_map(Result::ok) {
            let Some(value) = read_json(&entry.path()) else {
                continue;
            };
            let Some(id) = value.get("id").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            if !valid_id(&id) || !seen.insert(id.clone()) {
                continue;
            }
            let created = value.get("created_at").and_then(Value::as_i64).unwrap_or(0);
            tasks.push((created, id, value, true));
        }
    }
    tasks.sort_by(
        |(left_at, left_id, left, _), (right_at, right_id, right, _)| {
            let left_priority = left.get("priority").and_then(Value::as_i64).unwrap_or(0);
            let right_priority = right.get("priority").and_then(Value::as_i64).unwrap_or(0);
            right_priority
                .cmp(&left_priority)
                .then_with(|| right_at.cmp(left_at))
                .then_with(|| right_id.cmp(left_id))
        },
    );
    tasks
}

/// Finds a task by exact id inside an existing queue snapshot.
pub(crate) fn find_in_tasks(
    tasks: &[(i64, String, Value, bool)],
    id: &str,
) -> Option<(Value, bool)> {
    tasks
        .iter()
        .find(|(_, task_id, _, _)| task_id == id)
        .map(|(_, _, value, queued)| (value.clone(), *queued))
}

/// A single task by exact id. Callers that already hold a queue snapshot use
/// `find_in_tasks` instead of paying for another directory scan.
pub(crate) fn find_task(dir: &Path, id: &str) -> Option<(Value, bool)> {
    if !valid_id(id) {
        return None;
    }
    if let Some(value) = read_json(&dir.join("outbox").join(format!("{id}.json"))) {
        return Some((value, false));
    }
    read_json(&dir.join("inbox").join(format!("{id}.json"))).map(|value| (value, true))
}

/// The id shown in a queue answer: the trailing message id of a plan id,
/// otherwise the whole id. Notifications and status lines both display it, so
/// lookups must accept it back.
pub(crate) fn short_task_id(id: &str) -> &str {
    if let Some((prefix, tail)) = id.rsplit_once('-')
        && prefix.starts_with("plan-")
        && tail.len() >= 4
        && tail.chars().all(|ch| ch.is_ascii_digit())
    {
        return tail;
    }
    id
}

/// File path of a task in either queue stage.
pub(crate) fn task_path(dir: &Path, id: &str, queued: bool) -> PathBuf {
    dir.join(if queued { "inbox" } else { "outbox" })
        .join(format!("{id}.json"))
}

/// The only writer of `approvals` and `rejections` markers. Text paths and
/// model tools never reach these writes. The mutex serializes two rapid button
/// presses so the first decision wins.
static DECISION_WRITE: Mutex<()> = Mutex::new(());

/// Records the owner's approve/reject decision once per task.
///
/// # Errors
///
/// Returns a user-facing message when a decision is already recorded, the button is unknown, or the marker cannot be written.
pub(crate) fn record_decision(
    dir: &Path,
    id: &str,
    status: &str,
    action: &str,
    owner: UserId,
    title: &str,
) -> Result<&'static str, &'static str> {
    let _guard = DECISION_WRITE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if decision_marker(dir, id, status).is_some() {
        return Err("решение уже принято");
    }
    match action {
        "approve" if status == "proposed" => marker(id, owner, title)
            .map_err(|error| {
                tracing::warn!(error = %error, "approval marker encode failed");
                "не понял кнопку"
            })
            .and_then(|bytes| {
                atomic_write(
                    &dir.join(approval_dir(status)).join(format!("{id}.json")),
                    &bytes,
                )
                .map_err(|error| {
                    tracing::warn!(error = %error, "approval marker write failed");
                    "не понял кнопку"
                })
            })
            .map(|()| "создаём issue"),
        "reject" if status == "proposed" => atomic_write(
            &dir.join("rejections").join(format!("{id}.json")),
            b"reject",
        )
        .map(|()| "в помойку")
        .map_err(|error| {
            tracing::warn!(error = %error, "rejection marker write failed");
            "не понял кнопку"
        }),
        _ => Err("не понял кнопку"),
    }
}
