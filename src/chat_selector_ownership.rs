//! Bounded in-process per-chat ownership for selector jobs and sweeps.

use crate::*;
use core::sync::atomic::{AtomicU64, Ordering};
use std::process::id;
use std::sync::{LazyLock, Mutex};

/// Maximum simultaneously owned chats in this process.
pub(crate) const OWNERSHIP_CAPACITY: usize = 64;

/// Live in-process chat ownership slots.
static REGISTRY: LazyLock<Mutex<HashMap<i64, Arc<OwnerSlot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Monotonic token suffix.
static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// One live owned chat slot.
struct OwnerSlot {
    /// Ownership token written to SQLite.
    token: String,
    /// Spawned task handle for cancellation joins.
    handle: Mutex<Option<JoinHandle<()>>>,
}

/// Guard for a directly owned chat entry.
pub(crate) struct OwnershipGuard {
    /// Owned chat id.
    chat_id: i64,
    /// Ownership token.
    token: String,
    /// Whether dropping the guard releases the entry.
    release_on_drop: bool,
}

impl Drop for OwnershipGuard {
    fn drop(&mut self) {
        if self.release_on_drop {
            release_registered(self.chat_id, &self.token);
        }
    }
}

/// Creates a fresh process-local ownership token.
fn next_token() -> String {
    let counter = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}:{counter}:{}", id(), unix_now())
}

/// Removes a registry slot when its token still matches.
fn release_registered(chat_id: i64, token: &str) {
    if let Ok(mut registry) = REGISTRY.lock()
        && registry
            .get(&chat_id)
            .is_some_and(|slot| slot.token == token)
    {
        drop(registry.remove(&chat_id));
    }
}

/// Attempts to acquire exclusive local ownership of one chat.
pub(crate) fn try_acquire(chat_id: i64) -> Option<OwnershipGuard> {
    let mut registry = REGISTRY.lock().ok()?;
    if registry.len() >= OWNERSHIP_CAPACITY || registry.contains_key(&chat_id) {
        return None;
    }
    let token = next_token();
    let slot = Arc::new(OwnerSlot {
        token: token.clone(),
        handle: Mutex::new(None),
    });
    drop(registry.insert(chat_id, slot));
    drop(registry);
    Some(OwnershipGuard {
        chat_id,
        token,
        release_on_drop: true,
    })
}

/// Spawns one owned job, keeping the chat entry until the task finishes.
pub(crate) fn spawn_job<J, F>(chat_id: i64, job: J) -> bool
where
    J: FnOnce(String) -> F + Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let Ok(mut registry) = REGISTRY.lock() else {
        return false;
    };
    if registry.len() >= OWNERSHIP_CAPACITY || registry.contains_key(&chat_id) {
        return false;
    }
    let token = next_token();
    let slot = Arc::new(OwnerSlot {
        token: token.clone(),
        handle: Mutex::new(None),
    });
    drop(registry.insert(chat_id, Arc::clone(&slot)));
    drop(registry);
    let job_token = token;
    let handle: JoinHandle<()> = tokio::spawn(async move {
        job(job_token.clone()).await;
        release_registered(chat_id, &job_token);
    });
    if let Ok(mut handle_slot) = slot.handle.lock() {
        *handle_slot = Some(handle);
    }
    true
}

/// Cancels, joins, and runs cleanup before releasing the ownership entry.
pub(crate) async fn cancel_and_join_with<C>(chat_id: i64, cleanup: C) -> bool
where
    C: Future<Output = ()>,
{
    let (token, handle) = {
        let Ok(registry) = REGISTRY.lock() else {
            return false;
        };
        let Some(slot) = registry.get(&chat_id) else {
            return false;
        };
        let Ok(mut handle_slot) = slot.handle.lock() else {
            return false;
        };
        let Some(handle) = handle_slot.take() else {
            return false;
        };
        (slot.token.clone(), handle)
    };
    handle.abort();
    drop(handle.await);
    cleanup.await;
    release_registered(chat_id, &token);
    true
}

/// Lists chats with live local owners.
pub(crate) fn owned_chats() -> Vec<i64> {
    REGISTRY.lock().map_or_else(
        |_| Vec::new(),
        |registry| registry.keys().copied().collect(),
    )
}

/// Reports whether a chat currently has a live local owner.
pub(crate) fn is_owned(chat_id: i64) -> bool {
    REGISTRY
        .lock()
        .is_ok_and(|registry| registry.contains_key(&chat_id))
}
