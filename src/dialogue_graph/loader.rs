//! Seed, forward, and reverse loading for dialogue graph traversal.

use super::{
    Entry, FORWARD_RAW_CAP, Graph, Loader, MAX_ADDED_NODES, MAX_HOPS, MAX_KEYS_PER_QUERY,
    MAX_RAW_ROWS, MAX_REVERSE_EXAMINED, MAX_REVERSE_PER_SEED, MAX_SEEDS, Node, REVERSE_RAW_CAP,
    RawRow, Request, check_deadline, links, sql,
};
use crate::reply_target::TopicKey;
use crate::*;
use core::cmp::Reverse;
use std::collections::HashSet;

/// Loads one graph from a connection inside its read snapshot.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn load_in_transaction(
    conn: &mut sqlx::SqliteConnection,
    request: &Request<'_>,
) -> Result<Graph, &'static str> {
    let mut loader = Loader {
        conn,
        request,
        entries: Vec::new(),
        index_by_id: HashMap::new(),
        seed_indices: Vec::new(),
        key_unique: HashMap::new(),
        raw_used: 0,
        added: 0,
    };
    loader.load_seeds().await?;
    check_deadline(request.deadline)?;
    loader.expand().await?;
    check_deadline(request.deadline)?;
    loader.reverse().await?;
    check_deadline(request.deadline)?;
    links::resolve_links(&mut loader).await?;
    check_deadline(request.deadline)?;
    Ok(loader.into_graph())
}

