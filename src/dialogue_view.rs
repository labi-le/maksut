//! Turn-local compact rendering for dialogue graph nodes.

use crate::chat_text::shorten;
use crate::dialogue_graph::Node;
use crate::*;
use serde_json::json;
/// Maximum messages in one router history packet.
const ROUTER_HISTORY_LIMIT: usize = 6;
/// Maximum characters in one router history line.
pub(crate) const ROUTER_HISTORY_LINE_CHARS: usize = 400;
/// Maximum characters in the whole router history packet.
const ROUTER_HISTORY_MAX_CHARS: usize = 1200;
/// Maximum characters kept from one speaker name.
const SPEAKER_NAME_MAX_CHARS: usize = 80;
/// Maximum characters kept from one history body.
const HISTORY_BODY_MAX_CHARS: usize = 1000;
/// Hard cap on retained aliases in one view.
const MAX_TRACKED_ALIASES: usize = 4096;
/// Reserved owner token defanged in dynamic text.
const OWNER_TOKEN: &str = "owner";
/// Reserved current-speaker token defanged in dynamic text.
const CURRENT_TOKEN: &str = "current";
/// Reserved relation openings defanged in dynamic text.
const RELATION_MARKERS: [&str; 2] = ["(reply_to=", "(trigger="];

/// Trusted identity of the participant who sent the current turn.
#[derive(Clone, Debug)]
pub(crate) struct CurrentSpeaker {
    /// Telegram author id of the current speaker.
    pub author_id: i64,
    /// Current verified display name of the speaker.
    pub name: String,
}

/// Character and row budget for one history replay render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HistoryBudget {
    /// Maximum number of rendered messages.
    pub max_messages: usize,
    /// Maximum total characters across rendered message contents.
    pub max_chars: usize,
}

impl HistoryBudget {
    /// Builds the replay budget from current memory settings.
    pub(crate) fn from_config() -> Self {
        let memory = &config().memory;
        Self {
            max_messages: memory.recent_messages,
            max_chars: memory.recent_max_chars,
        }
    }
}

/// Turn-local alias registry and renderer for dialogue graph nodes.
#[derive(Clone, Debug)]
pub(crate) struct DialogueView {
    /// Trusted owner id used for owner tags.
    owner_id: Option<i64>,
    /// Verified identity of the current speaker.
    current: Option<CurrentSpeaker>,
    /// Bounded opaque participant aliases keyed by author id.
    participants: AliasTable,
    /// Bounded opaque message aliases keyed by canonical SQLite row id.
    messages: AliasTable,
    /// Message ids kept in the most recent rendered packet.
    visible: Vec<i64>,
}

impl DialogueView {
    /// Creates a turn-local view with trusted owner and current speaker context.
    pub(crate) fn new(owner_id: Option<i64>, current: Option<CurrentSpeaker>) -> Self {
        let mut participants = AliasTable {
            entries: HashMap::new(),
            next: 1,
        };
        if let Some(speaker) = current.as_ref().filter(|speaker| speaker.author_id != 0) {
            let _first_alias: usize = participants.ensure(speaker.author_id);
        }
        Self {
            owner_id,
            current,
            participants,
            messages: AliasTable {
                entries: HashMap::new(),
                next: 1,
            },
            visible: Vec::new(),
        }
    }

    /// Renders chronological history messages with stable aliases and links.
    pub(crate) fn render_history(&mut self, nodes: &[&Node], budget: HistoryBudget) -> Vec<Value> {
        self.visible.clear();
        let max_messages = budget.max_messages.min(MAX_TRACKED_ALIASES);
        if nodes.is_empty() || max_messages == 0 || budget.max_chars == 0 {
            return Vec::new();
        }
        let start = nodes.len().saturating_sub(max_messages);
        let candidates = nodes.get(start..).unwrap_or(&[]);
        let (keep, lines) =
            self.render_selected(candidates, HISTORY_BODY_MAX_CHARS, budget.max_chars, false);
        let selected = candidates.get(keep..).unwrap_or(&[]);
        selected
            .iter()
            .zip(lines)
            .map(|(node, content)| json!({"role": role_name(node), "content": content}))
            .collect()
    }

