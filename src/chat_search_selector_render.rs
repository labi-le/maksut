//! Frozen C01 rendered row ordering and compact JSON block envelope.

use crate::chat_search_selector_policy::{
    CandidateBlock, MAX_SELECTED, RENDER_BLOCK_MAX, is_valid_label,
};
use serde::Serialize;
use std::collections::HashSet;

/// One rendered canonical row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CanonicalOutputRow {
    /// Row id as a string.
    pub message_id: String,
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

/// One rendered context row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ContextOutputRow {
    /// Selected canonical row id as a string.
    pub for_message_id: String,
    /// Context row id as a string.
    pub message_id: String,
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

/// Rendered selected rows and their serialized block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenderedSelection {
    /// Selected canonical rows in selected order.
    pub rows: Vec<CanonicalOutputRow>,
    /// Unique context rows that fit.
    pub context_rows: Vec<ContextOutputRow>,
    /// Linked dialogue evidence text, when verified links exist.
    pub linked_evidence: Option<String>,
    /// Compact UTF-8 JSON block.
    pub block: String,
    /// Block character count.
    pub block_chars: usize,
}

/// Serialized rendered selector block.
#[derive(Serialize)]
struct RenderedBlock<'rows> {
    /// Selected canonical rows.
    rows: &'rows [CanonicalOutputRow],
    /// Selected context rows.
    context_rows: &'rows [ContextOutputRow],
    /// Non-selectable linked dialogue evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_evidence: Option<&'rows str>,
}

/// Serializes selected rows into the frozen block envelope.
///
/// # Errors
///
/// Returns `"render_serialization"` when JSON serialization fails.
fn serialize_block(
    rows: &[CanonicalOutputRow],
    context_rows: &[ContextOutputRow],
) -> Result<String, &'static str> {
    serialize_block_with_evidence(rows, context_rows, None)
}

/// Serializes rows and optional linked evidence into the block envelope.
///
/// # Errors
///
/// Returns `"render_serialization"` when JSON serialization fails.
fn serialize_block_with_evidence(
    rows: &[CanonicalOutputRow],
    context_rows: &[ContextOutputRow],
    linked_evidence: Option<&str>,
) -> Result<String, &'static str> {
    serde_json::to_string(&RenderedBlock {
        rows,
        context_rows,
        linked_evidence,
    })
    .map_err(|_error| "render_serialization")
}

impl RenderedSelection {
    /// Adds linked evidence only when it fits alongside selected and context rows.
    pub(crate) fn try_add_evidence(&mut self, evidence: &[String]) -> bool {
        if self.rows.is_empty() || evidence.is_empty() {
            return false;
        }
        let mut text = String::new();
        let mut accepted_block: Option<String> = None;
        for line in evidence {
            if line.is_empty() {
                continue;
            }
            let previous_len = text.len();
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            let Ok(trial_block) =
                serialize_block_with_evidence(&self.rows, &self.context_rows, Some(&text))
            else {
                text.truncate(previous_len);
                break;
            };
            if trial_block.chars().count() > RENDER_BLOCK_MAX {
                text.truncate(previous_len);
                break;
            }
            accepted_block = Some(trial_block);
        }
        let Some(block) = accepted_block else {
            return false;
        };
        let block_chars = block.chars().count();
        if block_chars > RENDER_BLOCK_MAX {
            return false;
        }
        self.linked_evidence = Some(text);
        self.block = block;
        self.block_chars = block_chars;
        true
    }
}

/// Renders selected labels into frozen canonical and context rows.
///
/// # Errors
///
/// Returns a static error when a label is invalid or the canonical block overflows.
pub(crate) fn render_selected(
    candidates: &[CandidateBlock],
    selected_labels: &[String],
) -> Result<RenderedSelection, &'static str> {
    if selected_labels.len() > MAX_SELECTED {
        return Err("too_many_selected_ids");
    }
    let mut rows = Vec::with_capacity(selected_labels.len());
    let mut seen_ids = HashSet::new();
    let mut selected_indices = Vec::with_capacity(selected_labels.len());
    for label in selected_labels {
        if !is_valid_label(label) {
            return Err("selected_id_not_label");
        }
        let digits = label.strip_prefix('C').ok_or("selected_id_not_label")?;
        let number = digits
            .parse::<usize>()
            .map_err(|_error| "selected_id_not_label")?;
        let index = number.checked_sub(1).ok_or("selected_id_not_label")?;
        let candidate = candidates.get(index).ok_or("selected_id_not_subset")?;
        if !seen_ids.insert(candidate.row_id) {
            return Err("duplicate_selected_id");
        }
        selected_indices.push(index);
        rows.push(CanonicalOutputRow {
            message_id: candidate.row_id.to_string(),
            author: candidate.author.clone(),
            author_id: candidate.author_id,
            created_at: candidate.created_at,
            date: candidate.date.clone(),
            text: candidate.text.clone(),
        });
    }
    let canonical_block = serialize_block(&rows, &[])?;
    if canonical_block.chars().count() > RENDER_BLOCK_MAX {
        return Err("canonical_block_overflow");
    }
    let mut unique_context = Vec::new();
    let mut seen_context = seen_ids;
    for index in selected_indices {
        let Some(candidate) = candidates.get(index) else {
            return Err("selected_id_not_subset");
        };
        for context in candidate
            .context_previous
            .iter()
            .chain(candidate.context_following.iter())
        {
            if seen_context.insert(context.message_id) {
                unique_context.push((candidate.row_id, context));
            }
        }
    }
    let mut context_rows = Vec::new();
    for (for_message_id, context) in unique_context {
        let row = ContextOutputRow {
            for_message_id: for_message_id.to_string(),
            message_id: context.message_id.to_string(),
            author: context.author.clone(),
            author_id: context.author_id,
            created_at: context.created_at,
            date: context.date.clone(),
            text: context.text.clone(),
        };
        context_rows.push(row);
        let trial_block = serialize_block(&rows, &context_rows)?;
        if trial_block.chars().count() > RENDER_BLOCK_MAX {
            drop(context_rows.pop());
            break;
        }
    }
    let block = serialize_block_with_evidence(&rows, &context_rows, None)?;
    let block_chars = block.chars().count();
    if block_chars > RENDER_BLOCK_MAX {
        return Err("render_block_overflow");
    }
    Ok(RenderedSelection {
        rows,
        context_rows,
        linked_evidence: None,
        block,
        block_chars,
    })
}
