//! Read-only dialogue links rendered as bounded nonselectable evidence.

use crate::chat_horizon::CanonicalRow;
use crate::dialogue_graph::{self, Graph, Node, Request};
use crate::dialogue_replay::current_turn_scope_until;
use crate::reply_target::TopicKey;
use crate::*;
use core::fmt::Write as _;
use std::collections::HashSet;
use std::collections::hash_map::Entry;

/// Author name width cap in rendered evidence.
const AUTHOR_MAX_CHARS: usize = 30;
/// Message body width cap in rendered evidence.
const BODY_MAX_CHARS: usize = 70;
/// Node cap for each rendered component.
const MAX_COMPONENT_NODES: usize = 8;
/// Local load budget for evidence graph reads.
const EVIDENCE_TIMEOUT: Duration = Duration::from_millis(200);

/// Consumer visibility rules applied before rows enter or extend the graph.
pub(crate) struct EvidenceFilter<'filter> {
    /// Message ids already replayed to the consumer.
    pub replay_ids: &'filter [i64],
    /// Rows admitted by the selector snapshot.
    pub allowed_rows: Option<&'filter [CanonicalRow]>,
    /// Restricts visibility to one author.
    pub author_id: Option<i64>,
    /// Lower creation-time bound, inclusive.
    pub since: Option<i64>,
    /// Upper creation-time bound, exclusive.
    pub until: Option<i64>,
    /// Row id ceiling from the snapshot.
    pub max_row_id: Option<i64>,
    /// Message ids the consumer must not see.
    pub exclude_ids: &'filter [i64],
    /// Already rendered rows referenced by canonical id instead of repeated bodies.
    pub context_ids: &'filter [i64],
}

/// Linked evidence entries and a static diagnostic status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkedEvidence {
    /// Rendered evidence lines.
    pub lines: Vec<String>,
    /// Static diagnostic outcome.
    pub status: &'static str,
}

impl LinkedEvidence {
    /// Creates an empty result for a static status.
    const fn status(status: &'static str) -> Self {
        Self {
            lines: Vec::new(),
            status,
        }
    }
}

/// Loads verified links around frozen selected rows under the shared deadline.
pub(crate) async fn load_linked(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    cutoff: i64,
    deadline: time::Instant,
    seeds: &[i64],
    filter: &EvidenceFilter<'_>,
) -> LinkedEvidence {
    if seeds.is_empty() {
        return LinkedEvidence::status("no_seeds");
    }
    let started = time::Instant::now();
    let limit = started.checked_add(EVIDENCE_TIMEOUT).unwrap_or(started);
    let capped = if limit < deadline { limit } else { deadline };
    let left = capped.saturating_duration_since(started);
    if left.is_zero() {
        return LinkedEvidence::status("timeout");
    }
    let scope = match current_turn_scope_until(pool, chat_id, current_message_id, capped).await {
        Ok(scope) => scope,
        Err("timeout") => return LinkedEvidence::status("timeout"),
        Err(_error) => return LinkedEvidence::status("storage"),
    };
    if scope.topic == TopicKey::Unverifiable {
        return LinkedEvidence::status("unverifiable_topic");
    }
    let effective_cutoff = cutoff.min(scope.cutoff);
    let max_row_id = min_optional(
        filter.max_row_id,
        scope.row_id.map(|id| id.saturating_sub(1)),
    );
    let mut excluded = HashSet::with_capacity(
        filter
            .replay_ids
            .len()
            .saturating_add(filter.exclude_ids.len()),
    );
    excluded.extend(filter.replay_ids.iter().copied());
    excluded.extend(filter.exclude_ids.iter().copied());
    let visible = |id: i64, row_author_id: i64, role: &str, created_at: i64| {
        if excluded.contains(&id) {
            return false;
        }
        if let Some(allowed) = filter.allowed_rows
            && allowed.binary_search_by_key(&id, |row| row.id).is_err()
            && !filter.context_ids.contains(&id)
        {
            return false;
        }
        if let Some(author_id) = filter.author_id
            && (role != "user" || row_author_id != author_id)
        {
            return false;
        }
        if filter.since.is_some_and(|since| created_at < since) {
            return false;
        }
        if filter.until.is_some_and(|until| created_at >= until) {
            return false;
        }
        true
    };
    let mut request = Request::new(
        chat_id,
        scope.topic,
        seeds,
        current_message_id,
        effective_cutoff,
        capped,
    );
    request.max_row_id = max_row_id;
    request.visible = Some(&visible);
    request.author_limit = AUTHOR_MAX_CHARS;
    request.body_limit = BODY_MAX_CHARS;
    request.seed_text = false;
    let graph = match dialogue_graph::load(pool, &request).await {
        Ok(graph) => graph,
        Err(dialogue_graph::ERR_TIMEOUT) => return LinkedEvidence::status("timeout"),
        Err(dialogue_graph::ERR_STORAGE) => return LinkedEvidence::status("storage"),
        Err(_) => return LinkedEvidence::status("graph"),
    };
    let lines = render_graph(&graph, seeds, filter.context_ids, scope.author_id);
    if lines.is_empty() {
        return LinkedEvidence::status("no_links");
    }
    LinkedEvidence {
        lines,
        status: "linked",
    }
}

