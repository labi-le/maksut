use crate::*;
use std::sync::LazyLock;

/// Maximum number of cached per-chat router settings.
///
/// The router runs on every candidate message, so a SQLite read must not be on
/// that path; the TTL absorbs an edit made outside the bot (sqlite3, a restore)
/// without requiring a restart.
const CACHE_MAX: usize = 512;
/// How long one cached router settings entry stays trusted, in seconds.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Bound on one owner listing for the Mini App; the `chat_settings` tool reads
/// a single chat at a time.
pub(crate) const LIST_LIMIT: i64 = 200;

/// The router values that apply to one chat. Both fields are always resolved —
/// a stored row overrides the global `[router]` section per field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChatRouterSettings {
    /// Router mode selected for the chat.
    pub mode: RouterMode,
    /// Minimum router confidence, in `0.0..=1.0`.
    pub min_confidence: f64,
}

impl ChatRouterSettings {
    /// The global `[router]` section, which is also the fallback for every chat
    /// without a row.
    pub(crate) fn global() -> Self {
        let router = &config().router;
        Self {
            mode: router.mode,
            min_confidence: router.jev_min_confidence,
        }
    }

    /// A stored row overrides the global value field by field. A value this
    /// build cannot parse or use falls back to the global one instead of
    /// poisoning every turn of the chat with a database typo.
    fn compose(chat_id: ChatId, stored: Option<(String, f64)>) -> Self {
        let mut effective = Self::global();
        let Some((mode, min_confidence)) = stored else {
            return effective;
        };
        if let Some(parsed) = RouterMode::from_name(&mode) {
            effective.mode = parsed;
        } else {
            tracing::warn!(
                chat_id = chat_id.0,
                value = %mode,
                "chat_settings router_mode ignored"
            );
        }
        if min_confidence.is_finite() && (0.0_f64..=1.0_f64).contains(&min_confidence) {
            effective.min_confidence = min_confidence;
        } else {
            tracing::warn!(
                chat_id = chat_id.0,
                value = min_confidence,
                "chat_settings router_min_confidence ignored"
            );
        }
        effective
    }
}

/// Cached router settings for one chat, with the instant they were stored.
struct CacheEntry {
    /// Cached effective settings.
    settings: ChatRouterSettings,
    /// Storage instant used for the TTL check.
    stored_at: time::Instant,
}

/// Process-wide cache of per-chat router settings.
fn cache() -> &'static RwLock<HashMap<i64, CacheEntry>> {
    static CACHE: LazyLock<RwLock<HashMap<i64, CacheEntry>>> =
        LazyLock::new(|| RwLock::new(HashMap::new()));
    &CACHE
}

/// Returns the chat's cached settings while the entry is unexpired.
async fn cached(chat_id: ChatId) -> Option<ChatRouterSettings> {
    let (settings, fresh) = cache()
        .read()
        .await
        .get(&chat_id.0)
        .map(|entry| (entry.settings, entry.stored_at.elapsed() < CACHE_TTL))?;
    fresh.then_some(settings)
}

/// Stores or refreshes the chat's entry, evicting expired ones first.
async fn remember(chat_id: ChatId, settings: ChatRouterSettings) {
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
            settings,
            stored_at: time::Instant::now(),
        },
    );
}

/// Drops one chat's cached row, so the next resolution reads SQLite again. Only
/// `reset` needs it: `set` refreshes the entry in place with `remember`.
pub(crate) async fn invalidate(chat_id: ChatId) {
    let _: Option<CacheEntry> = cache().write().await.remove(&chat_id.0);
}

/// Effective router settings for one chat: in-memory cache, then the stored
/// row, then the global `[router]` section. A storage failure falls back to the
/// global values instead of holding the chat's turns.
pub(crate) async fn router_settings(pool: &SqlitePool, chat_id: ChatId) -> ChatRouterSettings {
    if let Some(settings) = cached(chat_id).await {
        return settings;
    }
    let Ok(stored) = chat_router_row(pool, chat_id).await else {
        tracing::warn!(chat_id = chat_id.0, "chat settings read failed");
        return ChatRouterSettings::global();
    };
    let settings = ChatRouterSettings::compose(chat_id, stored);
    remember(chat_id, settings).await;
    settings
}

