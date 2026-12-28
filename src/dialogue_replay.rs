//! Verified dialogue links rendered into chat and router history.

use crate::chat_text::shorten;
use crate::dialogue_graph::{Graph, Node, Request, load};
use crate::dialogue_view::{
    CurrentSpeaker, DialogueView, HistoryBudget, ROUTER_HISTORY_LINE_CHARS, has_confirmed_edges,
};
use crate::memory::{LoadedMemory, replay_text};
use crate::reply_target::TopicKey;
use crate::*;
use std::collections::HashSet;

/// Largest number of seed rows passed to one replay graph load.
pub(crate) const MAX_REPLAY_SEEDS: usize = 32;
/// Shared budget for one scope and graph lookup.
const REPLAY_BUDGET: Duration = Duration::from_millis(200);
/// Static SQLite failure reason surfaced in diagnostics.
const ERR_SCOPE_STORAGE: &str = "storage";
/// Static deadline failure reason surfaced in diagnostics.
const ERR_TIMEOUT: &str = "timeout";

/// Verified turn scope resolved from the canonical current user row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TurnScope {
    /// Canonical row id of the current inbound message.
    pub row_id: Option<i64>,
    /// Verified positive author id of the current inbound row.
    pub author_id: Option<i64>,
    /// Verified topic of the current turn.
    pub topic: TopicKey,
    /// Confirmed parent row id, set only while rendering chat history.
    pub parent_row_id: Option<i64>,
    /// Latest stored timestamp allowed in this turn.
    pub cutoff: i64,
    /// Stored Telegram parent id validated only by chat replay.
    pub reply_to_message_id: Option<i64>,
}

/// One router history row with its stored dialogue links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RouterRow {
    /// SQLite row id.
    pub id: i64,
    /// Stored author id.
    pub author_id: i64,
    /// Stored author name.
    pub author_name: String,
    /// Native role.
    pub role: String,
    /// Stored message body.
    pub text: String,
    /// Stored forum topic id.
    pub thread_id: Option<i64>,
    /// Stored parent Telegram message id.
    pub reply_to: Option<i64>,
    /// Stored trigger Telegram message id.
    pub trigger: Option<i64>,
}

impl RouterRow {
    /// Whether the row carries any observed dialogue link.
    pub(crate) const fn has_links(&self) -> bool {
        self.reply_to.is_some() || self.trigger.is_some()
    }
}

/// Linked chat history plus current-question identity.
#[derive(Debug)]
pub(crate) struct ChatReplay {
    /// History completion messages, including assistant metadata rows.
    pub messages: Vec<Value>,
    /// Current speaker header matching history participant aliases.
    pub speaker_label: String,
    /// Current question relation suffix, when its parent is visible.
    pub question_relation: String,
}

/// Returns the deadline shared by one replay scope and graph lookup.
pub(crate) fn replay_deadline() -> time::Instant {
    let now = time::Instant::now();
    now.checked_add(REPLAY_BUDGET).unwrap_or(now)
}

/// Resolves the current scope under a shared deadline.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(crate) async fn current_turn_scope_until(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    deadline: time::Instant,
) -> Result<TurnScope, &'static str> {
    type CurrentRow = (i64, i64, String, Option<i64>, Option<i64>, i64);
    let empty = TurnScope {
        row_id: None,
        author_id: None,
        topic: TopicKey::Unverifiable,
        parent_row_id: None,
        cutoff: unix_now(),
        reply_to_message_id: None,
    };
    if current_message_id <= 0_i32 {
        return Ok(empty);
    }
    let query = sqlx::query_as::<_, CurrentRow>(
        "SELECT id, author_id, role, thread_id, reply_to_message_id, created_at \
         FROM chat_messages WHERE chat_id = ? AND message_id = ? \
         ORDER BY id DESC LIMIT 2",
    )
    .bind(chat_id.0)
    .bind(i64::from(current_message_id));
    let rows: Vec<CurrentRow> = bounded_query(deadline, query.fetch_all(pool)).await?;
    if rows.len() != 1 {
        return Ok(empty);
    }
    let Some((row_id, author_id, role, thread_id, reply_to_message_id, cutoff)) =
        rows.into_iter().next()
    else {
        return Ok(empty);
    };
    if row_id <= 0 || role != "user" {
        return Ok(empty);
    }
    Ok(TurnScope {
        row_id: Some(row_id),
        author_id: (author_id > 0).then_some(author_id),
        topic: topic_from_stored(thread_id),
        parent_row_id: None,
        cutoff,
        reply_to_message_id,
    })
}

