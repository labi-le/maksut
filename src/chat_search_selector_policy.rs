//! Frozen C01 selector prompt, strict parser, and render block.

use crate::*;
use core::fmt;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;

/// SHA-256 of the frozen selector system prompt.
pub(crate) const PROMPT_SHA256: &str =
    "28cea15e9d27c7870ac6806370440b1ab4999ce70f66a343b5d7d791fff8f830";
/// Maximum candidates in one selector prompt.
pub(crate) const MAX_CANDIDATES: usize = 60;
/// Maximum selected labels.
pub(crate) const MAX_SELECTED: usize = 5;
/// Maximum serialized prompt characters.
pub(crate) const MAX_INPUT_CHARS: usize = 64_000;
/// Candidate display text cap.
pub(crate) const CANDIDATE_TEXT_MAX: usize = 400;
/// Context display text cap.
pub(crate) const CONTEXT_TEXT_MAX: usize = 200;
/// Maximum preceding context rows.
pub(crate) const MAX_PRECEDING: usize = 3;
/// Maximum following context rows.
pub(crate) const MAX_FOLLOWING: usize = 2;
/// Maximum rendered block characters.
pub(crate) const RENDER_BLOCK_MAX: usize = 4000;
/// Frozen date offset in seconds.
const FROZEN_OFFSET_SECS: i64 = 3 * 3600;

/// One canonical row eligible for selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PolicyRow {
    /// SQLite row id.
    pub message_id: i64,
    /// Display author.
    pub author: String,
    /// Effective author id.
    pub author_id: i64,
    /// Unix timestamp.
    pub created_at: i64,
    /// Original row text.
    pub text: String,
}

/// One context row with capped display text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ContextBlock {
    /// SQLite row id.
    pub message_id: i64,
    /// Display author.
    pub author: String,
    /// Effective author id.
    pub author_id: i64,
    /// Unix timestamp.
    pub created_at: i64,
    /// Frozen display date.
    pub date: String,
    /// Capped display text.
    pub text: String,
}

/// One candidate block with bounded neighbors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CandidateBlock {
    /// SQLite row id.
    pub row_id: i64,
    /// Display author.
    pub author: String,
    /// Effective author id.
    pub author_id: i64,
    /// Unix timestamp.
    pub created_at: i64,
    /// Frozen display date.
    pub date: String,
    /// Capped display text.
    pub text: String,
    /// Chronological preceding rows.
    pub context_previous: Vec<ContextBlock>,
    /// Chronological following rows.
    pub context_following: Vec<ContextBlock>,
}

/// One selector prompt message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SelectorMessage {
    /// Message role.
    pub role: String,
    /// Message content.
    pub content: String,
}

/// Frozen prompt messages and size accounting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectorPrompt {
    /// System and user messages.
    pub messages: Vec<SelectorMessage>,
    /// Input characters including the system prompt.
    pub input_chars: usize,
    /// Serialized message array characters.
    pub serialized_chars: usize,
}

