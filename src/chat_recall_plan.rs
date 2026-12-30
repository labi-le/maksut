//! Deterministic query planning and bounded author metadata for proactive recall.

use crate::chat_recall_filter::{is_bot_self_name, is_low_signal_query};
use crate::chat_search_query::display_day_bounds;
use crate::*;
use std::collections::HashSet;

/// Maximum distinct author identities returned for one chat.
const MAX_AUTHOR_IDENTITIES: usize = 2048;
/// Maximum bytes allowed for one selected author name.
const MAX_AUTHOR_NAME_BYTES: usize = 128;
/// Maximum author-name bytes collected before metadata is considered incomplete.
const MAX_METADATA_BYTES: usize = 256 * 1024;
/// Character cap for the embedded recall query.
const MAX_QUERY_CHARS: usize = 1200;

/// One current-chat author identity available to name and handle resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecallAuthor {
    /// Telegram author id.
    pub id: i64,
    /// Username without `@`, when stored in the author name.
    pub handle: Option<String>,
    /// Display name without the handle suffix.
    pub name: String,
}

/// Complete or disabled author metadata for one chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecallAuthorLookup {
    /// Distinct author identities; empty when the scan was truncated.
    pub authors: Vec<RecallAuthor>,
    /// Whether the bounded scan saw the whole current-chat author set.
    pub complete: bool,
}

/// Deterministic retrieval inputs derived from the current prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecallPlan {
    /// Topic text with recognized dates, handles and matched author names removed.
    pub query: String,
    /// Single unambiguous author filter, when one identity matched.
    pub author_id: Option<i64>,
    /// Inclusive display-zone day start in unix seconds.
    pub since: Option<i64>,
    /// Exclusive next display-zone day start in unix seconds.
    pub until: Option<i64>,
}

/// Result of trying to parse a date at one token position.
enum DateMatch {
    /// No date-shaped token begins here.
    None,
    /// A recognized date shape was invalid.
    Malformed {
        /// Number of tokens consumed by the malformed shape.
        span: usize,
    },
    /// One valid calendar date was recognized.
    Valid {
        /// Inclusive start and exclusive end of the recognized day.
        bounds: (i64, i64),
        /// Number of tokens consumed by the date phrase.
        span: usize,
    },
}

