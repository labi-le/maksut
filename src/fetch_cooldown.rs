//! Host-level cooldown after a server-provided `Retry-After`.
//!
//! One `429` is not an isolated event: the model retries the same image URL in
//! the next attachment fetch, and every fetch re-dials a host that just asked
//! for a pause. Remembering the deadline per host makes the following attempt
//! fail fast with the rate-limit reason instead of spending the turn's budget
//! on a host that already refused it.

use crate::prelude::*;
use std::sync::{LazyLock, Mutex};

/// Hosts remembered at once. A cooldown is short-lived, so the cap only bounds
/// a burst of distinct rate-limited hosts.
const MAX_HOSTS: usize = 64;
/// Longest accepted wait, so a broken or hostile header cannot mute a host for
/// days.
const MAX_WAIT: Duration = Duration::from_secs(3600);

/// Host deadline pairs; expired entries are pruned on every access.
static COOLDOWNS: LazyLock<Mutex<HashMap<String, time::Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Records that `host` asked for `wait` before the next request.
pub(crate) fn note(host: &str, wait: Duration) {
    let pause = wait.min(MAX_WAIT);
    if pause.is_zero() {
        return;
    }
    let now = time::Instant::now();
    let Some(until) = now.checked_add(pause) else {
        return;
    };
    let mut entries = match COOLDOWNS.lock() {
        Ok(entries) => entries,
        Err(_poisoned) => return,
    };
    entries.retain(|_, deadline| *deadline > now);
    if entries.len() >= MAX_HOSTS && !entries.contains_key(host) {
        let oldest = entries
            .iter()
            .min_by_key(|(_, deadline)| **deadline)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            let _removed: Option<time::Instant> = entries.remove(&key);
        }
    }
    let _previous: Option<time::Instant> = entries.insert(host.to_owned(), until);
}

/// How long `host` is still cooling down, if it is.
pub(crate) fn remaining(host: &str) -> Option<Duration> {
    let now = time::Instant::now();
    let mut entries = COOLDOWNS.lock().ok()?;
    entries.retain(|_, deadline| *deadline > now);
    let until = entries.get(host).copied();
    drop(entries);
    Some(until?.saturating_duration_since(now))
}
