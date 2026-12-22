//! Pure frozen window policy for selector embeddings.

use core::fmt::Write as _;
use sha2::{Digest as _, Sha256};

/// Maximum characters in either embedding input.
pub(crate) const MAX_WINDOW_CHARS: usize = 1200;
/// Maximum characters taken from one context row.
pub(crate) const CONTEXT_ROW_CHARS: usize = 200;
/// Maximum cumulative context characters.
pub(crate) const CONTEXT_MAX_CHARS: usize = 300;
/// Maximum context rows preceding a source row.
pub(crate) const MAX_CONTEXT_ROWS: usize = 3;

/// One eligible row used to build contextual windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowRow {
    /// SQLite row id.
    pub id: i64,
    /// Row timestamp.
    pub created_at: i64,
    /// Raw message text.
    pub text: String,
}

/// Singleton and contextual inputs for one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowInputs {
    /// Source text truncated to the embedding cap.
    pub singleton: String,
    /// Chronological context plus source, bounded to the embedding cap.
    pub window: String,
}

/// Truncates to at most `max` Unicode scalar values.
pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Builds both inputs for `source` from eligible rows sorted by id.
pub(crate) fn build_window(source: &WindowRow, eligible_sorted: &[WindowRow]) -> WindowInputs {
    let Ok(position) = eligible_sorted.binary_search_by_key(&source.id, |row| row.id) else {
        let singleton = truncate_chars(&source.text, MAX_WINDOW_CHARS);
        return WindowInputs {
            window: singleton.clone(),
            singleton,
        };
    };
    let mut chosen: Vec<String> = Vec::with_capacity(MAX_CONTEXT_ROWS);
    let mut used = 0_usize;
    for other in eligible_sorted
        .get(..position)
        .unwrap_or_default()
        .iter()
        .rev()
    {
        if chosen.len() >= MAX_CONTEXT_ROWS {
            break;
        }
        if other.id >= source.id || other.created_at > source.created_at {
            continue;
        }
        let text = truncate_chars(&other.text, CONTEXT_ROW_CHARS);
        let length = text.chars().count();
        if used.saturating_add(length) > CONTEXT_MAX_CHARS {
            break;
        }
        used = used.saturating_add(length);
        chosen.push(text);
    }
    chosen.reverse();
    let singleton = truncate_chars(&source.text, MAX_WINDOW_CHARS);
    let window = if chosen.is_empty() {
        singleton.clone()
    } else {
        let prefix = chosen.join("\n");
        let source_len = singleton.chars().count();
        let room = MAX_WINDOW_CHARS.saturating_sub(source_len.saturating_add(1));
        if room == 0 {
            singleton.clone()
        } else {
            let prefix_len = prefix.chars().count();
            let skip = prefix_len.saturating_sub(room);
            let suffix: String = prefix.chars().skip(skip).collect();
            let mut window = String::with_capacity(
                suffix
                    .len()
                    .saturating_add(singleton.len())
                    .saturating_add(1),
            );
            window.push_str(&suffix);
            window.push('\n');
            window.push_str(&singleton);
            window
        }
    };
    WindowInputs { singleton, window }
}

/// Lowercase SHA-256 hex digest of one UTF-8 input.
pub(crate) fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _result = write!(hex, "{byte:02x}");
    }
    hex
}