/// Returns the smaller of two optional values.
fn min_optional(left: Option<i64>, right: Option<i64>) -> Option<i64> {
    match (left, right) {
        (Some(left_value), Some(right_value)) => Some(left_value.min(right_value)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

/// Indexed nodes and resolved links for one loaded graph.
struct GraphLinks<'graph> {
    /// Nodes keyed by canonical id.
    by_id: HashMap<i64, &'graph Node>,
    /// Resolved reply targets keyed by node id.
    reply_target: HashMap<i64, Option<i64>>,
    /// Resolved trigger targets keyed by node id.
    trigger_target: HashMap<i64, Option<i64>>,
    /// Undirected neighbor lists keyed by node id.
    neighbors: HashMap<i64, Vec<i64>>,
}

/// Aliases and visibility state shared by one evidence render.
struct RenderState<'state> {
    /// Graph node aliases.
    aliases: HashMap<i64, String>,
    /// Speaker aliases for graph-only participants.
    participants: HashMap<i64, String>,
    /// Selected seed ids.
    seed_set: HashSet<i64>,
    /// Context ids already rendered by canonical rows.
    context_ids: &'state [i64],
    /// Current turn author id, when known.
    current_speaker_id: Option<i64>,
}

/// Renders verified linked components for the selected seeds.
fn render_graph(
    graph: &Graph,
    seeds: &[i64],
    context_ids: &[i64],
    current_speaker_id: Option<i64>,
) -> Vec<String> {
    if graph.nodes.is_empty() {
        return Vec::new();
    }
    let links = index_graph(graph);
    let components = collect_components(seeds, &links);
    if components.is_empty() {
        return Vec::new();
    }
    let seed_set: HashSet<i64> = seeds.iter().copied().collect();
    let aliases = assign_aliases(&components);
    let graph_only = graph_only_nodes(&components, &links, &seed_set, context_ids);
    let participants = assign_participants(&graph_only, current_speaker_id);
    let state = RenderState {
        aliases,
        participants,
        seed_set,
        context_ids,
        current_speaker_id,
    };
    render_components(&components, &links, &state)
}

/// Indexes nodes and resolves links to nodes present in the graph.
fn index_graph(graph: &Graph) -> GraphLinks<'_> {
    let by_id: HashMap<i64, &Node> = graph.nodes.iter().map(|node| (node.id, node)).collect();
    let mut reply_target = HashMap::with_capacity(by_id.len());
    let mut trigger_target = HashMap::with_capacity(by_id.len());
    let mut neighbors = HashMap::new();
    for node in &graph.nodes {
        let reply = node
            .reply_to
            .filter(|target| *target != node.id && by_id.contains_key(target));
        let trigger = node
            .trigger
            .filter(|target| *target != node.id && by_id.contains_key(target));
        if let Some(target) = reply {
            add_neighbor(&mut neighbors, node.id, target);
        }
        if let Some(target) = trigger {
            add_neighbor(&mut neighbors, node.id, target);
        }
        let _: Option<Option<i64>> = reply_target.insert(node.id, reply);
        let _: Option<Option<i64>> = trigger_target.insert(node.id, trigger);
    }
    GraphLinks {
        by_id,
        reply_target,
        trigger_target,
        neighbors,
    }
}

