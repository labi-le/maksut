//! Canonical SQLite neighbor loading for selector candidates beyond the horizon.

use crate::chat_horizon::CanonicalRow;
use crate::chat_search_selector_policy::{
    self as policy, CandidateBlock, ContextBlock, MAX_CANDIDATES, MAX_FOLLOWING, MAX_PRECEDING,
    PolicyRow,
};
use crate::*;
use std::collections::HashSet;

/// Maximum raw non-replay rows examined in one neighbor direction per candidate.
const NEIGHBOR_SCAN_LIMIT: usize = 64;
/// Raw neighbor rows fetched per adaptive page.
const NEIGHBOR_PAGE_ROWS: usize = 8;
/// Maximum total neighbor rows examined for one selector attempt.
const MAX_NEIGHBOR_SCAN_ROWS: usize = 8192;
/// Maximum total neighbor text bytes examined for one selector attempt.
const MAX_NEIGHBOR_SCAN_BYTES: usize = 2 * 1024 * 1024;
/// Upper bound for one fetched context prefix (201 UTF-8 scalars × 4 bytes).
const MAX_CONTEXT_FETCH_BYTES: usize = 804;

/// Raw SQLite row tuple used for bounded neighbor scans.
type RawNeighborRow = (i64, i64, String, i64, Option<i64>, i64, String, i64, String);

/// Inputs for one canonical neighbor load.
pub(crate) struct NeighborQuery<'query> {
    /// SQLite pool.
    pub pool: &'query SqlitePool,
    /// Current chat id.
    pub chat_id: i64,
    /// Canonical snapshot rows used for candidate validation.
    pub snapshot_rows: &'query [CanonicalRow],
    /// Candidate row ids in union order.
    pub union_ids: &'query [i64],
    /// Triggering Telegram message id excluded from neighbors.
    pub current_message_id: i32,
    /// Replayed SQLite row ids excluded from neighbors.
    pub replay_ids: &'query [i64],
    /// Query cutoff timestamp.
    pub now: i64,
    /// Shared local selector deadline.
    pub deadline: time::Instant,
}

/// Mutable bounded state for one canonical neighbor load.
struct NeighborLoader<'load> {
    /// SQLite pool.
    pool: &'load SqlitePool,
    /// Current chat id.
    chat_id: i64,
    /// Triggering Telegram message id excluded from neighbors.
    current_message_id: i32,
    /// Replayed SQLite row ids excluded from neighbors.
    replay_set: HashSet<i64>,
    /// Query cutoff timestamp.
    now: i64,
    /// Shared local selector deadline.
    deadline: time::Instant,
    /// Total raw rows examined.
    examined_rows: usize,
    /// Total raw text bytes examined.
    examined_bytes: usize,
}

/// Loads frozen candidate blocks with canonical SQLite neighbors.
///
/// # Errors
///
/// Returns a static timeout, database, union, or neighbor-overflow failure.
pub(crate) async fn load_candidates(
    query: &NeighborQuery<'_>,
) -> Result<Vec<CandidateBlock>, &'static str> {
    if query.union_ids.len() > MAX_CANDIDATES {
        return Err("candidate_union_overflow");
    }
    let snapshot: HashMap<i64, &CanonicalRow> = query
        .snapshot_rows
        .iter()
        .map(|row| (row.id, row))
        .collect();
    let replay_set: HashSet<i64> = query.replay_ids.iter().copied().collect();
    let mut candidate_rows = Vec::with_capacity(query.union_ids.len());
    for id in query.union_ids {
        let Some(row) = snapshot.get(id) else {
            return Err("candidate_not_eligible");
        };
        if replay_set.contains(&row.id) {
            return Err("candidate_not_eligible");
        }
        candidate_rows.push(PolicyRow {
            message_id: row.id,
            author: row.author_name.clone(),
            author_id: row.author_id,
            created_at: row.created_at,
            text: row.text.clone(),
        });
    }
    candidate_rows.sort_by_key(|row| row.message_id);
    let mut candidates = policy::build_candidates(&candidate_rows, query.union_ids)?;
    let mut loader = NeighborLoader {
        pool: query.pool,
        chat_id: query.chat_id,
        current_message_id: query.current_message_id,
        replay_set,
        now: query.now,
        deadline: query.deadline,
        examined_rows: 0,
        examined_bytes: 0,
    };
    for candidate in &mut candidates {
        let Ok(index) =
            candidate_rows.binary_search_by_key(&candidate.row_id, |row| row.message_id)
        else {
            return Err("candidate_not_eligible");
        };
        let Some(policy_row) = candidate_rows.get(index) else {
            return Err("candidate_not_eligible");
        };
        candidate.context_previous = loader.load_previous(policy_row).await?;
        candidate.context_following = loader.load_following(policy_row).await?;
    }
    Ok(candidates)
}