/// Runs one replay SQL query under a shared deadline.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
async fn bounded_query<T, F>(deadline: time::Instant, future: F) -> Result<T, &'static str>
where
    F: Future<Output = Result<T, sqlx::Error>>,
{
    let left = deadline.saturating_duration_since(time::Instant::now());
    if left.is_zero() {
        return Err(ERR_TIMEOUT);
    }
    match time::timeout(left, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_error)) => Err(ERR_SCOPE_STORAGE),
        Err(_elapsed) => Err(ERR_TIMEOUT),
    }
}

/// Resolves the current message's unique visible parent in the same topic.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(crate) async fn resolve_chat_parent(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    scope: &TurnScope,
    deadline: time::Instant,
) -> Result<Option<i64>, &'static str> {
    type ParentRow = (i64, String, Option<i64>, i64);
    let Some(telegram_id) = scope.reply_to_message_id else {
        return Ok(None);
    };
    let Some(current_row_id) = scope.row_id else {
        return Ok(None);
    };
    let topic = scope.topic;
    let cutoff = scope.cutoff;
    if topic == TopicKey::Unverifiable
        || telegram_id <= 0
        || telegram_id == i64::from(current_message_id)
    {
        return Ok(None);
    }
    let query = sqlx::query_as::<_, ParentRow>(
        "SELECT id, role, thread_id, created_at FROM chat_messages \
         WHERE chat_id = ? AND message_id = ? ORDER BY id DESC LIMIT 2",
    )
    .bind(chat_id.0)
    .bind(telegram_id);
    let rows: Vec<ParentRow> = bounded_query(deadline, query.fetch_all(pool)).await?;
    if rows.len() != 1 {
        return Ok(None);
    }
    let Some((row_id, role, thread_id, created_at)) = rows.into_iter().next() else {
        return Ok(None);
    };
    if row_id <= 0
        || row_id >= current_row_id
        || created_at > cutoff
        || (role != "user" && role != "assistant")
        || !topic_matches(topic, thread_id)
    {
        return Ok(None);
    }
    Ok(Some(row_id))
}

/// Maps a stored `thread_id` value to a verified topic scope.
fn topic_from_stored(value: Option<i64>) -> TopicKey {
    match value {
        None => TopicKey::NonForum,
        Some(0) => TopicKey::Forum(0),
        Some(id) if id > 0 => i32::try_from(id).map_or(TopicKey::Unverifiable, TopicKey::Forum),
        Some(_) => TopicKey::Unverifiable,
    }
}

/// Checks whether a stored `thread_id` belongs to a verified topic.
fn topic_matches(topic: TopicKey, thread_id: Option<i64>) -> bool {
    match topic {
        TopicKey::NonForum => thread_id.is_none(),
        TopicKey::Forum(id) => thread_id == Some(i64::from(id)),
        TopicKey::Unverifiable => false,
    }
}

/// Builds prioritized graph seeds from the visible parent and newest rows.
fn replay_seeds(scope: &TurnScope, recent: &[ChatMessage]) -> Vec<i64> {
    let recent_ids: HashSet<i64> = recent.iter().map(|message| message.id).collect();
    let mut seeds = Vec::new();
    if let Some(parent) = scope.parent_row_id
        && recent_ids.contains(&parent)
    {
        seeds.push(parent);
    }
    for message in recent.iter().rev() {
        if seeds.len() >= MAX_REPLAY_SEEDS {
            break;
        }
        if !seeds.contains(&message.id) {
            seeds.push(message.id);
        }
    }
    seeds
}

/// Loads a seeds-only graph under the shared replay deadline.
async fn load_scoped_graph(
    pool: &SqlitePool,
    chat_id: ChatId,
    scope: &TurnScope,
    seeds: &[i64],
    current_message_id: i32,
    max_row_id: Option<i64>,
    deadline: time::Instant,
) -> Option<Graph> {
    let mut request = Request::seeds_only(
        chat_id,
        scope.topic,
        seeds,
        current_message_id,
        scope.cutoff,
        deadline,
    );
    request.max_row_id = max_row_id;
    match load(pool, &request).await {
        Ok(graph) => Some(graph),
        Err(reason) => {
            tracing::debug!(reason, "dialogue replay graph unavailable");
            None
        }
    }
}

