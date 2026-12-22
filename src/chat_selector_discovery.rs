//! Fair bounded selector chat discovery across urgent, clean-tail, and missing states.

use crate::chat_selector_ownership as ownership;
use crate::*;
use std::sync::{LazyLock, Mutex};

/// Chats started in one background tick.
pub(crate) const MAX_CHATS_PER_TICK: usize = 4;
/// Candidates fetched per source page to overcome owned chats.
const DISCOVERY_CANDIDATES: usize = ownership::OWNERSHIP_CAPACITY + MAX_CHATS_PER_TICK;
/// Number of discovery sources rotated each tick.
const SOURCE_COUNT: usize = 3;

/// Bounded clean-state page with a keyset cursor, forced onto its partial index.
pub(crate) const CLEAN_PAGE_CURSOR_SQL: &str = "SELECT chat_id, snapshot_max_id FROM chat_selector_state \
     INDEXED BY chat_selector_state_clean \
     WHERE dirty = 0 AND snapshot_ready = 1 AND chat_id > ? \
     ORDER BY chat_id LIMIT ?";
/// Initial bounded clean-state page, forced onto its partial index.
pub(crate) const CLEAN_PAGE_START_SQL: &str = "SELECT chat_id, snapshot_max_id FROM chat_selector_state \
     INDEXED BY chat_selector_state_clean \
     WHERE dirty = 0 AND snapshot_ready = 1 \
     ORDER BY chat_id LIMIT ?";
/// Bounded distinct-chat seek with a cursor over eligible-message chats.
pub(crate) const MISSING_PAGE_CURSOR_SQL: &str = "WITH RECURSIVE chats(chat_id, n) AS ( \
       SELECT (SELECT min(chat_id) FROM chat_messages \
               INDEXED BY chat_messages_selector_eligible \
               WHERE flags = 0 AND trim(text) <> '' \
                 AND role IN ('user', 'assistant') AND chat_id > ?), 1 \
       UNION ALL \
       SELECT (SELECT min(chat_id) FROM chat_messages \
               INDEXED BY chat_messages_selector_eligible \
               WHERE flags = 0 AND trim(text) <> '' \
                 AND role IN ('user', 'assistant') AND chat_id > chats.chat_id), \
              chats.n + 1 \
       FROM chats WHERE chats.chat_id IS NOT NULL AND chats.n < ? \
     ) \
     SELECT g.chat_id, CASE WHEN s.chat_id IS NULL THEN 0 ELSE 1 END \
     FROM chats g LEFT JOIN chat_selector_state s ON s.chat_id = g.chat_id \
     WHERE g.chat_id IS NOT NULL";
/// Initial bounded distinct-chat seek over eligible-message chats.
pub(crate) const MISSING_PAGE_START_SQL: &str = "WITH RECURSIVE chats(chat_id, n) AS ( \
       SELECT (SELECT min(chat_id) FROM chat_messages \
               INDEXED BY chat_messages_selector_eligible \
               WHERE flags = 0 AND trim(text) <> '' \
                 AND role IN ('user', 'assistant')), 1 \
       UNION ALL \
       SELECT (SELECT min(chat_id) FROM chat_messages \
               INDEXED BY chat_messages_selector_eligible \
               WHERE flags = 0 AND trim(text) <> '' \
                 AND role IN ('user', 'assistant') AND chat_id > chats.chat_id), \
              chats.n + 1 \
       FROM chats WHERE chats.chat_id IS NOT NULL AND chats.n < ? \
     ) \
     SELECT g.chat_id, CASE WHEN s.chat_id IS NULL THEN 0 ELSE 1 END \
     FROM chats g LEFT JOIN chat_selector_state s ON s.chat_id = g.chat_id \
     WHERE g.chat_id IS NOT NULL";

/// One discovery source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// Dirty or unpublished selector states.
    Urgent,
    /// Clean published states whose tail may have new eligible messages.
    Clean,
    /// Eligible message chats with no selector state.
    Missing,
}

impl Source {
    /// Rotated source order starting with this source.
    const fn order(self) -> [Self; SOURCE_COUNT] {
        match self {
            Self::Urgent => [Self::Urgent, Self::Clean, Self::Missing],
            Self::Clean => [Self::Clean, Self::Missing, Self::Urgent],
            Self::Missing => [Self::Missing, Self::Urgent, Self::Clean],
        }
    }

    /// Next value for the rotating source counter.
    const fn next_index(self) -> usize {
        match self {
            Self::Urgent => 1,
            Self::Clean => 2,
            Self::Missing => 0,
        }
    }
}