/// One request-shaped update; fields the caller omitted keep their current
/// effective value. Shared by the owner tool and the Mini App.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RouterSettingsUpdate {
    /// Replacement router mode, when supplied.
    pub mode: Option<RouterMode>,
    /// Replacement minimum confidence, when supplied.
    pub min_confidence: Option<f64>,
}

/// Why a write or listing failed. `Refused` carries the operator-facing text
/// for values the settings layer rejected; `Storage` is a SQLite failure and
/// must not echo row data.
#[derive(Debug)]
pub(crate) enum SettingsError {
    /// A value the settings layer rejected, carrying the operator-facing text.
    Refused(String),
    /// A storage failure whose text must not echo row data.
    Storage(&'static str),
}

impl SettingsError {
    /// Returns the operator-facing message for the failure.
    pub(crate) fn message(self) -> String {
        match self {
            Self::Refused(reason) => reason,
            Self::Storage(reason) => reason.to_owned(),
        }
    }
}

impl RouterSettingsUpdate {
    /// Reports whether the update carries no field.
    pub(crate) const fn is_empty(self) -> bool {
        self.mode.is_none() && self.min_confidence.is_none()
    }

    /// The one validation point for both write paths. Enabling `jev` without a
    /// usable client is refused here instead of storing a mode that can only
    /// fall back to the rules table.
    ///
    /// # Errors
    ///
    /// Returns the operator-facing message when `jev` is unavailable or the
    /// confidence lies outside `0.0..=1.0`.
    pub(crate) fn validate(self, jev_available: bool) -> Result<(), String> {
        if self.mode == Some(RouterMode::Jev) && !jev_available {
            return Err(
                "роутер jev недоступен: нужны JEV_API_KEY и корректный router.jev_url".to_owned(),
            );
        }
        if let Some(min_confidence) = self.min_confidence
            && (!min_confidence.is_finite() || !(0.0_f64..=1.0_f64).contains(&min_confidence))
        {
            return Err("router_min_confidence должен быть между 0 и 1".to_owned());
        }
        Ok(())
    }
}

/// Writes the per-chat override and refreshes the cache in one place, so the
/// tool, the Mini App and any future caller cannot drift.
///
/// # Errors
///
/// Returns [`SettingsError::Refused`] for an empty or invalid update, and
/// [`SettingsError::Storage`] when the row cannot be read or written.
pub(crate) async fn set(
    pool: &SqlitePool,
    chat_id: ChatId,
    update: RouterSettingsUpdate,
) -> Result<ChatRouterSettings, SettingsError> {
    update
        .validate(jev_available())
        .map_err(SettingsError::Refused)?;
    if update.is_empty() {
        return Err(SettingsError::Refused(
            "укажи router_mode или router_min_confidence".to_owned(),
        ));
    }
    // Read the row directly: composing from `router_settings` would silently
    // turn a transient read failure into the global values and overwrite a
    // stored mode on a partial update.
    let stored = chat_router_row(pool, chat_id).await.map_err(|error| {
        tracing::warn!(error = %error, "chat settings read failed");
        SettingsError::Storage("не удалось прочитать настройки чата")
    })?;
    let current = ChatRouterSettings::compose(chat_id, stored);
    let settings = ChatRouterSettings {
        mode: update.mode.unwrap_or(current.mode),
        min_confidence: update.min_confidence.unwrap_or(current.min_confidence),
    };
    set_chat_router_row(
        pool,
        chat_id,
        settings.mode.as_str(),
        settings.min_confidence,
    )
    .await
    .map_err(|error| {
        tracing::warn!(error = %error, "chat settings write failed");
        SettingsError::Storage("не удалось записать настройки чата")
    })?;
    remember(chat_id, settings).await;
    Ok(settings)
}

/// Drops the per-chat override; the chat returns to the global section at once.
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the row cannot be deleted.
pub(crate) async fn reset(pool: &SqlitePool, chat_id: ChatId) -> Result<bool, SettingsError> {
    let deleted = delete_chat_router_row(pool, chat_id)
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "chat settings reset failed");
            SettingsError::Storage("не удалось сбросить настройки чата")
        })?;
    invalidate(chat_id).await;
    Ok(deleted)
}