/// Builds one replay node from raw memory text and verified links.
fn node_from_memory(message: ChatMessage, links: &HashMap<i64, &Node>) -> Node {
    let linked = links.get(&message.id);
    let mut text = message.text;
    let replay_len = replay_text(&text).len();
    if replay_len < text.len() {
        text.truncate(replay_len);
    }
    Node {
        id: message.id,
        author_id: message.author_id,
        author_name: message.author_name,
        role: message.role,
        text,
        created_at: linked.map_or(0, |node| node.created_at),
        reply_to: linked.and_then(|node| node.reply_to),
        trigger: linked.and_then(|node| node.trigger),
    }
}

/// Reports whether a node links to another kept node.
fn visible_edge(node: &Node, kept_ids: &HashSet<i64>) -> bool {
    [node.reply_to, node.trigger]
        .into_iter()
        .flatten()
        .any(|target| target != node.id && kept_ids.contains(&target))
}

/// Renders linked history using scope and link flags already read by memory loading.
///
/// # Errors
///
/// The `Err` variant carries the original recent rows, not a failure.
pub(crate) async fn render_chat_history_loaded(
    pool: &SqlitePool,
    turn: &ChatTurn<'_>,
    loaded: LoadedMemory,
    owner_id: Option<i64>,
) -> Result<ChatReplay, Vec<ChatMessage>> {
    let deadline = replay_deadline();
    render_chat_history_until(
        pool,
        turn,
        loaded.recent,
        loaded.scope,
        loaded.has_links,
        owner_id,
        deadline,
    )
    .await
}

/// Renders linked history from a preloaded scope and fallback rows.
///
/// # Errors
///
/// The `Err` variant carries the original recent rows, not a failure.
async fn render_chat_history_until(
    pool: &SqlitePool,
    turn: &ChatTurn<'_>,
    recent: Vec<ChatMessage>,
    scope: Option<TurnScope>,
    has_links: bool,
    owner_id: Option<i64>,
    deadline: time::Instant,
) -> Result<ChatReplay, Vec<ChatMessage>> {
    if turn.mode.is_scheduled() || recent.is_empty() {
        return Err(recent);
    }
    let Some(mut turn_scope) = scope else {
        return Err(recent);
    };
    let Some(current_row_id) = turn_scope.row_id else {
        return Err(recent);
    };
    if turn_scope.topic == TopicKey::Unverifiable {
        return Err(recent);
    }
    if !has_links && turn_scope.reply_to_message_id.is_none() {
        return Err(recent);
    }
    turn_scope.parent_row_id = if turn_scope.reply_to_message_id.is_some() {
        match resolve_chat_parent(pool, turn.chat_id, turn.message_id, &turn_scope, deadline).await
        {
            Ok(parent) => parent,
            Err(reason) => {
                tracing::debug!(reason, "dialogue replay parent unavailable");
                return Err(recent);
            }
        }
    } else {
        None
    };
    let parent_in_recent = turn_scope
        .parent_row_id
        .is_some_and(|parent| recent.iter().any(|message| message.id == parent));
    if !has_links && !parent_in_recent {
        return Err(recent);
    }
    let seeds = replay_seeds(&turn_scope, &recent);
    if seeds.is_empty() {
        return Err(recent);
    }
    let max_row_id = Some(current_row_id.saturating_sub(1));
    let Some(graph) = load_scoped_graph(
        pool,
        turn.chat_id,
        &turn_scope,
        &seeds,
        turn.message_id,
        max_row_id,
        deadline,
    )
    .await
    else {
        return Err(recent);
    };
    let graph_nodes: Vec<&Node> = graph.nodes.iter().collect();
    let parent_present = turn_scope
        .parent_row_id
        .is_some_and(|id| graph.nodes.iter().any(|node| node.id == id));
    if !has_confirmed_edges(&graph_nodes) && !parent_present {
        return Err(recent);
    }
    render_replay_nodes(&graph, recent, turn, turn_scope.parent_row_id, owner_id)
}