/// One bounded lookup row: readiness, author id and the newest two canonical rows.
type LookupRow = (
    i64,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

/// Reads at most 2049 membership rows and two canonical rows per author.
pub(crate) const LOOKUP_AUTHORS_SQL: &str = "\
WITH ready AS ( \
    SELECT ( \
        EXISTS(SELECT 1 FROM memory_meta WHERE key = ? AND value = 'done') \
        OR ( \
            EXISTS(SELECT 1 FROM memory_meta WHERE key = 'chat_authors_backfill:global' AND value = 'done') \
            AND NOT EXISTS(SELECT 1 FROM memory_meta WHERE key = ?) \
        ) \
    ) AS complete \
), \
authors AS ( \
    SELECT a.chat_id, a.author_id \
    FROM chat_authors a \
    WHERE a.chat_id = ? AND (SELECT complete FROM ready) = 1 \
    ORDER BY a.author_id \
    LIMIT 2049 \
) \
SELECT r.complete, \
       a.author_id, \
       newest.id, \
       CASE WHEN length(CAST(newest.author_name AS BLOB)) <= 128 \
            THEN newest.author_name ELSE NULL END, \
       newest.message_id, \
       second.id, \
       CASE WHEN length(CAST(second.author_name AS BLOB)) <= 128 \
            THEN second.author_name ELSE NULL END, \
       second.message_id \
FROM ready r \
LEFT JOIN authors a ON 1 = 1 \
LEFT JOIN chat_messages newest ON newest.id = ( \
    SELECT m.id FROM chat_messages m \
    WHERE m.chat_id = a.chat_id AND m.author_id = a.author_id \
      AND m.role = 'user' AND m.author_id > 0 AND m.flags = 0 \
    ORDER BY m.id DESC LIMIT 1 \
) \
LEFT JOIN chat_messages second ON second.id = ( \
    SELECT m.id FROM chat_messages m \
    WHERE m.chat_id = a.chat_id AND m.author_id = a.author_id \
      AND m.role = 'user' AND m.author_id > 0 AND m.flags = 0 \
    ORDER BY m.id DESC LIMIT 1 OFFSET 1 \
) \
ORDER BY a.author_id";

/// Loads bounded author identities from one chat through `chat_authors`.
///
/// # Errors
///
/// Returns a database error when the metadata lookup fails.
pub(crate) async fn load_recall_authors(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
) -> Result<RecallAuthorLookup, String> {
    let marker_key = format!("chat_authors_backfill:chat:{}", chat_id.0);
    let rows: Vec<LookupRow> = sqlx::query_as(LOOKUP_AUTHORS_SQL)
        .bind(&marker_key)
        .bind(&marker_key)
        .bind(chat_id.0)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("database: {error}"))?;
    let Some(first) = rows.first() else {
        return Ok(incomplete_lookup());
    };
    if first.0 == 0 {
        return Ok(incomplete_lookup());
    }
    let author_rows = rows.iter().filter(|row| row.1.is_some()).count();
    if author_rows > MAX_AUTHOR_IDENTITIES {
        return Ok(incomplete_lookup());
    }
    let current = i64::from(current_message_id);
    let mut metadata_bytes = 0_usize;
    let mut authors = Vec::new();
    for (
        _,
        author_id,
        newest_id,
        newest_name,
        newest_message_id,
        second_id,
        second_name,
        second_message_id,
    ) in rows
    {
        let Some(author_key) = author_id else {
            continue;
        };
        if newest_id.is_none() {
            return Ok(incomplete_lookup());
        }
        let selected_name = if newest_message_id != Some(current) {
            newest_name
        } else if second_id.is_some() {
            if second_message_id == Some(current) {
                return Ok(incomplete_lookup());
            }
            second_name
        } else {
            continue;
        };
        let Some(stored_name) = selected_name else {
            return Ok(incomplete_lookup());
        };
        if stored_name.len() > MAX_AUTHOR_NAME_BYTES {
            return Ok(incomplete_lookup());
        }
        metadata_bytes = metadata_bytes.saturating_add(stored_name.len());
        if metadata_bytes >= MAX_METADATA_BYTES {
            return Ok(incomplete_lookup());
        }
        authors.push(parse_author_identity(author_key, &stored_name));
    }
    Ok(RecallAuthorLookup {
        authors,
        complete: true,
    })
}

/// Builds the recall plan for one prompt, or `None` for a blank prompt or empty extracted query.
pub(crate) fn plan_recall(prompt: &str, lookup: &RecallAuthorLookup) -> Option<RecallPlan> {
    if prompt.trim().is_empty() {
        return None;
    }
    let tokens = tokenize(prompt);
    let mut removed = vec![false; tokens.len()];
    let mut handles = Vec::new();
    for (token, is_removed) in tokens.iter().zip(removed.iter_mut()) {
        if let Some(handle) = handle_of(token) {
            handles.push(handle.to_owned());
            *is_removed = true;
            continue;
        }
        let words = normalized_words(token);
        if !words.is_empty() && words.iter().all(|word| is_bot_self_name(word)) {
            *is_removed = true;
        }
    }
    let (since, until) = extract_dates(&tokens, &mut removed);
    let author_id = if !lookup.complete {
        None
    } else if handles.is_empty() {
        resolve_names(&tokens, &mut removed, &lookup.authors)
    } else {
        resolve_handles(&handles, &lookup.authors)
    };
    let query = truncate_text(&build_query(&tokens, &removed), MAX_QUERY_CHARS);
    if query.trim().is_empty()
        || is_low_signal_query(
            &query,
            author_id.is_some() || !handles.is_empty(),
            since.is_some() || until.is_some(),
        )
    {
        return None;
    }
    Some(RecallPlan {
        query,
        author_id,
        since,
        until,
    })
}

/// Empty incomplete lookup that enables no author filtering.
const fn incomplete_lookup() -> RecallAuthorLookup {
    RecallAuthorLookup {
        authors: Vec::new(),
        complete: false,
    }
}

/// Splits stored `first_name (@username)` metadata without guessing a handle.
fn parse_author_identity(author_id: i64, raw: &str) -> RecallAuthor {
    let trimmed = raw.trim();
    let (name, handle) = trimmed.strip_suffix(')').map_or((trimmed, None), |rest| {
        rest.rsplit_once(" (@")
            .map_or((trimmed, None), |(display, raw_handle)| {
                let handle = raw_handle.trim();
                if handle.is_empty() {
                    (trimmed, None)
                } else {
                    (display.trim(), Some(handle.to_owned()))
                }
            })
    });
    RecallAuthor {
        id: author_id,
        handle,
        name: name.to_owned(),
    }
}

