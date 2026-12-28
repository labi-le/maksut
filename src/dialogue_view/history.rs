//! Linked history rendering with local metadata before assistant rows.

use super::{
    DialogueView, HISTORY_BODY_MAX_CHARS, HistoryBudget, MAX_TRACKED_ALIASES, bounded_escaped,
    clip_word_in_place, escape_dynamic, is_assistant, node_text_for_replay, prepare_name,
    role_name,
};
use crate::chat_text::shorten;
use crate::dialogue_graph::Node;
use crate::*;
use core::fmt::Write as _;
use serde_json::Map;

/// Renders chronological history and precedes every assistant row with metadata.
pub(crate) fn render_history(
    view: &mut DialogueView,
    nodes: &[&Node],
    budget: HistoryBudget,
) -> Vec<Value> {
    view.visible.clear();
    let max_messages = budget.max_messages.min(MAX_TRACKED_ALIASES);
    if nodes.is_empty() || max_messages == 0 || budget.max_chars == 0 {
        return Vec::new();
    }
    let start = nodes.len().saturating_sub(max_messages);
    let raw_candidates = nodes.get(start..).unwrap_or(&[]);
    let (surviving, assistant_bodies) = surviving_candidates(raw_candidates);
    if surviving.is_empty() {
        return Vec::new();
    }
    view.messages.fit(surviving.len());
    view.participants.fit(surviving.len());
    let mut by_id: HashMap<i64, (usize, &Node)> = HashMap::with_capacity(surviving.len());
    for (index, node) in surviving.iter().copied().enumerate() {
        let _message_alias = view.messages.ensure(node.id);
        if !is_assistant(node) {
            let _participant_alias = view.participants.ensure(node.author_id);
        }
        let _previous = by_id.entry(node.id).or_insert((index, node));
    }
    let outside = |target: i64| !by_id.contains_key(&target);
    let mut contents = Vec::with_capacity(surviving.len());
    let mut metas = Vec::with_capacity(surviving.len());
    for (node, assistant_body) in surviving.iter().copied().zip(assistant_bodies) {
        if let Some(content) = assistant_body {
            contents.push(content);
            metas.push(Some(assistant_metadata(view, node, &by_id, 0)));
        } else {
            let body = bounded_escaped(&node.text, HISTORY_BODY_MAX_CHARS);
            contents.push(user_line(view, node, &body, &outside));
            metas.push(None);
        }
    }
    let mut remaining = budget.max_chars;
    let keep = contents
        .iter()
        .zip(&metas)
        .rposition(|(content, meta)| {
            let cost = content
                .chars()
                .count()
                .saturating_add(meta.as_ref().map_or(0, |text| text.chars().count()));
            let too_large = cost > remaining;
            remaining = remaining.saturating_sub(cost);
            too_large
        })
        .map_or(0, |index| {
            index
                .saturating_add(1)
                .min(surviving.len().saturating_sub(1))
        });
    let kept = surviving.get(keep..).unwrap_or(&[]);
    let extra = metas.iter().skip(keep).flatten().count();
    let mut messages = Vec::with_capacity(kept.len().saturating_add(extra));
    for ((node, mut content), metadata) in kept
        .iter()
        .copied()
        .zip(contents.into_iter().skip(keep))
        .zip(metas.into_iter().skip(keep))
    {
        let dropped = |id: i64| by_id.get(&id).is_none_or(|(index, _)| *index < keep);
        let rebuild =
            keep != 0 && (node.reply_to.is_some_and(dropped) || node.trigger.is_some_and(dropped));
        let mut available = budget.max_chars;
        if let Some(mut descriptor) = metadata {
            if rebuild {
                descriptor = assistant_metadata(view, node, &by_id, keep);
            }
            if kept.len() == 1 {
                available = available.saturating_sub(descriptor.chars().count());
            }
            messages.push(json_message("user", descriptor));
        }
        if rebuild && !is_assistant(node) {
            let body = bounded_escaped(&node.text, HISTORY_BODY_MAX_CHARS);
            content = user_line(view, node, &body, &dropped);
        }
        if kept.len() == 1 {
            clip_word_in_place(&mut content, available);
            if content.trim().is_empty() {
                return Vec::new();
            }
        }
        messages.push(json_message(role_name(node), content));
    }
    view.visible.extend(kept.iter().map(|node| node.id));
    messages
}