/// Renders verified graph links over moved recent rows.
///
/// # Errors
///
/// The `Err` variant carries the moved rows when no visible link renders.
fn render_replay_nodes(
    graph: &Graph,
    recent: Vec<ChatMessage>,
    turn: &ChatTurn<'_>,
    parent_row_id: Option<i64>,
    owner_id: Option<i64>,
) -> Result<ChatReplay, Vec<ChatMessage>> {
    let links: HashMap<i64, &Node> = graph.nodes.iter().map(|node| (node.id, node)).collect();
    let nodes: Vec<Node> = recent
        .into_iter()
        .map(|message| node_from_memory(message, &links))
        .collect();
    let current_author_id = i64::try_from(turn.user_id.0).unwrap_or(i64::MAX);
    let current = CurrentSpeaker {
        author_id: current_author_id,
        name: turn.sender_name.to_owned(),
    };
    let mut view = DialogueView::new(owner_id, Some(current));
    let refs: Vec<&Node> = nodes.iter().collect();
    let messages = view.render_history(&refs, HistoryBudget::from_config());
    if messages.is_empty() {
        return Err(nodes.into_iter().map(node_to_memory).collect());
    }
    let kept = nodes
        .get(nodes.len().saturating_sub(view.visible_count())..)
        .unwrap_or(&[]);
    let kept_ids: HashSet<i64> = kept.iter().map(|node| node.id).collect();
    let visible = kept.iter().any(|node| visible_edge(node, &kept_ids));
    let parent_id = parent_row_id.filter(|id| links.contains_key(id));
    let question_relation = parent_id
        .and_then(|parent| view.message_reference(parent))
        .map_or_else(String::new, |alias| format!(" (reply_to={alias})"));
    if !visible && question_relation.is_empty() {
        return Err(nodes.into_iter().map(node_to_memory).collect());
    }
    Ok(ChatReplay {
        messages,
        speaker_label: view.speaker_label(current_author_id, turn.sender_name),
        question_relation,
    })
}

/// Converts a rendered graph node back into fallback chat memory.
fn node_to_memory(node: Node) -> ChatMessage {
    ChatMessage {
        id: node.id,
        author_id: node.author_id,
        author_name: node.author_name,
        role: node.role,
        text: node.text,
    }
}

/// Renders linked router history lines using an already resolved scope.
pub(crate) async fn render_router_history_scoped(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    scope: &TurnScope,
    deadline: time::Instant,
    rows: &[RouterRow],
) -> Option<String> {
    if rows.is_empty() || !rows.iter().any(RouterRow::has_links) {
        return None;
    }
    let current_row_id = scope.row_id?;
    if scope.topic == TopicKey::Unverifiable {
        return None;
    }
    let mut seeds = Vec::new();
    for row in rows {
        if seeds.len() >= MAX_REPLAY_SEEDS {
            break;
        }
        if !seeds.contains(&row.id) {
            seeds.push(row.id);
        }
    }
    if seeds.is_empty() {
        return None;
    }
    let max_row_id = Some(current_row_id.saturating_sub(1));
    let graph = load_scoped_graph(
        pool,
        chat_id,
        scope,
        &seeds,
        current_message_id,
        max_row_id,
        deadline,
    )
    .await?;
    let graph_nodes: Vec<&Node> = graph.nodes.iter().collect();
    if !has_confirmed_edges(&graph_nodes) {
        return None;
    }
    let links: HashMap<i64, &Node> = graph.nodes.iter().map(|node| (node.id, node)).collect();
    let mut nodes = Vec::new();
    for row in rows.iter().rev() {
        let Some(node) = links.get(&row.id) else {
            continue;
        };
        nodes.push(Node {
            id: row.id,
            author_id: if row.role == "assistant" {
                0
            } else {
                row.author_id
            },
            author_name: row.author_name.clone(),
            role: row.role.clone(),
            text: shorten(row.text.trim(), ROUTER_HISTORY_LINE_CHARS).to_owned(),
            created_at: node.created_at,
            reply_to: node.reply_to,
            trigger: node.trigger,
        });
    }
    let ids: HashSet<i64> = nodes.iter().map(|node| node.id).collect();
    if !nodes.iter().any(|node| visible_edge(node, &ids)) {
        return None;
    }
    let refs: Vec<&Node> = nodes.iter().collect();
    let speaker = scope.author_id.map(|author_id| CurrentSpeaker {
        author_id,
        name: String::new(),
    });
    let mut view = DialogueView::new(None, speaker);
    let output = view.render_router_lines(&refs);
    let kept = output.lines().count();
    if kept == 0 {
        return None;
    }
    let kept_nodes = nodes.get(nodes.len().saturating_sub(kept)..)?;
    let kept_ids: HashSet<i64> = kept_nodes.iter().map(|node| node.id).collect();
    if !kept_nodes.iter().any(|node| visible_edge(node, &kept_ids)) {
        return None;
    }
    Some(output)
}