/// Resolves all explicit handles to one author id without name fallback.
fn resolve_handles(handles: &[String], authors: &[RecallAuthor]) -> Option<i64> {
    let mut selected: Option<i64> = None;
    for handle in handles {
        let mut matched_ids = Vec::new();
        for author in authors {
            let Some(candidate) = author.handle.as_deref() else {
                continue;
            };
            if candidate
                .trim_start_matches('@')
                .eq_ignore_ascii_case(handle)
                && !matched_ids.contains(&author.id)
            {
                matched_ids.push(author.id);
            }
        }
        let id = match matched_ids.as_slice() {
            [id] => *id,
            _ => return None,
        };
        if selected.is_some_and(|previous| previous != id) {
            return None;
        }
        selected = Some(id);
    }
    selected
}

/// Matches normalized query words against normalized author names and removes them on success.
fn resolve_names(tokens: &[&str], removed: &mut [bool], authors: &[RecallAuthor]) -> Option<i64> {
    let mut query_words = HashSet::new();
    for (token, is_removed) in tokens.iter().zip(removed.iter()) {
        if *is_removed {
            continue;
        }
        for word in normalized_words(token) {
            let _: bool = query_words.insert(word);
        }
    }
    let mut matched: Vec<(i64, HashSet<String>)> = Vec::new();
    for author in authors {
        let name_words = normalized_words(&author.name);
        if name_words.is_empty() || !name_words.iter().all(|word| query_words.contains(word)) {
            continue;
        }
        if let Some((_, existing)) = matched
            .iter_mut()
            .find(|(matched_id, _)| *matched_id == author.id)
        {
            existing.extend(name_words);
        } else {
            let words: HashSet<String> = name_words.into_iter().collect();
            matched.push((author.id, words));
        }
    }
    let [(matched_id, name_words)] = matched.as_slice() else {
        return None;
    };
    let selected_id = *matched_id;
    for (token, is_removed) in tokens.iter().zip(removed.iter_mut()) {
        if *is_removed {
            continue;
        }
        if normalized_words(token)
            .iter()
            .any(|word| name_words.contains(word.as_str()))
        {
            *is_removed = true;
        }
    }
    Some(selected_id)
}

/// Splits a prompt into bounded word-like tokens for deterministic parsing.
fn tokenize(prompt: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = None;
    for (index, character) in prompt.char_indices() {
        if is_token_char(character) {
            if start.is_none() {
                start = Some(index);
            }
        } else {
            let Some(begin) = start.take() else {
                continue;
            };
            if let Some(raw) = prompt.get(begin..index) {
                push_trimmed(&mut tokens, raw);
            }
        }
    }
    if let Some(begin) = start
        && let Some(raw) = prompt.get(begin..)
    {
        push_trimmed(&mut tokens, raw);
    }
    tokens
}

/// Characters that stay inside one token; sentence punctuation splits tokens.
fn is_token_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '@' | '_' | '-' | '.')
}

/// Trims boundary punctuation and drops empty token slices.
fn push_trimmed<'prompt>(tokens: &mut Vec<&'prompt str>, raw: &'prompt str) {
    let trimmed = raw.trim_matches(|character: char| character == '.' || character == '-');
    if !trimmed.is_empty() {
        tokens.push(trimmed);
    }
}

/// Returns the handle part of an explicit `@username` token.
fn handle_of(token: &str) -> Option<&str> {
    let rest = token.strip_prefix('@')?;
    if rest.is_empty()
        || !rest
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return None;
    }
    Some(rest)
}