impl NeighborLoader<'_> {
    /// Loads chronological previous neighbors for one candidate.
    ///
    /// # Errors
    ///
    /// Returns a static timeout, database, or neighbor-overflow failure.
    async fn load_previous(
        &mut self,
        candidate: &PolicyRow,
    ) -> Result<Vec<ContextBlock>, &'static str> {
        let mut previous = Vec::with_capacity(MAX_PRECEDING);
        let mut pivot = candidate.message_id;
        let mut scanned = 0_usize;
        // The strict id cursor can pass each replayed row at most once per direction.
        while scanned < NEIGHBOR_SCAN_LIMIT && previous.len() < MAX_PRECEDING {
            let page_limit = self.page_limit(NEIGHBOR_SCAN_LIMIT.saturating_sub(scanned))?;
            let rows = self
                .fetch_rows(
                    pivot,
                    "SELECT id, CASE WHEN role = 'assistant' THEN 0 ELSE author_id END, \
                            author_name, created_at, message_id, flags, role, \
                            CASE WHEN trim(text) <> '' THEN 1 ELSE 0 END, substr(text, 1, 201) \
                     FROM chat_messages WHERE chat_id = ? AND id < ? \
                     ORDER BY id DESC LIMIT ?",
                    page_limit,
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            for raw in &rows {
                if self.replay_set.contains(&raw.0) {
                    continue;
                }
                scanned = scanned.saturating_add(1);
                if self.eligible(raw, candidate.created_at, true) {
                    previous.push(policy::context_block(&Self::policy_row(raw)));
                    if previous.len() >= MAX_PRECEDING {
                        break;
                    }
                }
            }
            if rows.len() < page_limit {
                break;
            }
            let Some(last) = rows.last() else {
                break;
            };
            pivot = last.0;
        }
        if previous.len() < MAX_PRECEDING && scanned >= NEIGHBOR_SCAN_LIMIT {
            return Err("selector_neighbor_overflow");
        }
        previous.reverse();
        Ok(previous)
    }

    /// Loads chronological following neighbors for one candidate.
    ///
    /// # Errors
    ///
    /// Returns a static timeout, database, or neighbor-overflow failure.
    async fn load_following(
        &mut self,
        candidate: &PolicyRow,
    ) -> Result<Vec<ContextBlock>, &'static str> {
        let mut following = Vec::with_capacity(MAX_FOLLOWING);
        let mut pivot = candidate.message_id;
        let mut scanned = 0_usize;
        // The strict id cursor can pass each replayed row at most once per direction.
        while scanned < NEIGHBOR_SCAN_LIMIT && following.len() < MAX_FOLLOWING {
            let page_limit = self.page_limit(NEIGHBOR_SCAN_LIMIT.saturating_sub(scanned))?;
            let rows = self
                .fetch_rows(
                    pivot,
                    "SELECT id, CASE WHEN role = 'assistant' THEN 0 ELSE author_id END, \
                            author_name, created_at, message_id, flags, role, \
                            CASE WHEN trim(text) <> '' THEN 1 ELSE 0 END, substr(text, 1, 201) \
                     FROM chat_messages WHERE chat_id = ? AND id > ? \
                     ORDER BY id ASC LIMIT ?",
                    page_limit,
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            for raw in &rows {
                if self.replay_set.contains(&raw.0) {
                    continue;
                }
                scanned = scanned.saturating_add(1);
                if self.eligible(raw, candidate.created_at, false) {
                    following.push(policy::context_block(&Self::policy_row(raw)));
                    if following.len() >= MAX_FOLLOWING {
                        break;
                    }
                }
            }
            if rows.len() < page_limit {
                break;
            }
            let Some(last) = rows.last() else {
                break;
            };
            pivot = last.0;
        }
        if following.len() < MAX_FOLLOWING && scanned >= NEIGHBOR_SCAN_LIMIT {
            return Err("selector_neighbor_overflow");
        }
        Ok(following)
    }

    /// Computes an adaptive page size from remaining row and byte budgets.
    ///
    /// # Errors
    ///
    /// Fails before a page could exceed either aggregate budget.
    fn page_limit(&self, remaining_direction: usize) -> Result<usize, &'static str> {
        let remaining_bytes = MAX_NEIGHBOR_SCAN_BYTES.saturating_sub(self.examined_bytes);
        let byte_page = remaining_bytes
            .checked_div(MAX_CONTEXT_FETCH_BYTES)
            .unwrap_or(0);
        let remaining_rows = MAX_NEIGHBOR_SCAN_ROWS.saturating_sub(self.examined_rows);
        let limit = byte_page
            .min(NEIGHBOR_PAGE_ROWS)
            .min(remaining_direction)
            .min(remaining_rows);
        if limit == 0 {
            return Err("selector_neighbor_overflow");
        }
        Ok(limit)
    }

    /// Fetches one bounded raw neighbor page under the local deadline.
    ///
    /// # Errors
    ///
    /// Returns a static timeout, database, or neighbor-overflow failure.
    async fn fetch_rows(
        &mut self,
        pivot_id: i64,
        sql: &'static str,
        page_limit: usize,
    ) -> Result<Vec<RawNeighborRow>, &'static str> {
        let left = self
            .deadline
            .saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            return Err("selector_timeout");
        }
        let limit = i64::try_from(page_limit).unwrap_or(1);
        let query = sqlx::query_as::<_, RawNeighborRow>(sql)
            .bind(self.chat_id)
            .bind(pivot_id)
            .bind(limit);
        let rows = match time::timeout(left, query.fetch_all(self.pool)).await {
            Ok(Ok(rows)) => rows,
            Ok(Err(_error)) => return Err("context_unavailable"),
            Err(_error) => return Err("selector_timeout"),
        };
        self.examined_rows = self.examined_rows.saturating_add(rows.len());
        if self.examined_rows > MAX_NEIGHBOR_SCAN_ROWS {
            return Err("selector_neighbor_overflow");
        }
        for row in &rows {
            self.examined_bytes = self.examined_bytes.saturating_add(row.8.len());
        }
        if self.examined_bytes > MAX_NEIGHBOR_SCAN_BYTES {
            return Err("selector_neighbor_overflow");
        }
        Ok(rows)
    }

    /// Checks eligibility after the directional scan has skipped replay rows.
    fn eligible(&self, raw: &RawNeighborRow, source_created: i64, previous: bool) -> bool {
        let (_, _, _, created_at, telegram_message_id, flags, role, nonempty, _) = raw;
        if *flags != 0 || *nonempty == 0 || (role != "user" && role != "assistant") {
            return false;
        }
        if *created_at > self.now {
            return false;
        }
        if self.current_message_id != 0_i32
            && *telegram_message_id == Some(i64::from(self.current_message_id))
        {
            return false;
        }
        if previous {
            *created_at <= source_created
        } else {
            *created_at >= source_created
        }
    }

    /// Converts a raw neighbor row into a frozen policy row.
    fn policy_row(raw: &RawNeighborRow) -> PolicyRow {
        PolicyRow {
            message_id: raw.0,
            author: raw.2.clone(),
            author_id: raw.1,
            created_at: raw.3,
            text: raw.8.clone(),
        }
    }
}