/// Walks one reachable component from a selected seed.
fn walk_component(
    seed: i64,
    visited: &mut HashSet<i64>,
    neighbors: &HashMap<i64, Vec<i64>>,
) -> Vec<i64> {
    let mut queue = vec![seed];
    let mut component = Vec::new();
    let mut cursor = 0_usize;
    while let Some(&current) = queue.get(cursor) {
        cursor = cursor.saturating_add(1);
        component.push(current);
        let Some(list) = neighbors.get(&current) else {
            continue;
        };
        for &next in list {
            if visited.insert(next) {
                queue.push(next);
            }
        }
    }
    component
}

/// Expands a component display from its seeds within the node cap.
fn display_component(
    component_all: &[i64],
    seeds: &[i64],
    neighbors: &HashMap<i64, Vec<i64>>,
) -> Vec<i64> {
    let component_set: HashSet<i64> = component_all.iter().copied().collect();
    let mut component_seeds = Vec::new();
    for id in seeds.iter().copied() {
        if component_set.contains(&id) && !component_seeds.contains(&id) {
            component_seeds.push(id);
        }
    }
    let mut display: Vec<i64> = component_seeds
        .into_iter()
        .take(MAX_COMPONENT_NODES)
        .collect();
    let mut seen_display: HashSet<i64> = display.iter().copied().collect();
    let mut display_queue = display.clone();
    let mut display_cursor = 0_usize;
    while let Some(&current) = display_queue.get(display_cursor) {
        display_cursor = display_cursor.saturating_add(1);
        if display.len() >= MAX_COMPONENT_NODES {
            break;
        }
        let Some(list) = neighbors.get(&current) else {
            continue;
        };
        for &next in list {
            if display.len() >= MAX_COMPONENT_NODES {
                break;
            }
            if seen_display.insert(next) {
                display.push(next);
                display_queue.push(next);
            }
        }
    }
    display
}

/// Returns whether any displayed node links to another displayed node.
fn component_is_linked(
    display: &[i64],
    reply_target: &HashMap<i64, Option<i64>>,
    trigger_target: &HashMap<i64, Option<i64>>,
) -> bool {
    let display_set: HashSet<i64> = display.iter().copied().collect();
    display.iter().any(|id| {
        let reply = reply_target.get(id).copied().flatten();
        let trigger = trigger_target.get(id).copied().flatten();
        [reply, trigger]
            .into_iter()
            .flatten()
            .any(|target| display_set.contains(&target))
    })
}

/// Collects linked components reachable from the selected seeds.
fn collect_components(seeds: &[i64], links: &GraphLinks<'_>) -> Vec<Vec<i64>> {
    let mut visited: HashSet<i64> = HashSet::new();
    let mut components: Vec<Vec<i64>> = Vec::new();
    for seed in seeds.iter().copied() {
        if !links.by_id.contains_key(&seed) || !visited.insert(seed) {
            continue;
        }
        let component_all = walk_component(seed, &mut visited, &links.neighbors);
        let display = display_component(&component_all, seeds, &links.neighbors);
        if display.len() < 2 {
            continue;
        }
        if component_is_linked(&display, &links.reply_target, &links.trigger_target) {
            components.push(display);
        }
    }
    components
}

/// Assigns stable graph aliases to displayed nodes.
fn assign_aliases(components: &[Vec<i64>]) -> HashMap<i64, String> {
    let mut aliases: HashMap<i64, String> = HashMap::new();
    let mut next_alias = 1_usize;
    for component in components {
        for id in component {
            drop(aliases.insert(*id, format!("g{next_alias}")));
            next_alias = next_alias.saturating_add(1);
        }
    }
    aliases
}

/// Collects non-seed, non-context nodes in component display order.
fn graph_only_nodes<'graph>(
    components: &[Vec<i64>],
    links: &GraphLinks<'graph>,
    seed_set: &HashSet<i64>,
    context_ids: &[i64],
) -> Vec<&'graph Node> {
    components
        .iter()
        .flatten()
        .filter(|id| !seed_set.contains(*id) && !context_ids.contains(*id))
        .filter_map(|id| links.by_id.get(id).copied())
        .collect()
}