    /// Renders the newest bounded router lines for the classifier.
    pub(crate) fn render_router_lines(&mut self, nodes: &[&Node]) -> String {
        self.visible.clear();
        if nodes.is_empty() {
            return String::new();
        }
        let start = nodes.len().saturating_sub(ROUTER_HISTORY_LIMIT);
        let candidates = nodes.get(start..).unwrap_or(&[]);
        let (_keep, lines) = self.render_selected(
            candidates,
            ROUTER_HISTORY_LINE_CHARS,
            ROUTER_HISTORY_MAX_CHARS,
            true,
        );
        lines.join("\n")
    }

    /// Reserves aliases, renders lines once, then trims to the newest suffix.
    fn render_selected(
        &mut self,
        candidates: &[&Node],
        body_limit: usize,
        max_chars: usize,
        router: bool,
    ) -> (usize, Vec<String>) {
        self.messages.fit(candidates.len());
        self.participants.fit(candidates.len());
        for node in candidates.iter().copied() {
            let _alias: usize = self.messages.ensure(node.id);
            if !is_assistant(node) {
                let _participant: usize = self.participants.ensure(node.author_id);
            }
        }
        let mut bodies = Vec::with_capacity(candidates.len());
        let mut lines = Vec::with_capacity(candidates.len());
        for node in candidates.iter().copied() {
            let body = bounded_escaped(&node.text, body_limit);
            let mut line = self.format_line(node, &body, &|_: i64| false, router);
            if router {
                clamp_chars_in_place(&mut line, ROUTER_HISTORY_LINE_CHARS);
            }
            bodies.push(body);
            lines.push(line);
        }
        let mut keep = lines.len();
        let mut used = 0_usize;
        while keep > 0 {
            let index = keep.saturating_sub(1);
            let cost = lines.get(index).map_or(0, |line| {
                line.chars().count().saturating_add(usize::from(router))
            });
            let next = used.saturating_add(cost);
            if keep < lines.len() && next > max_chars {
                break;
            }
            used = next;
            keep = index;
        }
        let dropped = candidates.get(..keep).unwrap_or(&[]);
        let hidden = |target: i64| dropped.iter().any(|row| row.id == target);
        for ((line, node), body) in lines
            .iter_mut()
            .skip(keep)
            .zip(candidates.iter().copied().skip(keep))
            .zip(bodies.iter().skip(keep))
        {
            if node.reply_to.is_some_and(&hidden) || node.trigger.is_some_and(&hidden) {
                let mut rebuilt = self.format_line(node, body, &hidden, router);
                if router {
                    clamp_chars_in_place(&mut rebuilt, ROUTER_HISTORY_LINE_CHARS);
                }
                *line = rebuilt;
            }
        }
        let mut selected = lines.split_off(keep);
        self.visible
            .extend(candidates.iter().copied().skip(keep).map(|node| node.id));
        if !router
            && let Some(last) = selected.last_mut()
            && last.chars().count() > max_chars
        {
            clip_word_in_place(last, max_chars);
        }
        (keep, selected)
    }

    /// Formats one history or router line using already-escaped body text.
    fn format_line(
        &self,
        node: &Node,
        body: &str,
        hidden: &impl Fn(i64) -> bool,
        router: bool,
    ) -> String {
        let alias = self.messages.get(node.id).unwrap_or(0);
        let relations = self.render_relations(node, hidden);
        let mut line = if is_assistant(node) {
            if router {
                format!("assistant бот [m{alias}]{relations}:")
            } else {
                format!("[m{alias}]{relations}")
            }
        } else {
            let participant = self.participants.get(node.author_id).unwrap_or(0);
            let name = prepare_name(self.display_name(node.author_id, &node.author_name));
            let owner = if self.is_owner(node.author_id) {
                " [owner]"
            } else {
                ""
            };
            let current_mark = if router && self.is_current(node.author_id) {
                " [current]"
            } else {
                ""
            };
            let prefix = if router { "user " } else { "" };
            format!("{prefix}{name} [p{participant}]{owner}{current_mark} [m{alias}]{relations}:")
        };
        if !body.is_empty() {
            line.push(' ');
            line.push_str(body);
        }
        line
    }