/// Parsed evidence payload supplied to the selector model.
#[derive(Serialize)]
struct EvidencePayload {
    /// Frozen evidence column names.
    columns: [&'static str; 6],
    /// Evidence rows in candidate order.
    rows: Vec<EvidenceRow>,
    /// Candidate identity and neighbor metadata.
    candidates: Vec<CandidateEntry>,
}

/// One serialized evidence row tuple.
#[derive(Serialize)]
struct EvidenceRow(i64, String, i64, i64, String, String);

/// Candidate metadata in the evidence payload.
#[derive(Serialize)]
struct CandidateEntry {
    /// Frozen candidate label.
    candidate_id: String,
    /// Canonical SQLite row id.
    message_id: i64,
    /// Attached previous context row ids.
    context_previous: Vec<i64>,
    /// Attached following context row ids.
    context_following: Vec<i64>,
}

/// Frozen word-boundary shortener.
pub(crate) fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let head: String = text.chars().take(max_chars).collect();
    if let Some(cut) = head.rfind(' ')
        && cut > 0
        && let Some(prefix) = head.get(..cut)
    {
        let trimmed = prefix.trim_end();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    head.trim_end().to_owned()
}

/// Formats one frozen UTC+3 display timestamp.
fn frozen_date(unix_secs: i64) -> String {
    time_fmt::format_weekday_time_with(unix_secs, FROZEN_OFFSET_SECS)
}

/// Builds one frozen context block from a canonical row.
pub(crate) fn context_block(row: &PolicyRow) -> ContextBlock {
    ContextBlock {
        message_id: row.message_id,
        author: row.author.clone(),
        author_id: row.author_id,
        created_at: row.created_at,
        date: frozen_date(row.created_at),
        text: shorten(&row.text, CONTEXT_TEXT_MAX),
    }
}

/// Builds one candidate block with already bounded canonical neighbors.
pub(crate) fn candidate_block(
    row: &PolicyRow,
    context_previous: Vec<ContextBlock>,
    context_following: Vec<ContextBlock>,
) -> CandidateBlock {
    CandidateBlock {
        row_id: row.message_id,
        author: row.author.clone(),
        author_id: row.author_id,
        created_at: row.created_at,
        date: frozen_date(row.created_at),
        text: shorten(&row.text, CANDIDATE_TEXT_MAX),
        context_previous,
        context_following,
    }
}

/// Builds bounded candidate blocks in union order.
///
/// # Errors
///
/// Returns a static error on overflow, duplicate, or ineligible ids.
pub(crate) fn build_candidates(
    eligible_sorted: &[PolicyRow],
    union_ids: &[i64],
) -> Result<Vec<CandidateBlock>, &'static str> {
    if union_ids.len() > MAX_CANDIDATES {
        return Err("candidate_union_overflow");
    }
    let mut seen_ids = HashSet::new();
    let mut candidates = Vec::with_capacity(union_ids.len());
    for id in union_ids {
        if !seen_ids.insert(*id) {
            return Err("duplicate_candidate_id");
        }
        let Ok(position) = eligible_sorted.binary_search_by_key(id, |row| row.message_id) else {
            return Err("candidate_not_eligible");
        };
        let Some(row) = eligible_sorted.get(position) else {
            return Err("candidate_not_eligible");
        };
        let mut previous = Vec::new();
        for other in eligible_sorted.get(..position).unwrap_or(&[]).iter().rev() {
            if previous.len() >= MAX_PRECEDING {
                break;
            }
            if other.message_id < row.message_id && other.created_at <= row.created_at {
                previous.push(context_block(other));
            }
        }
        previous.reverse();
        let mut following = Vec::new();
        for other in eligible_sorted
            .get(position.saturating_add(1)..)
            .unwrap_or(&[])
        {
            if following.len() >= MAX_FOLLOWING {
                break;
            }
            if other.message_id > row.message_id && other.created_at >= row.created_at {
                following.push(context_block(other));
            }
        }
        candidates.push(candidate_block(row, previous, following));
    }
    Ok(candidates)
}

/// Builds the frozen zero-based candidate label.
fn candidate_label(position: usize) -> String {
    format!("C{:02}", position.saturating_add(1))
}

/// Builds the frozen C01 label list for a candidate count.
pub(crate) fn candidate_labels(count: usize) -> Vec<String> {
    (0..count).map(candidate_label).collect()
}

/// Flattens candidate blocks into frozen evidence rows.
fn payload_rows(candidates: &[CandidateBlock]) -> Vec<EvidenceRow> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for candidate in candidates {
        if seen.insert(candidate.row_id) {
            rows.push(EvidenceRow(
                candidate.row_id,
                candidate.author.clone(),
                candidate.author_id,
                candidate.created_at,
                candidate.date.clone(),
                candidate.text.clone(),
            ));
        }
    }
    for candidate in candidates {
        for context in candidate
            .context_previous
            .iter()
            .chain(candidate.context_following.iter())
        {
            if seen.insert(context.message_id) {
                rows.push(EvidenceRow(
                    context.message_id,
                    context.author.clone(),
                    context.author_id,
                    context.created_at,
                    context.date.clone(),
                    context.text.clone(),
                ));
            }
        }
    }
    rows
}

/// Checks the frozen prompt hash once per process.
fn prompt_hash_valid() -> bool {
    static VALID: LazyLock<bool> = LazyLock::new(|| {
        chat_selector_policy::sha256_hex(CHAT_SEARCH_SELECTOR_PROMPT) == PROMPT_SHA256
    });
    *VALID
}

