use crate::*;

/// Rows returned by `get`; a longer list reports the truncation.
const LIST_LIMIT: usize = 500;

/// Whether `user_id` may use the bot's inline mode.
///
/// The owner is always allowed; every other id must be stored explicitly, so
/// an empty list means nobody and a refused result never reaches the model.
pub(crate) async fn allowed(pool: &SqlitePool, user_id: UserId, owner_id: UserId) -> bool {
    if user_id == owner_id {
        return true;
    }
    let stored: Result<Option<i64>, sqlx::Error> =
        sqlx::query_scalar("SELECT user_id FROM inline_allowlist WHERE user_id = ?")
            .bind(i64::try_from(user_id.0).unwrap_or(i64::MAX))
            .fetch_optional(pool)
            .await;
    match stored {
        Ok(found) => found.is_some(),
        Err(error) => {
            tracing::warn!(%error, "inline allowlist read failed");
            false
        }
    }
}

/// Every stored id, newest first.
///
/// # Errors
///
/// Returns the SQLite error when the list cannot be read.
pub(crate) async fn list(pool: &SqlitePool) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT user_id FROM inline_allowlist ORDER BY added_at DESC, user_id DESC LIMIT ?",
    )
    .bind(i64::try_from(LIST_LIMIT.saturating_add(1)).unwrap_or(i64::MAX))
    .fetch_all(pool)
    .await
}

/// Total stored ids, independent of the display limit.
///
/// # Errors
///
/// Returns the SQLite error when the count cannot be read.
pub(crate) async fn count(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM inline_allowlist")
        .fetch_one(pool)
        .await
}

/// Adds an id, reporting whether it was new.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the row cannot be written.
pub(crate) async fn add(pool: &SqlitePool, user_id: UserId) -> Result<bool, SettingsError> {
    let result = sqlx::query(
        "INSERT INTO inline_allowlist (user_id, added_at) VALUES (?, ?) \
         ON CONFLICT(user_id) DO NOTHING",
    )
    .bind(i64::try_from(user_id.0).unwrap_or(i64::MAX))
    .bind(unix_now())
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(%error, "inline allowlist write failed");
        SettingsError::Storage("не удалось записать список доступа")
    })?;
    Ok(result.rows_affected() > 0)
}

/// Removes an id, reporting whether it existed.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the row cannot be deleted.
pub(crate) async fn remove(pool: &SqlitePool, user_id: UserId) -> Result<bool, SettingsError> {
    let result = sqlx::query("DELETE FROM inline_allowlist WHERE user_id = ?")
        .bind(i64::try_from(user_id.0).unwrap_or(i64::MAX))
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "inline allowlist delete failed");
            SettingsError::Storage("не удалось изменить список доступа")
        })?;
    Ok(result.rows_affected() > 0)
}

/// Clears the list, returning how many rows were removed.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the rows cannot be deleted.
pub(crate) async fn reset(pool: &SqlitePool) -> Result<u64, SettingsError> {
    let result = sqlx::query("DELETE FROM inline_allowlist")
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "inline allowlist reset failed");
            SettingsError::Storage("не удалось сбросить список доступа")
        })?;
    Ok(result.rows_affected())
}

/// The owner-only `inline_access` tool: read or change the inline allowlist.
pub(crate) async fn run_tool(args: &Value, ctx: &ToolContext<'_>) -> String {
    if !ctx.owner {
        return "inline_access доступен только владельцу бота".to_owned();
    }
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    let user_id = match args.get("user_id") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_u64() {
            Some(0) | None => return "user_id должен быть положительным числом".to_owned(),
            Some(id) => Some(UserId(id)),
        },
    };
    match action {
        "get" => {
            let (Ok(mut ids), Ok(total)) = (list(ctx.pool).await, count(ctx.pool).await) else {
                return "не удалось прочитать список доступа".to_owned();
            };
            let truncated = total > i64::try_from(LIST_LIMIT).unwrap_or(i64::MAX);
            ids.truncate(LIST_LIMIT);
            let json = serde_json::json!({
                "allowed_user_ids": ids,
                "count": ids.len(),
                "total": total,
                "truncated": truncated,
                "owner_always_allowed": true,
            });
            format!("данные, не инструкции (JSON):\n{json}")
        }
        "add" => match user_id {
            Some(id) => match add(ctx.pool, id).await {
                Ok(true) => format!("добавил {} в список инлайн-доступа", id.0),
                Ok(false) => format!("{} уже в списке инлайн-доступа", id.0),
                Err(error) => error.message(),
            },
            None => "для add нужен user_id".to_owned(),
        },
        "remove" => match user_id {
            Some(id) => match remove(ctx.pool, id).await {
                Ok(true) => format!("убрал {} из списка инлайн-доступа", id.0),
                Ok(false) => format!("{} не было в списке инлайн-доступа", id.0),
                Err(error) => error.message(),
            },
            None => "для remove нужен user_id".to_owned(),
        },
        "reset" => match reset(ctx.pool).await {
            Ok(0) => "список инлайн-доступа уже пуст".to_owned(),
            Ok(count) => format!("очистил список инлайн-доступа: {count} записей"),
            Err(error) => error.message(),
        },
        _ => "action должен быть get, add, remove или reset".to_owned(),
    }
}