/// Extracts valid date bounds and marks recognized valid date spans for removal.
fn extract_dates(tokens: &[&str], removed: &mut [bool]) -> (Option<i64>, Option<i64>) {
    let mut bounds = Vec::new();
    let mut malformed = false;
    let mut index = 0_usize;
    while let Some(token) = tokens.get(index) {
        match date_at(tokens, index, token) {
            DateMatch::None => {
                index = index.saturating_add(1);
            }
            DateMatch::Malformed { span } => {
                malformed = true;
                index = index.saturating_add(span);
            }
            DateMatch::Valid {
                bounds: found,
                span,
            } => {
                if !bounds.contains(&found) {
                    bounds.push(found);
                }
                for offset in 0..span {
                    if let Some(flag) = removed.get_mut(index.saturating_add(offset)) {
                        *flag = true;
                    }
                }
                index = index.saturating_add(span);
            }
        }
    }
    if malformed {
        return (None, None);
    }
    match bounds.as_slice() {
        [(since, until)] => (Some(*since), Some(*until)),
        _ => (None, None),
    }
}

/// Recognizes one explicit date shape at a token index.
fn date_at(tokens: &[&str], index: usize, token: &str) -> DateMatch {
    if let Some(raw) = iso_shape(token) {
        return valid_or_malformed(&raw, 1);
    }
    if let Some(raw) = dotted_shape(token) {
        return valid_or_malformed(&raw, 1);
    }
    let day_token = tokens.get(index);
    let month_token = tokens.get(index.saturating_add(1));
    let year_token = tokens.get(index.saturating_add(2));
    if let (Some(day), Some(month), Some(year)) = (day_token, month_token, year_token)
        && ascii_number(day)
        && day.len() <= 2
        && let Some(month_number) = russian_month(month)
        && year.len() == 4
        && ascii_number(year)
    {
        let raw = format!("{year}-{month_number:02}-{day}");
        return valid_or_malformed(&raw, 3);
    }
    DateMatch::None
}

/// Converts one candidate date string into bounds or a malformed marker.
fn valid_or_malformed(raw: &str, span: usize) -> DateMatch {
    display_day_bounds(raw).map_or(DateMatch::Malformed { span }, |bounds| DateMatch::Valid {
        bounds,
        span,
    })
}

/// Returns an ISO-shaped date token for validation.
fn iso_shape(raw: &str) -> Option<String> {
    let mut parts = raw.split('-');
    let year = parts.next()?;
    let month = parts.next()?;
    let day = parts.next()?;
    if parts.next().is_some()
        || year.len() != 4
        || !ascii_number(year)
        || !ascii_number(month)
        || !ascii_number(day)
    {
        return None;
    }
    Some(raw.to_owned())
}

/// Converts a dotted `DD.MM.YYYY` token into an ISO date for validation.
fn dotted_shape(raw: &str) -> Option<String> {
    let mut parts = raw.split('.');
    let day = parts.next()?;
    let month = parts.next()?;
    let year = parts.next()?;
    if parts.next().is_some()
        || year.len() != 4
        || !ascii_number(year)
        || day.is_empty()
        || day.len() > 2
        || !ascii_number(day)
        || month.is_empty()
        || month.len() > 2
        || !ascii_number(month)
    {
        return None;
    }
    Some(format!("{year}-{month}-{day}"))
}

/// Whether a token is a non-empty ASCII digit run.
fn ascii_number(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_digit())
}

/// Maps Russian month names and abbreviations to month numbers.
fn russian_month(token: &str) -> Option<u32> {
    let lowered = token.to_lowercase();
    match lowered.as_str() {
        "января" | "январь" | "янв" => Some(1),
        "февраля" | "февраль" | "фев" => Some(2),
        "марта" | "март" | "мар" => Some(3),
        "апреля" | "апрель" | "апр" => Some(4),
        "мая" | "май" => Some(5),
        "июня" | "июнь" | "июн" => Some(6),
        "июля" | "июль" | "июл" => Some(7),
        "августа" | "август" | "авг" => Some(8),
        "сентября" | "сентябрь" | "сен" | "сент" => Some(9),
        "октября" | "октябрь" | "окт" => Some(10),
        "ноября" | "ноябрь" | "ноя" => Some(11),
        "декабря" | "декабрь" | "дек" => Some(12),
        _ => None,
    }
}

/// Normalizes text into lowercase alphanumeric words.
fn normalized_words(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Rebuilds the topic query from tokens that remain after removals.
fn build_query(tokens: &[&str], removed: &[bool]) -> String {
    let mut query = String::new();
    for (token, is_removed) in tokens.iter().zip(removed.iter()) {
        if *is_removed || !token.chars().any(char::is_alphanumeric) {
            continue;
        }
        if !query.is_empty() {
            query.push(' ');
        }
        query.push_str(token);
    }
    query
}
