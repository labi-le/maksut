use crate::*;

/// Per-chat display preferences that do not belong to the router table.
///
/// The `chat_settings` row is deleted as a whole on reset, so a second,
/// independently resettable flag cannot live there without either wiping the
/// router values or leaving dead columns behind.
///
/// Returns whether the «думаю» stub is enabled for this chat: the stored row,
/// then the global `chat.thinking_stub` setting.
pub(crate) async fn thinking_stub(pool: &SqlitePool, chat_id: ChatId) -> bool {
    match stored(pool, chat_id).await {
        Ok(Some(enabled)) => enabled,
        Ok(None) => config().chat.thinking_stub,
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
    Ok(result.rows_affected() > 0)
}