/// Builds the frozen selector prompt for one query and candidate list.
///
/// # Errors
///
/// Returns a static error on candidate or prompt overflow.
pub(crate) fn build_prompt(
    query: &str,
    candidates: &[CandidateBlock],
) -> Result<SelectorPrompt, &'static str> {
    if !prompt_hash_valid() {
        return Err("prompt_hash_mismatch");
    }
    if candidates.len() > MAX_CANDIDATES {
        return Err("candidate_count_overflow");
    }
    let payload = EvidencePayload {
        columns: [
            "message_id",
            "author",
            "author_id",
            "created_at",
            "date",
            "text",
        ],
        rows: payload_rows(candidates),
        candidates: candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| CandidateEntry {
                candidate_id: candidate_label(index),
                message_id: candidate.row_id,
                context_previous: candidate
                    .context_previous
                    .iter()
                    .map(|row| row.message_id)
                    .collect(),
                context_following: candidate
                    .context_following
                    .iter()
                    .map(|row| row.message_id)
                    .collect(),
            })
            .collect(),
    };
    let payload_json = serde_json::to_string(&payload).map_err(|_error| "prompt_serialization")?;
    let user = format!(
        "Вопрос:\n{query}\n\nТаблица строк (rows) и кандидаты (candidates):\n{payload_json}\n\nВерни только JSON."
    );
    let system = CHAT_SEARCH_SELECTOR_PROMPT;
    let messages = vec![
        SelectorMessage {
            role: "system".to_owned(),
            content: system.to_owned(),
        },
        SelectorMessage {
            role: "user".to_owned(),
            content: user.clone(),
        },
    ];
    let input_chars = system.chars().count().saturating_add(user.chars().count());
    let serialized = serde_json::to_string(&messages).map_err(|_error| "prompt_serialization")?;
    let serialized_chars = serialized.chars().count();
    if input_chars > MAX_INPUT_CHARS || serialized_chars > MAX_INPUT_CHARS {
        return Err("selection_input_overflow");
    }
    Ok(SelectorPrompt {
        messages,
        input_chars,
        serialized_chars,
    })
}

/// Whether a value matches the frozen C01..C60 label grammar.
pub(crate) fn is_valid_label(label: &str) -> bool {
    let Some(rest) = label.strip_prefix('C') else {
        return false;
    };
    if rest.len() != 2 || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    rest.parse::<u8>()
        .is_ok_and(|number| (1..=60).contains(&number))
}

/// Strict root object parser for selector replies.
#[derive(Default)]
struct StrictRoot {
    /// Captured `selected_ids` field, if present.
    selected_ids: Option<Value>,
}

/// Visitor that rejects unknown root keys.
struct StrictRootVisitor;

impl<'de> Visitor<'de> for StrictRootVisitor {
    type Value = StrictRoot;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object with selected_ids")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut root = StrictRoot::default();
        while let Some(key) = map.next_key::<String>()? {
            if key != "selected_ids" {
                return Err(de::Error::custom("unexpected_keys"));
            }
            if root.selected_ids.is_some() {
                return Err(de::Error::custom("duplicate_key"));
            }
            let value: Value = map.next_value()?;
            root.selected_ids = Some(value);
        }
        if root.selected_ids.is_none() {
            return Err(de::Error::custom("missing_selected_ids"));
        }
        Ok(root)
    }
}

impl<'de> Deserialize<'de> for StrictRoot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(StrictRootVisitor)
    }
}

/// Maps a JSON parse failure to a static reason.
fn parse_error_reason(error: &serde_json::Error) -> &'static str {
    let text = error.to_string();
    if text.contains("duplicate_key") {
        "duplicate_key"
    } else if text.contains("unexpected_keys") {
        "unexpected_keys"
    } else if text.contains("missing_selected_ids") {
        "missing_selected_ids"
    } else {
        "invalid_json"
    }
}

/// Strictly parses the selector completion against allowed labels.
///
/// # Errors
///
/// Returns a static error reason on any malformed or out-of-subset response.
pub(crate) fn parse_selection(
    content: &str,
    allowed_labels: &[String],
) -> Result<Vec<String>, &'static str> {
    if allowed_labels.is_empty() || allowed_labels.len() > MAX_CANDIDATES {
        return Err("allowed_labels_invalid");
    }
    let mut allowed = HashSet::new();
    for label in allowed_labels {
        if !is_valid_label(label) || !allowed.insert(label.as_str()) {
            return Err("allowed_labels_invalid");
        }
    }
    let root: StrictRoot =
        serde_json::from_str(content).map_err(|error| parse_error_reason(&error))?;
    let Some(ids_value) = root.selected_ids else {
        return Err("missing_selected_ids");
    };
    let Some(items) = ids_value.as_array() else {
        return Err("selected_ids_not_list");
    };
    if items.len() > MAX_SELECTED {
        return Err("too_many_selected_ids");
    }
    let mut seen = HashSet::new();
    let mut selected = Vec::with_capacity(items.len());
    for item in items {
        let Some(label) = item.as_str() else {
            return Err("selected_id_not_string");
        };
        if !is_valid_label(label) {
            return Err("selected_id_not_label");
        }
        if !seen.insert(label) {
            return Err("duplicate_selected_id");
        }
        if !allowed.contains(label) {
            return Err("selected_id_not_subset");
        }
        selected.push(label.to_owned());
    }
    Ok(selected)
}