/// Drops empty assistant rows while keeping assistant bodies aligned by index.
fn surviving_candidates<'node>(
    raw_candidates: &[&'node Node],
) -> (Vec<&'node Node>, Vec<Option<String>>) {
    let mut surviving = Vec::with_capacity(raw_candidates.len());
    let mut assistant_bodies = Vec::with_capacity(raw_candidates.len());
    for node in raw_candidates.iter().copied() {
        if is_assistant(node) {
            let content = assistant_content(node);
            if content.trim().is_empty() {
                continue;
            }
            surviving.push(node);
            assistant_bodies.push(Some(content));
        } else {
            surviving.push(node);
            assistant_bodies.push(None);
        }
    }
    (surviving, assistant_bodies)
}

/// Resolves a visible relation target to its message and optional participant alias.
fn resolve_target(
    view: &DialogueView,
    by_id: &HashMap<i64, (usize, &Node)>,
    min_index: usize,
    node: &Node,
    target: Option<i64>,
) -> Option<(usize, Option<usize>)> {
    let target_id = target.filter(|id| *id != node.id)?;
    let (index, target_node) = *by_id.get(&target_id)?;
    if index < min_index {
        return None;
    }
    let alias = view.messages.get(target_id)?;
    let participant = if is_assistant(target_node) || target_node.author_id == 0 {
        None
    } else {
        view.participants.get(target_node.author_id)
    };
    Some((alias, participant))
}

/// Builds concise metadata binding one assistant alias to its visible targets.
fn assistant_metadata(
    view: &DialogueView,
    node: &Node,
    by_id: &HashMap<i64, (usize, &Node)>,
    min_index: usize,
) -> String {
    let reply = resolve_target(view, by_id, min_index, node, node.reply_to);
    let trigger = resolve_target(view, by_id, min_index, node, node.trigger);
    let own_alias = view.messages.get(node.id).unwrap_or(0);
    let mut text = format!("Следующий ответ [m{own_alias}]");
    if let Some((alias, speaker)) = reply {
        if let Some(participant) = speaker {
            _ = write!(text, " для [p{participant}]");
        }
        _ = write!(text, " (reply_to=m{alias})");
    }
    if let Some((alias, speaker)) = trigger {
        if reply.is_some() {
            text.push_str(", запрос");
        }
        if let Some(participant) = speaker {
            if reply.is_none() {
                text.push_str(" по запросу");
            }
            _ = write!(text, " [p{participant}]");
        }
        _ = write!(text, " (trigger=m{alias})");
    }
    text
}

/// Renders one user row in the original history format.
fn user_line(
    view: &DialogueView,
    node: &Node,
    body: &str,
    hidden: &impl Fn(i64) -> bool,
) -> String {
    let participant = view.participants.get(node.author_id).unwrap_or(0);
    let alias = view.messages.get(node.id).unwrap_or(0);
    let name = prepare_name(view.display_name(node.author_id, &node.author_name));
    let owner = if view.is_owner(node.author_id) {
        " [owner]"
    } else {
        ""
    };
    let relations = view.render_relations(node, hidden);
    let mut line = format!("{name} [p{participant}]{owner} [m{alias}]{relations}:");
    if !body.is_empty() {
        line.push(' ');
        line.push_str(body);
    }
    line
}

/// Renders one clean multiline assistant body after stripping legacy prefixes.
fn assistant_content(node: &Node) -> String {
    let stripped = node_text_for_replay(node);
    let trimmed = if stripped.len() < node.text.len() {
        stripped.trim()
    } else {
        stripped.trim_end()
    };
    let mut content = escape_dynamic(shorten(trimmed, HISTORY_BODY_MAX_CHARS), true);
    if content.chars().count() > HISTORY_BODY_MAX_CHARS {
        clip_word_in_place(&mut content, HISTORY_BODY_MAX_CHARS);
    }
    content
}

/// Builds one JSON message while moving its content string.
fn json_message(role: &str, content: String) -> Value {
    let mut object = Map::with_capacity(2);
    let _role = object.insert("role".to_owned(), Value::String(role.to_owned()));
    let _content = object.insert("content".to_owned(), Value::String(content));
    Value::Object(object)
}
