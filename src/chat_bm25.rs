//! Frozen Okapi BM25 candidate generation over bounded canonical rows.

#![expect(
    clippy::float_arithmetic,
    reason = "BM25 scores are approximate floating-point values"
)]

extern crate alloc;

use crate::*;
use alloc::collections::BTreeSet;
use core::mem::take;
use core::sync::atomic::{AtomicBool, Ordering};

/// Okapi BM25 term-frequency saturation.
const K1: f64 = 1.2;
/// Okapi BM25 document-length normalization.
const BM25_B: f64 = 0.75;

/// One row supplied to BM25.
pub(crate) struct Bm25Row<'text> {
    /// SQLite row id.
    pub id: i64,
    /// Row text.
    pub text: &'text str,
}

/// One scored BM25 row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bm25Hit {
    /// SQLite row id.
    pub row_id: i64,
    /// Full-precision score.
    pub score: f64,
}

/// Converts a usize count to f64 with u32 saturation.
fn count_f64(value: usize) -> f64 {
    u32::try_from(value).map_or_else(|_error| f64::from(u32::MAX), f64::from)
}

/// Appends one folded character or flushes the current token.
fn push_folded_char(ch: char, tokens: &mut Vec<String>, current: &mut String) {
    if ch.is_alphanumeric() {
        current.push(ch);
        return;
    }
    if !current.is_empty() {
        tokens.push(take(current));
    }
}

/// Tokenizes with Unicode lowercase folding and maximal alphanumeric runs.
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        match ch {
            'ß' | 'ẞ' => {
                push_folded_char('s', &mut tokens, &mut current);
                push_folded_char('s', &mut tokens, &mut current);
            }
            'ς' => push_folded_char('σ', &mut tokens, &mut current),
            _ => {
                for folded in ch.to_lowercase() {
                    push_folded_char(folded, &mut tokens, &mut current);
                }
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Checks cooperative cancellation and local deadline bounds.
///
/// # Errors
///
/// Returns `"cancelled"` or `"timeout"` when a bound trips.
fn check_cancelled(
    cancel: Option<&AtomicBool>,
    deadline: Option<time::Instant>,
) -> Result<(), &'static str> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("cancelled");
    }
    if deadline.is_some_and(|limit| time::Instant::now() >= limit) {
        return Err("timeout");
    }
    Ok(())
}

/// Scores rows with the frozen BM25 policy and returns the top `limit`.
///
/// # Errors
///
/// Returns `"cancelled"` or `"timeout"` when cooperative bounds trip.
pub(crate) fn score_rows(
    rows: &[Bm25Row<'_>],
    query: &str,
    limit: usize,
    cancel: Option<&AtomicBool>,
    deadline: Option<time::Instant>,
) -> Result<Vec<Bm25Hit>, &'static str> {
    if rows.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let query_tokens = tokenize(query);
    if query_tokens.is_empty() {
        return Ok(Vec::new());
    }
    let unique_terms: BTreeSet<&str> = query_tokens.iter().map(String::as_str).collect();
    let mut stats: Vec<(i64, usize, HashMap<String, usize>)> = Vec::with_capacity(rows.len());
    let mut total_dl = 0_usize;
    for row in rows {
        check_cancelled(cancel, deadline)?;
        let tokens = tokenize(row.text);
        let dl = tokens.len();
        total_dl = total_dl.saturating_add(dl);
        let mut tf: HashMap<String, usize> = HashMap::new();
        for token in tokens {
            if unique_terms.contains(token.as_str()) {
                let count = tf.entry(token).or_insert(0);
                *count = count.saturating_add(1);
            }
        }
        stats.push((row.id, dl, tf));
    }
    let n = stats.len();
    let avgdl = count_f64(total_dl) / count_f64(n);
    let avgdl_effective = if avgdl > 0.0_f64 { avgdl } else { 1.0_f64 };
    let mut idf: HashMap<&str, f64> = HashMap::with_capacity(unique_terms.len());
    for term in &unique_terms {
        let df = stats
            .iter()
            .filter(|(_, _, tf)| tf.contains_key(*term))
            .count();
        let numerator = count_f64(n) - count_f64(df) + 0.5_f64;
        let denominator = count_f64(df) + 0.5_f64;
        let value = (numerator / denominator).ln_1p();
        let _previous: Option<f64> = idf.insert(*term, value);
    }
    let mut hits = Vec::new();
    for (row_id, dl, tf) in stats {
        check_cancelled(cancel, deadline)?;
        let norm = K1 * (1.0_f64 - BM25_B + BM25_B * count_f64(dl) / avgdl_effective);
        let mut score = 0.0_f64;
        for term in &query_tokens {
            let count = tf.get(term).copied().unwrap_or(0);
            if count == 0 {
                continue;
            }
            let tf_f = count_f64(count);
            let term_idf = idf.get(term.as_str()).copied().unwrap_or(0.0_f64);
            score += term_idf * (tf_f * (K1 + 1.0_f64)) / (tf_f + norm);
        }
        if score > 0.0_f64 {
            hits.push(Bm25Hit { row_id, score });
        }
    }
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| right.row_id.cmp(&left.row_id))
    });
    hits.truncate(limit);
    Ok(hits)
}