/// Assigns stable speaker aliases to graph-only participants.
fn assign_participants(
    graph_only: &[&Node],
    current_speaker_id: Option<i64>,
) -> HashMap<i64, String> {
    let mut participants: HashMap<i64, String> = HashMap::new();
    let mut next_participant = 1_usize;
    if let Some(current_id) = current_speaker_id
        && graph_only.iter().any(|node| node.author_id == current_id)
    {
        drop(participants.insert(current_id, format!("gp{next_participant}")));
        next_participant = next_participant.saturating_add(1);
    }
    for node in graph_only {
        if let Entry::Vacant(entry) = participants.entry(node.author_id) {
            let alias = format!("gp{next_participant}");
            next_participant = next_participant.saturating_add(1);
            let _: &mut String = entry.insert(alias);
        }
    }
    participants
}

/// Renders each linked component into one evidence line.
fn render_components(
    components: &[Vec<i64>],
    links: &GraphLinks<'_>,
    state: &RenderState<'_>,
) -> Vec<String> {
    let mut entries = Vec::with_capacity(components.len());
    for component in components {
        let mut line = String::new();
        for id in component {
            let Some(node) = links.by_id.get(id).copied() else {
                continue;
            };
            if !line.is_empty() {
                line.push_str(" | ");
            }
            append_node_part(&mut line, *id, node, state);
            append_relations(
                &mut line,
                &links.reply_target,
                &links.trigger_target,
                &state.aliases,
                *id,
            );
        }
        entries.push(line);
    }
    entries
}

/// Appends one node's canonical evidence fields to a component line.
fn append_node_part(line: &mut String, id: i64, node: &Node, state: &RenderState<'_>) {
    let alias = state.aliases.get(&id).map_or("g", String::as_str);
    if state.seed_set.contains(&id) {
        _ = write!(line, "{alias} selected={id}");
        return;
    }
    if state.context_ids.contains(&id) {
        _ = write!(line, "{alias} context={id}");
        return;
    }
    let speaker = state
        .participants
        .get(&node.author_id)
        .map_or("p", String::as_str);
    let mark = if state.current_speaker_id == Some(node.author_id) {
        "(current)"
    } else {
        ""
    };
    let author = clean_text(&node.author_name, AUTHOR_MAX_CHARS);
    let date = format_weekday_time(node.created_at);
    let body = clean_text(&node.text, BODY_MAX_CHARS);
    _ = write!(
        line,
        "{alias} role={} speaker={speaker}{mark} author={} date={} text={}",
        node.role,
        quoted(&author),
        quoted(&date),
        quoted(&body)
    );
}

/// Adds both directions of one verified link to the neighbor graph.
fn add_neighbor(neighbors: &mut HashMap<i64, Vec<i64>>, from: i64, to: i64) {
    let forward = neighbors.entry(from).or_default();
    if !forward.contains(&to) {
        forward.push(to);
    }
    let reverse = neighbors.entry(to).or_default();
    if !reverse.contains(&from) {
        reverse.push(from);
    }
}

/// Appends relation fields for one node to its rendered evidence line.
fn append_relations(
    part: &mut String,
    reply_target: &HashMap<i64, Option<i64>>,
    trigger_target: &HashMap<i64, Option<i64>>,
    aliases: &HashMap<i64, String>,
    node_id: i64,
) {
    let reply = reply_target.get(&node_id).copied().flatten();
    let trigger = trigger_target.get(&node_id).copied().flatten();
    for (name, target) in [("reply_to", reply), ("triggered_by", trigger)] {
        let Some(resolved) = target else {
            continue;
        };
        let Some(label) = aliases.get(&resolved) else {
            continue;
        };
        part.push(' ');
        part.push_str(name);
        part.push('=');
        part.push_str(label);
    }
}

/// Flattens control characters and truncates text to the bounded width.
fn clean_text(raw: &str, max_chars: usize) -> String {
    let flattened: String = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    truncate_text(flattened.trim(), max_chars)
}

/// Renders one string as a JSON-quoted scalar.
fn quoted(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}