impl Loader<'_, '_, '_> {
    /// Applies row visibility and request bounds.
    fn eligible(&self, row: &RawRow) -> bool {
        if row.text_ok == 0 || row.flags != 0 {
            return false;
        }
        if row.role != "user" && row.role != "assistant" {
            return false;
        }
        let topic_matches = match self.request.topic {
            TopicKey::NonForum => row.thread_id.is_none(),
            TopicKey::Forum(id) => row.thread_id == Some(i64::from(id)),
            TopicKey::Unverifiable => false,
        };
        if !topic_matches || row.created_at > self.request.cutoff {
            return false;
        }
        if self
            .request
            .max_row_id
            .is_some_and(|max_id| row.id > max_id)
        {
            return false;
        }
        if self.request.current_message_id != 0_i32
            && row.message_id == Some(i64::from(self.request.current_message_id))
        {
            return false;
        }
        if let Some(visible) = self.request.visible
            && !visible(row.id, row.author_id, &row.role, row.created_at)
        {
            return false;
        }
        true
    }

    /// Appends one row and indexes its canonical id.
    fn push(&mut self, row: RawRow) -> usize {
        let index = self.entries.len();
        let _: Option<usize> = self.index_by_id.insert(row.id, index);
        self.entries.push(Entry::new(row));
        index
    }

    /// Loads and filters at most [`MAX_SEEDS`] requested seed rows.
    ///
    /// # Errors
    ///
    /// Returns a static timeout or storage reason.
    async fn load_seeds(&mut self) -> Result<(), &'static str> {
        let mut ids: Vec<i64> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        for id in self.request.seeds.iter().copied() {
            if id <= 0 {
                continue;
            }
            if self.request.max_row_id.is_some_and(|max_id| id > max_id) {
                continue;
            }
            if !seen.insert(id) {
                continue;
            }
            if ids.len() >= MAX_SEEDS {
                break;
            }
            ids.push(id);
        }
        if ids.is_empty() {
            return Ok(());
        }
        let rows =
            sql::fetch_seed_rows(&mut *self.conn, self.request.chat_id.0, &ids, self.request)
                .await?;
        self.raw_used = self.raw_used.saturating_add(rows.len());
        let mut by_id: HashMap<i64, RawRow> = rows.into_iter().map(|row| (row.id, row)).collect();
        for id in ids {
            let Some(row) = by_id.remove(&id) else {
                continue;
            };
            if !self.eligible(&row) {
                continue;
            }
            let index = self.push(row);
            self.seed_indices.push(index);
        }
        Ok(())
    }

    /// Expands unique parent labels up to the hop and raw caps.
    ///
    /// # Errors
    ///
    /// Returns a static timeout or storage reason.
    async fn expand(&mut self) -> Result<(), &'static str> {
        if !self.request.expand {
            return Ok(());
        }
        let mut frontier = self.seed_indices.clone();
        for _ in 0..MAX_HOPS {
            check_deadline(self.request.deadline)?;
            if frontier.is_empty() || self.added >= MAX_ADDED_NODES {
                break;
            }
            let capacity = FORWARD_RAW_CAP
                .min(MAX_RAW_ROWS)
                .saturating_sub(self.raw_used);
            let max_keys = capacity.checked_div(2).unwrap_or(0).min(MAX_KEYS_PER_QUERY);
            if max_keys == 0 {
                break;
            }
            let keys = self.candidate_parent_keys(&frontier, max_keys);
            if keys.is_empty() {
                break;
            }
            let rows = sql::fetch_rows_by_keys(
                &mut *self.conn,
                self.request.chat_id.0,
                &keys,
                self.request,
            )
            .await?;
            self.raw_used = self.raw_used.saturating_add(rows.len());
            let mut grouped: HashMap<i64, Vec<RawRow>> = HashMap::new();
            for row in rows {
                if let Some(key) = row.message_id {
                    grouped.entry(key).or_default().push(row);
                }
            }
            let mut next_frontier: Vec<usize> = Vec::new();
            for key in &keys {
                let mut list = grouped.remove(key).unwrap_or_default();
                if list.len() != 1 {
                    let _: Option<Option<i64>> = self.key_unique.insert(*key, None);
                    continue;
                }
                let Some(row) = list.pop() else {
                    let _: Option<Option<i64>> = self.key_unique.insert(*key, None);
                    continue;
                };
                let _: Option<Option<i64>> = self.key_unique.insert(*key, Some(row.id));
                if !self.eligible(&row) || self.index_by_id.contains_key(&row.id) {
                    continue;
                }
                if self.added >= MAX_ADDED_NODES {
                    continue;
                }
                let index = self.push(row);
                self.added = self.added.saturating_add(1);
                next_frontier.push(index);
            }
            frontier = next_frontier;
        }
        Ok(())
    }

    /// Collects uncached parent keys from the frontier.
    fn candidate_parent_keys(&self, frontier: &[usize], max_keys: usize) -> Vec<i64> {
        let mut keys: Vec<i64> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        for index in frontier {
            let Some(entry) = self.entries.get(*index) else {
                continue;
            };
            for raw_key in [entry.row.reply_to, entry.row.trigger] {
                if keys.len() >= max_keys {
                    break;
                }
                let Some(key) = raw_key else {
                    continue;
                };
                if key <= 0
                    || entry.row.message_id == Some(key)
                    || self.key_unique.contains_key(&key)
                {
                    continue;
                }
                if self.request.current_message_id != 0_i32
                    && key == i64::from(self.request.current_message_id)
                {
                    continue;
                }
                if seen.insert(key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    /// Adds bounded reverse replies for uniquely identified seeds.
    ///
    /// # Errors
    ///
    /// Returns a static timeout or storage reason.
    async fn reverse(&mut self) -> Result<(), &'static str> {
        if !self.request.reverse || self.seed_indices.is_empty() || self.added >= MAX_ADDED_NODES {
            return Ok(());
        }
        let valid_keys = self.reverse_source_keys().await?;
        if valid_keys.is_empty() {
            return Ok(());
        }
        let mut offset = 0_usize;
        while offset < valid_keys.len() {
            check_deadline(self.request.deadline)?;
            if self.added >= MAX_ADDED_NODES {
                break;
            }
            let capacity = REVERSE_RAW_CAP
                .min(MAX_RAW_ROWS)
                .saturating_sub(self.raw_used);
            if capacity == 0 {
                break;
            }
            let per_seed = MAX_REVERSE_EXAMINED.min(capacity);
            let max_keys = capacity
                .checked_div(per_seed)
                .unwrap_or(0)
                .min(MAX_KEYS_PER_QUERY);
            if max_keys == 0 {
                break;
            }
            let end = offset.saturating_add(max_keys).min(valid_keys.len());
            let Some(keys) = valid_keys.get(offset..end) else {
                break;
            };
            offset = end;
            let rows = sql::fetch_reverse_rows(
                &mut *self.conn,
                self.request.chat_id.0,
                keys,
                per_seed,
                self.request,
            )
            .await?;
            self.raw_used = self.raw_used.saturating_add(rows.len());
            self.add_reverse_rows(keys, rows);
        }
        Ok(())
    }

    /// Resolves unique reverse seed keys after identity checks.
    ///
    /// # Errors
    ///
    /// Returns a static timeout or storage reason.
    async fn reverse_source_keys(&mut self) -> Result<Vec<i64>, &'static str> {
        let mut seed_sources: Vec<(i64, i64)> = Vec::new();
        let mut seen_keys: HashSet<i64> = HashSet::new();
        for index in &self.seed_indices {
            let Some(seed) = self.entries.get(*index) else {
                continue;
            };
            let Some(seed_key) = seed.row.message_id else {
                continue;
            };
            if seed_key > 0 && seen_keys.insert(seed_key) {
                seed_sources.push((seed_key, seed.row.id));
            }
        }
        let mut uncached: Vec<i64> = Vec::new();
        for (seed_key, _) in &seed_sources {
            if !self.key_unique.contains_key(seed_key) {
                uncached.push(*seed_key);
            }
        }
        links::ensure_identities(self, &uncached, REVERSE_RAW_CAP).await?;
        let mut valid_keys: Vec<i64> = Vec::new();
        for (seed_key, seed_id) in &seed_sources {
            if self.key_unique.get(seed_key).copied().flatten() == Some(*seed_id) {
                valid_keys.push(*seed_key);
            }
        }
        Ok(valid_keys)
    }

    /// Adds up to two newest eligible replies per queried seed key.
    fn add_reverse_rows(&mut self, keys: &[i64], rows: Vec<RawRow>) {
        let mut grouped: HashMap<i64, Vec<RawRow>> = HashMap::new();
        for row in rows {
            let Some(parent_key) = row.reply_to else {
                continue;
            };
            grouped.entry(parent_key).or_default().push(row);
        }
        for seed_key in keys {
            if self.added >= MAX_ADDED_NODES {
                break;
            }
            let Some(mut list) = grouped.remove(seed_key) else {
                continue;
            };
            list.sort_unstable_by_key(|row| Reverse(row.id));
            let mut selected = 0_usize;
            for row in list {
                if self.added >= MAX_ADDED_NODES || selected >= MAX_REVERSE_PER_SEED {
                    break;
                }
                if !self.eligible(&row) || self.index_by_id.contains_key(&row.id) {
                    continue;
                }
                if row.message_id == Some(*seed_key) {
                    continue;
                }
                let _: usize = self.push(row);
                self.added = self.added.saturating_add(1);
                selected = selected.saturating_add(1);
            }
        }
    }

    /// Converts entries into the public graph view.
    fn into_graph(self) -> Graph {
        let nodes = self
            .entries
            .into_iter()
            .map(|entry| {
                let row = entry.row;
                Node {
                    id: row.id,
                    author_id: row.author_id,
                    author_name: row.author_name,
                    text: row.text,
                    role: row.role,
                    created_at: row.created_at,
                    reply_to: entry.reply_to,
                    trigger: entry.trigger,
                }
            })
            .collect();
        Graph { nodes }
    }
}