/// Per-source rotating keyset cursors and next starting source.
#[derive(Clone, Copy, Debug, Default)]
struct DiscoveryCursors {
    /// Last examined urgent chat id, or no lower bound when absent.
    urgent: Option<i64>,
    /// Last examined clean chat id, or no lower bound when absent.
    clean: Option<i64>,
    /// Last examined eligible-message chat id, or no lower bound when absent.
    missing: Option<i64>,
    /// Next source to query first for fairness.
    next_source: usize,
}

/// Process-local fair discovery cursor state.
static DISCOVERY: LazyLock<Mutex<DiscoveryCursors>> =
    LazyLock::new(|| Mutex::new(DiscoveryCursors::default()));

/// One bounded discovery row.
struct DiscoveryRow {
    /// Chat id.
    chat_id: i64,
    /// Published snapshot max id for clean states.
    snapshot_max_id: Option<i64>,
    /// Whether a selector state row already exists.
    has_state: bool,
}

/// One loaded source page with keyset progress.
struct SourcePage {
    /// Source represented by this page.
    source: Source,
    /// Bounded rows fetched for this tick.
    rows: Vec<DiscoveryRow>,
    /// Next row index to examine.
    position: usize,
    /// Cursor updated as rows are examined.
    cursor: Option<i64>,
    /// Whether no further selectable rows remain on this page.
    exhausted: bool,
}

/// Reads one source cursor.
const fn cursor_for(cursors: &DiscoveryCursors, source: Source) -> Option<i64> {
    match source {
        Source::Urgent => cursors.urgent,
        Source::Clean => cursors.clean,
        Source::Missing => cursors.missing,
    }
}

/// Stores one source cursor.
const fn set_cursor(cursors: &mut DiscoveryCursors, source: Source, cursor: Option<i64>) {
    match source {
        Source::Urgent => cursors.urgent = cursor,
        Source::Clean => cursors.clean = cursor,
        Source::Missing => cursors.missing = cursor,
    }
}

/// Selects bounded chats from all three rotating discovery sources.
///
/// # Errors
///
/// Returns a database failure string.
pub(crate) async fn chats_needing_index(pool: &SqlitePool) -> Result<Vec<i64>, String> {
    let (cursors, order) = match DISCOVERY.lock() {
        Ok(mut state) => {
            let start = match state.next_source {
                1 => Source::Clean,
                2 => Source::Missing,
                _ => Source::Urgent,
            };
            state.next_source = start.next_index();
            let snapshot = *state;
            drop(state);
            (snapshot, start.order())
        }
        Err(_error) => (
            DiscoveryCursors::default(),
            [Source::Urgent, Source::Clean, Source::Missing],
        ),
    };
    let mut pages: Vec<SourcePage> = Vec::with_capacity(SOURCE_COUNT);
    for source in order {
        let start = cursor_for(&cursors, source);
        let mut rows = load_page(pool, source, start).await?;
        let mut cursor = start;
        if rows.is_empty() && start.is_some() {
            cursor = None;
            rows = load_page(pool, source, None).await?;
        }
        pages.push(SourcePage {
            source,
            rows,
            position: 0,
            cursor,
            exhausted: false,
        });
    }
    let mut selected = Vec::with_capacity(MAX_CHATS_PER_TICK);
    loop {
        let mut progress = false;
        for page in &mut pages {
            if selected.len() >= MAX_CHATS_PER_TICK {
                break;
            }
            if page.exhausted {
                continue;
            }
            match next_candidate(pool, page, &selected).await? {
                Some(chat_id) => {
                    selected.push(chat_id);
                    progress = true;
                }
                None => page.exhausted = true,
            }
        }
        if selected.len() >= MAX_CHATS_PER_TICK || !progress {
            break;
        }
    }
    if let Ok(mut state) = DISCOVERY.lock() {
        for page in &pages {
            set_cursor(&mut state, page.source, page.cursor);
        }
    }
    Ok(selected)
}

/// Returns the next eligible unowned chat from one page.
///
/// # Errors
///
/// Returns a database failure string from tail checks.
async fn next_candidate(
    pool: &SqlitePool,
    page: &mut SourcePage,
    selected: &[i64],
) -> Result<Option<i64>, String> {
    while let Some(row) = page.rows.get(page.position) {
        page.position = page.position.saturating_add(1);
        page.cursor = Some(row.chat_id);
        if ownership::is_owned(row.chat_id) || selected.contains(&row.chat_id) {
            continue;
        }
        let needs = match page.source {
            Source::Urgent => true,
            Source::Clean => tail_needs_index(pool, row.chat_id, row.snapshot_max_id).await?,
            Source::Missing => !row.has_state,
        };
        if needs {
            return Ok(Some(row.chat_id));
        }
    }
    Ok(None)
}