    /// Formats visible parent links while omitting hidden or unresolved targets.
    fn render_relations(&self, node: &Node, hidden: &impl Fn(i64) -> bool) -> String {
        let reply = node
            .reply_to
            .filter(|target| *target != node.id && !hidden(*target))
            .and_then(|target| self.messages.get(target));
        let trigger = node
            .trigger
            .filter(|target| *target != node.id && !hidden(*target))
            .and_then(|target| self.messages.get(target));
        match (reply, trigger) {
            (None, None) => String::new(),
            (Some(alias), None) => format!(" (reply_to=m{alias})"),
            (None, Some(alias)) => format!(" (trigger=m{alias})"),
            (Some(reply_alias), Some(trigger_alias)) => {
                format!(" (reply_to=m{reply_alias} trigger=m{trigger_alias})")
            }
        }
    }
    /// Returns the visible message alias for a row kept in the latest render.
    pub(crate) fn message_reference(&self, id: i64) -> Option<String> {
        if !self.visible.contains(&id) {
            return None;
        }
        self.messages.get(id).map(|alias| format!("m{alias}"))
    }
    /// Formats a speaker label with a stable participant alias and owner tag.
    pub(crate) fn speaker_label(&mut self, author_id: i64, author_name: &str) -> String {
        let alias = self.participants.ensure(author_id);
        let name = prepare_name(self.display_name(author_id, author_name));
        let owner = if self.is_owner(author_id) {
            " [owner]"
        } else {
            ""
        };
        format!("{name} [p{alias}]{owner}")
    }
    /// Resolves the verified current name or the stored historical name.
    fn display_name<'name>(&'name self, author_id: i64, stored_name: &'name str) -> &'name str {
        self.current
            .as_ref()
            .filter(|speaker| {
                author_id != 0 && speaker.author_id == author_id && !speaker.name.trim().is_empty()
            })
            .map_or(stored_name, |speaker| speaker.name.as_str())
    }
    /// Whether the author id is the verified non-zero owner.
    fn is_owner(&self, author_id: i64) -> bool {
        author_id != 0 && self.owner_id == Some(author_id)
    }
    /// Whether the author id matches the verified current speaker.
    fn is_current(&self, author_id: i64) -> bool {
        author_id != 0
            && self
                .current
                .as_ref()
                .is_some_and(|speaker| speaker.author_id == author_id)
    }
}

/// Bounded id-to-alias table that resets only when its hard cap is reached.
#[derive(Clone, Debug)]
struct AliasTable {
    /// Assigned alias number by canonical id.
    entries: HashMap<i64, usize>,
    /// Next alias number to assign.
    next: usize,
}

impl AliasTable {
    /// Returns the assigned alias for an id.
    fn get(&self, id: i64) -> Option<usize> {
        self.entries.get(&id).copied()
    }

    /// Clears stale aliases when one render would exceed the hard cap.
    fn fit(&mut self, incoming: usize) {
        if self.entries.len().saturating_add(incoming) > MAX_TRACKED_ALIASES {
            self.entries.clear();
        }
    }

    /// Assigns and stores a new alias for an untracked id.
    fn ensure(&mut self, id: i64) -> usize {
        if let Some(alias) = self.get(id) {
            return alias;
        }
        if self.entries.len() >= MAX_TRACKED_ALIASES {
            self.entries.clear();
        }
        let alias = self.next;
        self.next = self.next.saturating_add(1);
        let _previous: Option<usize> = self.entries.insert(id, alias);
        alias
    }
}