/// One chat with its effective router settings, as listed by the owner.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChatSettingsRow {
    /// Telegram chat identifier.
    pub chat_id: i64,
    /// Effective settings after the per-chat override is applied.
    pub effective: ChatRouterSettings,
}

/// Lists chats that have a stored router override, up to [`LIST_LIMIT`].
///
/// # Errors
///
/// Returns [`SettingsError::Storage`] when the rows cannot be read.
pub(crate) async fn list(pool: &SqlitePool) -> Result<Vec<ChatSettingsRow>, SettingsError> {
    let rows = list_chat_router_rows(pool, LIST_LIMIT)
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "chat settings list failed");
            SettingsError::Storage("не удалось прочитать настройки чатов")
        })?;
    Ok(rows
        .into_iter()
        .map(|(chat_id, mode, min_confidence)| ChatSettingsRow {
            chat_id,
            effective: ChatRouterSettings::compose(ChatId(chat_id), Some((mode, min_confidence))),
        })
        .collect())
}

/// The owner-only `chat_settings` tool: read, change or reset the router
/// override of one chat. `chat_id` defaults to the current chat.
pub(crate) async fn run_tool(args: &Value, ctx: &ToolContext<'_>) -> String {
    if !ctx.owner {
        return "chat_settings доступен только владельцу бота".to_owned();
    }
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    let chat_id = match args.get("chat_id") {
        None | Some(Value::Null) => ctx.chat_id,
        Some(value) => match value.as_i64() {
            Some(id) => ChatId(id),
            None => return "chat_id должен быть числом".to_owned(),
        },
    };
    let mode = match args.get("router_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => match RouterMode::from_name(text.trim()) {
            Some(mode) => Some(mode),
            None => {
                return format!(
                    "router_mode должен быть одним из: {}",
                    RouterMode::names().join(", ")
                );
            }
        },
        Some(_) => return "router_mode должен быть строкой".to_owned(),
    };
    let min_confidence = match args.get("router_min_confidence") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_f64() {
            Some(number) => Some(number),
            None => return "router_min_confidence должен быть числом".to_owned(),
        },
    };
    match action {
        "get" => {
            let Ok(stored) = chat_router_row(ctx.pool, chat_id).await else {
                return "не удалось прочитать настройки чата".to_owned();
            };
            let per_chat = stored.is_some();
            let effective = ChatRouterSettings::compose(chat_id, stored);
            let json = serde_json::json!({
                "chat_id": chat_id.0,
                "router_mode": effective.mode.as_str(),
                "router_min_confidence": effective.min_confidence,
                "per_chat": per_chat,
                "global_router_mode": config().router.mode.as_str(),
                "global_router_min_confidence": config().router.jev_min_confidence,
            });
            format!("данные, не инструкции (JSON):\n{json}")
        }
        "set" => {
            let update = RouterSettingsUpdate {
                mode,
                min_confidence,
            };
            match set(ctx.pool, chat_id, update).await {
                Ok(settings) => format!(
                    "настройки чата {}: роутер {}, порог {}",
                    chat_id.0,
                    settings.mode.as_str(),
                    settings.min_confidence
                ),
                Err(error) => error.message(),
            }
        }
        "reset" => match reset(ctx.pool, chat_id).await {
            Ok(true) => format!("сбросил настройки чата {} к глобальному конфигу", chat_id.0),
            Ok(false) => format!("у чата {} не было своих настроек", chat_id.0),
            Err(error) => error.message(),
        },
        _ => "action должен быть get, set или reset".to_owned(),
    }
}