/// Loads one bounded keyset page for a single source.
///
/// # Errors
///
/// Returns a database failure string.
async fn load_page(
    pool: &SqlitePool,
    source: Source,
    after: Option<i64>,
) -> Result<Vec<DiscoveryRow>, String> {
    match source {
        Source::Urgent => load_urgent_page(pool, after).await,
        Source::Clean => load_clean_page(pool, after).await,
        Source::Missing => load_missing_page(pool, after).await,
    }
}

/// Loads one bounded urgent-state page.
///
/// # Errors
///
/// Returns a database failure string.
async fn load_urgent_page(
    pool: &SqlitePool,
    after: Option<i64>,
) -> Result<Vec<DiscoveryRow>, String> {
    let limit = page_limit();
    let ids: Vec<i64> = if let Some(lower_bound) = after {
        sqlx::query_scalar(
            "SELECT chat_id FROM chat_selector_state \
             WHERE (dirty = 1 OR snapshot_ready = 0) AND chat_id > ? \
             ORDER BY chat_id LIMIT ?",
        )
        .bind(lower_bound)
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|error| db_reason(&error))?
    } else {
        sqlx::query_scalar(
            "SELECT chat_id FROM chat_selector_state \
             WHERE dirty = 1 OR snapshot_ready = 0 \
             ORDER BY chat_id LIMIT ?",
        )
        .bind(limit)
        .fetch_all(pool)
        .await
        .map_err(|error| db_reason(&error))?
    };
    Ok(ids
        .into_iter()
        .map(|chat_id| DiscoveryRow {
            chat_id,
            snapshot_max_id: None,
            has_state: true,
        })
        .collect())
}

/// Loads one bounded clean-state page.
///
/// # Errors
///
/// Returns a database failure string.
async fn load_clean_page(
    pool: &SqlitePool,
    after: Option<i64>,
) -> Result<Vec<DiscoveryRow>, String> {
    let limit = page_limit();
    let rows: Vec<(i64, Option<i64>)> = if let Some(lower_bound) = after {
        sqlx::query_as(CLEAN_PAGE_CURSOR_SQL)
            .bind(lower_bound)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(|error| db_reason(&error))?
    } else {
        sqlx::query_as(CLEAN_PAGE_START_SQL)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(|error| db_reason(&error))?
    };
    Ok(rows
        .into_iter()
        .map(|(chat_id, snapshot_max_id)| DiscoveryRow {
            chat_id,
            snapshot_max_id,
            has_state: true,
        })
        .collect())
}

/// Loads one bounded eligible-message page for missing states.
///
/// # Errors
///
/// Returns a database failure string.
async fn load_missing_page(
    pool: &SqlitePool,
    after: Option<i64>,
) -> Result<Vec<DiscoveryRow>, String> {
    let limit = page_limit();
    let rows: Vec<(i64, i64)> = if let Some(lower_bound) = after {
        sqlx::query_as(MISSING_PAGE_CURSOR_SQL)
            .bind(lower_bound)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(|error| db_reason(&error))?
    } else {
        sqlx::query_as(MISSING_PAGE_START_SQL)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(|error| db_reason(&error))?
    };
    Ok(rows
        .into_iter()
        .map(|(chat_id, has_state)| DiscoveryRow {
            chat_id,
            snapshot_max_id: None,
            has_state: has_state != 0,
        })
        .collect())
}

/// Converts the discovery candidate constant to a SQL limit.
fn page_limit() -> i64 {
    i64::try_from(DISCOVERY_CANDIDATES).unwrap_or(68)
}

/// Checks whether one chat has an eligible message past its published tail.
///
/// # Errors
///
/// Returns a database failure string.
async fn tail_needs_index(
    pool: &SqlitePool,
    chat_id: i64,
    snapshot_max_id: Option<i64>,
) -> Result<bool, String> {
    let row: Option<i64> = if let Some(max_id) = snapshot_max_id {
        sqlx::query_scalar(
            "SELECT 1 FROM chat_messages \
             WHERE chat_id = ? AND id > ? AND flags = 0 AND trim(text) <> '' \
               AND role IN ('user', 'assistant') LIMIT 1",
        )
        .bind(chat_id)
        .bind(max_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| db_reason(&error))?
    } else {
        sqlx::query_scalar(
            "SELECT 1 FROM chat_messages \
             WHERE chat_id = ? AND flags = 0 AND trim(text) <> '' \
               AND role IN ('user', 'assistant') LIMIT 1",
        )
        .bind(chat_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| db_reason(&error))?
    };
    Ok(row.is_some())
}

/// Formats a database failure string.
fn db_reason(error: &sqlx::Error) -> String {
    format!("database: {error}")
}
