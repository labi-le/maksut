//! `chat_search` argument parsing and the bounded lexical scorer.
//!
//! Kept apart from retrieval so `src/chat_search.rs` stays inside the module
//! size bound. Dates are display-zone calendar days; the scorer only reads the query
//! words and one candidate row.

use crate::*;
use core::iter::repeat_n;

/// Validated arguments for one `chat_search` call.
pub(crate) struct SearchRequest {
    /// Trimmed query text, truncated to the embedding budget.
    pub query: String,
    /// When set, only rows written by this Telegram author are considered.
    pub author_id: Option<i64>,
    /// Inclusive lower bound in unix seconds.
    pub since: Option<i64>,
    /// Exclusive upper bound in unix seconds.
    pub until: Option<i64>,
    /// Effective page size after clamping to the configured search limit.
    pub limit: usize,
}

/// Parses `chat_search` arguments. `since`/`until` are `YYYY-MM-DD` dates in
/// the display zone; a malformed date is a caller error, never silently dropped.
///
/// # Errors
///
/// Returns an error when `query` is empty, `author_id` is not positive, a date
/// cannot be parsed, or `since` is not earlier than `until`.
pub(crate) fn parse_search_request(args: &Value) -> Result<SearchRequest, String> {
    let raw = args.get("query").and_then(Value::as_str).unwrap_or("");
    let query = truncate_text(raw.trim(), config().memory.embedding_max_chars);
    if query.is_empty() {
        return Err("укажи query".into());
    }
    let author_id = match args.get("author_id").and_then(Value::as_i64) {
        Some(id) if id > 0 => Some(id),
        Some(_) => return Err("author_id должен быть положительным Telegram id".into()),
        None => None,
    };
    let since = parse_optional_date(args, "since")?;
    let until = parse_optional_date(args, "until")?;
    if let (Some(since_value), Some(until_value)) = (since, until)
        && since_value >= until_value
    {
        return Err("since должен быть раньше until".into());
    }
    let max = config().memory.search_limit.max(1);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(max, |value| usize::try_from(value).unwrap_or(max))
        .clamp(1, max);
    Ok(SearchRequest {
        query,
        author_id,
        since,
        until,
        limit,
    })
}

/// Lenient counterpart of the required `query`: a missing or blank key yields
/// `None` instead of failing the whole call.
///
/// # Errors
///
/// Returns an error naming `key` when the value is present but not a valid
/// `YYYY-MM-DD` date.
fn parse_optional_date(args: &Value, key: &str) -> Result<Option<i64>, String> {
    let raw = args.get(key).and_then(Value::as_str).unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(None);
    }
    parse_date_display(raw)
        .map(Some)
        .ok_or_else(|| format!("{key}: ожидается дата YYYY-MM-DD"))
}

/// Validated calendar parts of a `YYYY-MM-DD` date.
fn parse_date_parts(raw: &str) -> Option<(i64, i64, i64)> {
    let mut parts = raw.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1970..=2100).contains(&year) {
        return None;
    }
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

/// UTC midnight bounds of one validated civil date.
fn day_utc_bounds(raw: &str) -> Option<(i64, i64)> {
    let (year, month, day) = parse_date_parts(raw)?;
    let start_days = days_from_civil(year, month, day);
    let end_days = start_days.saturating_add(1);
    let start_utc = start_days.saturating_mul(86_400);
    let end_utc = end_days.saturating_mul(86_400);
    Some((start_utc, end_utc))
}

/// Display-zone bounds using offsets at the start and next UTC midnights.
pub(crate) fn display_day_bounds_with_offsets(
    raw: &str,
    start_offset_secs: i64,
    end_offset_secs: i64,
) -> Option<(i64, i64)> {
    let (start_utc, end_utc) = day_utc_bounds(raw)?;
    Some((
        start_utc.saturating_sub(start_offset_secs),
        end_utc.saturating_sub(end_offset_secs),
    ))
}

/// Display-zone calendar-day bounds at a fixed offset: inclusive start and exclusive next day.
pub(crate) fn display_day_bounds_with(raw: &str, offset_secs: i64) -> Option<(i64, i64)> {
    display_day_bounds_with_offsets(raw, offset_secs, offset_secs)
}

/// Display-zone calendar-day bounds using the configured offset at each UTC midnight.
pub(crate) fn display_day_bounds(raw: &str) -> Option<(i64, i64)> {
    let (start_utc, end_utc) = day_utc_bounds(raw)?;
    let start_offset = time_fmt::offset_seconds_at(start_utc);
    let end_offset = time_fmt::offset_seconds_at(end_utc);
    if start_offset == end_offset {
        display_day_bounds_with(raw, start_offset)
    } else {
        display_day_bounds_with_offsets(raw, start_offset, end_offset)
    }
}

