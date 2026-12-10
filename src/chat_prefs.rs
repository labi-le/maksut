use crate::*;
use std::sync::LazyLock;

/// Maximum number of cached per-chat preference entries.
const CACHE_MAX: usize = 512;
/// How long one cached entry stays trusted, in seconds.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Cached stored override, with the instant it was read.
struct CacheEntry {
    /// `None` means the chat has no row and follows the global default.
    value: Option<bool>,
    /// Storage instant used for the TTL check.
    stored_at: time::Instant,
}

/// Process-wide cache of per-chat preference rows.
fn cache() -> &'static RwLock<HashMap<i64, CacheEntry>> {
    static CACHE: LazyLock<RwLock<HashMap<i64, CacheEntry>>> =
        LazyLock::new(|| RwLock::new(HashMap::new()));
    &CACHE
}

/// Returns the stored value while the entry is unexpired.
async fn cached(chat_id: ChatId) -> Option<Option<bool>> {
    let (value, stored_at) = cache()
        .read()
        .await
        .get(&chat_id.0)
        .map(|entry| (entry.value, entry.stored_at))?;
    (stored_at.elapsed() < CACHE_TTL).then_some(value)
}

/// Stores or refreshes the chat's entry, evicting expired ones first.
async fn remember(chat_id: ChatId, value: Option<bool>) {
    let mut entries = cache().write().await;
    if entries.len() >= CACHE_MAX {
        let now = time::Instant::now();
        entries.retain(|_, entry| now.duration_since(entry.stored_at) < CACHE_TTL);
        while entries.len() >= CACHE_MAX {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.stored_at)
                .map(|(key, _)| *key);
            match oldest {
                Some(victim) => {
                    let _: Option<CacheEntry> = entries.remove(&victim);
                }
                None => break,
            }
        }
    }
    let _: Option<CacheEntry> = entries.insert(
        chat_id.0,
        CacheEntry {
            value,
            stored_at: time::Instant::now(),
        },
    );
}

/// Drops one chat's cached row, so the next resolution reads SQLite again.
async fn invalidate(chat_id: ChatId) {
    let _: Option<CacheEntry> = cache().write().await.remove(&chat_id.0);
}

/// Per-chat display preferences that do not belong to the router table.
///
/// The `chat_settings` row is deleted as a whole on reset, so a second,
/// independently resettable flag cannot live there without either wiping the
/// router values or leaving dead columns behind.
///
/// Returns whether the thought-cloud stub is enabled for this chat: the stored row,
/// then the global `chat.thinking_stub` setting.
pub(crate) async fn thinking_stub(pool: &SqlitePool, chat_id: ChatId) -> bool {
    if let Some(value) = cached(chat_id).await {
        return value.unwrap_or_else(|| config().chat.thinking_stub);
    }
    match stored(pool, chat_id).await {
        Ok(value) => {
            remember(chat_id, value).await;
            value.unwrap_or_else(|| config().chat.thinking_stub)
        }
        Err(error) => {
            tracing::warn!(%error, chat_id = chat_id.0, "chat prefs read failed");
            config().chat.thinking_stub
        }
    }
}

/// Reads the stored override, if any.
///
/// # Errors
///
/// Returns the SQLite error when the row cannot be read.
pub(crate) async fn stored(
    pool: &SqlitePool,
    chat_id: ChatId,
) -> Result<Option<bool>, sqlx::Error> {
    let value: Option<i64> =
        sqlx::query_scalar("SELECT thinking_stub FROM chat_prefs WHERE chat_id = ?")
            .bind(chat_id.0)
            .fetch_optional(pool)
            .await?;
    Ok(value.map(|stored| stored != 0))
}

/// Writes the per-chat override.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the row cannot be written.
pub(crate) async fn set(
    pool: &SqlitePool,
    chat_id: ChatId,
    enabled: bool,
) -> Result<(), SettingsError> {
    let result = sqlx::query(
        "INSERT INTO chat_prefs (chat_id, thinking_stub) VALUES (?, ?) \
         ON CONFLICT(chat_id) DO UPDATE SET thinking_stub = excluded.thinking_stub",
    )
    .bind(chat_id.0)
    .bind(i64::from(enabled))
    .execute(pool)
    .await;
    result.map(|_| ()).map_err(|error| {
        tracing::warn!(%error, "chat prefs write failed");
        SettingsError::Storage("не удалось записать настройки чата")
    })?;
    remember(chat_id, Some(enabled)).await;
    Ok(())
}

/// Drops the per-chat override, returning whether a row existed.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the row cannot be deleted.
pub(crate) async fn reset(pool: &SqlitePool, chat_id: ChatId) -> Result<bool, SettingsError> {
    let result = sqlx::query("DELETE FROM chat_prefs WHERE chat_id = ?")
        .bind(chat_id.0)
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "chat prefs reset failed");
            SettingsError::Storage("не удалось сбросить настройки чата")
        })?;
    invalidate(chat_id).await;
    Ok(result.rows_affected() > 0)
}
