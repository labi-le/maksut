//! Identity resolution and cycle-safe link materialization.

use super::{Entry, Loader, MAX_KEYS_PER_QUERY, MAX_RAW_ROWS, Request, check_deadline, sql};
use crate::*;
use std::collections::HashSet;

/// Resolves unique Telegram-key owners within the raw budget.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn ensure_identities(
    loader: &mut Loader<'_, '_, '_>,
    keys: &[i64],
    raw_cap: usize,
) -> Result<(), &'static str> {
    let mut pending: Vec<i64> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for key in keys.iter().copied() {
        if key > 0 && !loader.key_unique.contains_key(&key) && seen.insert(key) {
            pending.push(key);
        }
    }
    while !pending.is_empty() {
        check_deadline(loader.request.deadline)?;
        let capacity = raw_cap.min(MAX_RAW_ROWS).saturating_sub(loader.raw_used);
        let max_keys = capacity.checked_div(2).unwrap_or(0).min(MAX_KEYS_PER_QUERY);
        if max_keys == 0 {
            break;
        }
        let batch_len = max_keys.min(pending.len());
        let batch: Vec<i64> = pending.iter().copied().take(batch_len).collect();
        pending = pending.split_off(batch_len);
        let rows = sql::fetch_key_identities(
            &mut *loader.conn,
            loader.request.chat_id.0,
            &batch,
            loader.request.deadline,
        )
        .await?;
        loader.raw_used = loader.raw_used.saturating_add(rows.len());
        let mut grouped: HashMap<i64, Vec<i64>> = HashMap::new();
        for (stored_key, id) in rows {
            if let Some(key_id) = stored_key {
                grouped.entry(key_id).or_default().push(id);
            }
        }
        for key in &batch {
            let unique = grouped
                .get(key)
                .filter(|ids| ids.len() == 1)
                .and_then(|ids| ids.first().copied());
            let _: Option<Option<i64>> = loader.key_unique.insert(*key, unique);
        }
    }
    Ok(())
}

/// Resolves stored labels to included rows without cycles.
///
/// # Errors
///
/// Returns a static timeout or storage reason.
pub(super) async fn resolve_links(loader: &mut Loader<'_, '_, '_>) -> Result<(), &'static str> {
    let mut included_keys: HashSet<i64> = HashSet::new();
    for entry in &loader.entries {
        if let Some(key) = entry.row.message_id
            && key > 0
        {
            let _: bool = included_keys.insert(key);
        }
    }
    let mut candidates: Vec<i64> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for entry in &loader.entries {
        for raw_key in [entry.row.reply_to, entry.row.trigger] {
            let Some(key) = raw_key else {
                continue;
            };
            if key <= 0
                || entry.row.message_id == Some(key)
                || !included_keys.contains(&key)
                || loader.key_unique.contains_key(&key)
            {
                continue;
            }
            if loader.request.current_message_id != 0_i32
                && key == i64::from(loader.request.current_message_id)
            {
                continue;
            }
            if seen.insert(key) {
                candidates.push(key);
            }
        }
    }
    ensure_identities(loader, &candidates, MAX_RAW_ROWS).await?;
    for index in 0..loader.entries.len() {
        check_deadline(loader.request.deadline)?;
        let Some(entry) = loader.entries.get(index) else {
            continue;
        };
        let raw_reply = entry.row.reply_to;
        let raw_trigger = entry.row.trigger;
        let reply_target = link_target(
            raw_reply,
            index,
            loader.request,
            &loader.key_unique,
            &loader.index_by_id,
            &loader.entries,
        );
        let accepted_reply = reply_target.filter(|target_id| {
            loader.index_by_id.get(target_id).is_some_and(|parent| {
                !reaches(&loader.entries, &loader.index_by_id, *parent, index)
            })
        });
        if let Some(target_entry) = loader.entries.get_mut(index) {
            target_entry.reply_to = accepted_reply;
        }
        let trigger_target = link_target(
            raw_trigger,
            index,
            loader.request,
            &loader.key_unique,
            &loader.index_by_id,
            &loader.entries,
        );
        let accepted_trigger = trigger_target.filter(|target_id| {
            loader.index_by_id.get(target_id).is_some_and(|parent| {
                !reaches(&loader.entries, &loader.index_by_id, *parent, index)
            })
        });
        if let Some(target_entry) = loader.entries.get_mut(index) {
            target_entry.trigger = accepted_trigger;
        }
    }
    Ok(())
}

/// Resolves one raw label to an included row with matching key.
fn link_target(
    raw_key: Option<i64>,
    row_index: usize,
    request: &Request<'_>,
    key_unique: &HashMap<i64, Option<i64>>,
    index_by_id: &HashMap<i64, usize>,
    entries: &[Entry],
) -> Option<i64> {
    let key = raw_key?;
    if key <= 0 {
        return None;
    }
    if request.current_message_id != 0_i32 && key == i64::from(request.current_message_id) {
        return None;
    }
    let row = entries.get(row_index)?;
    if row.row.message_id == Some(key) {
        return None;
    }
    let target_id = key_unique.get(&key).copied().flatten()?;
    if target_id == row.row.id {
        return None;
    }
    let target_index = *index_by_id.get(&target_id)?;
    let target = entries.get(target_index)?;
    (target.row.message_id == Some(key)).then_some(target_id)
}

/// Reports whether `start` reaches `target` through accepted links.
fn reaches(
    entries: &[Entry],
    index_by_id: &HashMap<i64, usize>,
    start: usize,
    target: usize,
) -> bool {
    let mut stack = vec![start];
    let mut seen: HashSet<usize> = HashSet::new();
    while let Some(current) = stack.pop() {
        if current == target {
            return true;
        }
        if !seen.insert(current) {
            continue;
        }
        let Some(entry) = entries.get(current) else {
            continue;
        };
        for link in [entry.reply_to, entry.trigger] {
            let Some(id) = link else {
                continue;
            };
            if let Some(next) = index_by_id.get(&id) {
                stack.push(*next);
            }
        }
    }
    false
}