/// Midnight in the display zone of a `YYYY-MM-DD` date as unix seconds.
fn parse_date_display(raw: &str) -> Option<i64> {
    display_day_bounds(raw).map(|(start, _)| start)
}

/// Length of `month`, honouring the Gregorian leap rule for February.
const fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Proleptic Gregorian leap-year test; valid for the years the parser accepts.
const fn is_leap(year: i64) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year.saturating_sub(i64::from(month <= 2));
    let era = adjusted_year.div_euclid(400);
    let yoe = adjusted_year.saturating_sub(era.saturating_mul(400));
    let mp = if month > 2 {
        month.saturating_sub(3)
    } else {
        month.saturating_add(9)
    };
    let doy = (153_i64.saturating_mul(mp).saturating_add(2))
        .div_euclid(5)
        .saturating_add(day)
        .saturating_sub(1);
    let doe = yoe
        .saturating_mul(365)
        .saturating_add(yoe.div_euclid(4))
        .saturating_sub(yoe.div_euclid(100))
        .saturating_add(doy);
    era.saturating_mul(146_097)
        .saturating_add(doe)
        .saturating_sub(719_468)
}

/// Rewards exact query words, then their stems, then author-name hits.
///
/// A bonus applies only when every query word matched; the result never
/// exceeds `1.0`, so callers can compare it against one configured threshold.
pub(crate) fn lexical_score(query_words: &[(&str, &str)], text: &str, author: &str) -> f32 {
    let text_lower = text.to_lowercase();
    let author_lower = author.to_lowercase();
    let matched = query_words
        .iter()
        .filter(|&&(word, stem)| {
            text_lower.contains(word) || text_lower.contains(stem) || author_lower.contains(word)
        })
        .count();
    let bonus = (query_words.len() > 1 && matched == query_words.len()).then_some(0.35);
    let score: f32 = query_words
        .iter()
        .filter_map(|&(word, stem)| {
            let exact_text = text_lower.contains(word);
            let stem_text = !exact_text && text_lower.contains(stem);
            let exact_author = author_lower.contains(word);
            if exact_text {
                Some(0.45)
            } else if stem_text {
                Some(0.30)
            } else if exact_author {
                Some(0.25)
            } else {
                None
            }
        })
        .chain(bonus)
        .sum();
    score.min(1.0)
}

/// Prefix of `word` that survives stemming; words shorter than five characters
/// are returned unchanged so the stem never becomes empty.
pub(crate) fn stem_slice(word: &str) -> &str {
    let count = word.chars().count();
    if count < 5 {
        return word;
    }
    let keep = count.saturating_sub(if count >= 6 { 2 } else { 1 });
    word.char_indices()
        .nth(keep)
        .and_then(|(idx, _)| word.get(..idx))
        .unwrap_or(word)
}

/// Metadata of a stored media blob attached to a matched message.
#[derive(Clone, Debug)]
pub(crate) struct MediaMeta {
    /// Telegram message id used to render the hit back to the reader.
    pub telegram_message_id: i64,
    /// Label used when composing the search snippet.
    pub kind: String,
    /// Content-addressed key into the blob store.
    pub storage_key: String,
    /// Vision description when one was stored, `None` for blank ones.
    pub description: Option<String>,
}

/// Joins the scored message rows with their stored media metadata; rows without
/// media simply do not appear in the map.
pub(crate) async fn lookup_media_meta(
    pool: &SqlitePool,
    chat_id: ChatId,
    hits: &[(f32, i64, i64, String, i64, String)],
) -> HashMap<i64, MediaMeta> {
    if hits.is_empty() {
        return HashMap::new();
    }
    let placeholders = repeat_n("?", hits.len()).collect::<Vec<_>>().join(",");
    let sql = format!(
        "SELECT m.id, c.message_id, c.kind, c.storage_key, COALESCE(b.description, '') \
         FROM chat_messages m \
         JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE m.chat_id = ? AND m.id IN ({placeholders})"
    );
    let mut query =
        sqlx::query_as::<_, (i64, i64, String, String, String)>(sqlx::AssertSqlSafe(sql))
            .bind(chat_id.0);
    for row in hits {
        query = query.bind(row.1);
    }
    query
        .fetch_all(pool)
        .await
        .map(|rows| {
            rows.into_iter()
                .map(|(id, tg_id, kind, storage_key, desc)| {
                    (
                        id,
                        MediaMeta {
                            telegram_message_id: tg_id,
                            kind,
                            storage_key,
                            description: (!desc.trim().is_empty()).then_some(desc),
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}