/// Whether any visible node carries a confirmed graph edge.
pub(crate) fn has_confirmed_edges(nodes: &[&Node]) -> bool {
    nodes
        .iter()
        .any(|node| node.reply_to.is_some() || node.trigger.is_some())
}
/// Whether the node is an assistant row according to its native role.
fn is_assistant(node: &Node) -> bool {
    node.role == "assistant"
}
/// Native history role for one graph node.
fn role_name(node: &Node) -> &'static str {
    if is_assistant(node) {
        "assistant"
    } else {
        "user"
    }
}
/// Clamps a rendered line at a hard character cap and trims trailing whitespace.
fn clamp_chars_in_place(value: &mut String, max_chars: usize) {
    if value.chars().count() <= max_chars {
        return;
    }
    let end = value
        .char_indices()
        .nth(max_chars)
        .map_or(value.len(), |(index, _)| index);
    value.truncate(end);
    let trimmed_len = value.trim_end().len();
    value.truncate(trimmed_len);
}
/// Clips a rendered line at a word boundary within a character cap.
fn clip_word_in_place(value: &mut String, max_chars: usize) {
    if value.chars().count() <= max_chars {
        return;
    }
    let clipped_len = shorten(value.as_str(), max_chars).len();
    value.truncate(clipped_len);
}
/// Escapes a speaker name and removes delimiter spoofing.
fn prepare_name(raw: &str) -> String {
    let name = bounded_escaped(raw, SPEAKER_NAME_MAX_CHARS);
    let sanitized = if name.contains(':') {
        name.replace(':', "-")
    } else {
        name
    };
    if !sanitized.is_empty() {
        return sanitized;
    }
    "неизвестен".to_owned()
}
/// Escapes and bounds dynamic text to a character budget.
fn bounded_escaped(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let escaped = escape_text(shorten(raw.trim(), max_chars));
    let trimmed_len = escaped.trim().len();
    let mut value = if trimmed_len == escaped.len() {
        escaped
    } else {
        escaped.trim().to_owned()
    };
    if value.chars().count() > max_chars {
        clip_word_in_place(&mut value, max_chars);
    }
    value
}
/// Flattens control characters and defangs reserved dialogue markers.
pub(crate) fn escape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(character) = rest.chars().next() {
        rest = rest.get(character.len_utf8()..).unwrap_or("");
        if character == '[' {
            if let Some((inner, tail)) = rest.split_once(']')
                && !inner.contains('[')
                && (inner.eq_ignore_ascii_case(OWNER_TOKEN)
                    || inner.eq_ignore_ascii_case(CURRENT_TOKEN)
                    || is_alias_token(inner))
            {
                if inner.eq_ignore_ascii_case(OWNER_TOKEN) {
                    out.push_str("[ owner ]");
                } else if inner.eq_ignore_ascii_case(CURRENT_TOKEN) {
                    out.push_str("[ current ]");
                } else {
                    out.push_str("[ ");
                    out.push_str(inner);
                    out.push_str(" ]");
                }
                rest = tail;
                continue;
            }
            out.push('[');
        } else if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            out.push(' ');
        } else {
            out.push(character);
        }
    }
    defang_relations(out)
}
/// Whether bracket contents look like `[m<digits>]` or `[p<digits>]`.
fn is_alias_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    matches!(bytes.first().copied(), Some(b'm' | b'M' | b'p' | b'P'))
        && bytes
            .get(1..)
            .is_some_and(|rest| !rest.is_empty() && rest.iter().all(u8::is_ascii_digit))
}
/// Defangs relation openings inside dynamic text.
fn defang_relations(text: String) -> String {
    let marker = |needle: &[u8]| {
        text.as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
    };
    if !marker(b"(reply_to=") && !marker(b"(trigger=") {
        return text;
    }
    let mut out = String::with_capacity(text.len().saturating_add(4));
    for (index, character) in text.char_indices() {
        let relation = character == '('
            && RELATION_MARKERS.iter().any(|needle| {
                text.get(index..index.saturating_add(needle.len()))
                    .is_some_and(|head| head.eq_ignore_ascii_case(needle))
            });
        if relation {
            out.push_str("( ");
        } else {
            out.push(character);
        }
    }
    out
}
