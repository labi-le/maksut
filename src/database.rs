use crate::*;
use sqlx::sqlite::SqliteQueryResult;

/// Opens the SQLite pool and brings the schema up to date.
///
/// # Errors
///
/// Returns the SQLite error when the connection, schema, or a migration fails.
pub(crate) async fn open_database(url: &str) -> Result<SqlitePool, sqlx::Error> {
    let started = time::Instant::now();
    let options = SqliteConnectOptions::from_str(url)
        .inspect_err(|_| {
            tracing::error!(stage = "options", "database open failed");
        })?
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .inspect_err(|_| {
            tracing::error!(
                stage = "connect",
                elapsed_ms = elapsed_ms(started),
                "database open failed"
            );
        })?;
    ensure_schema(&pool).await?;
    tracing::info!(
        elapsed_ms = elapsed_ms(started),
        "database pool and schema ready"
    );
    Ok(pool)
}

/// Schema statements applied in order on every open.
///
/// The `DROP` entries retire legacy tables that must not survive an upgrade.
const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS group_settings (chat_id INTEGER PRIMARY KEY, enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)))",
    "CREATE TABLE IF NOT EXISTS chat_settings (chat_id INTEGER PRIMARY KEY, router_mode TEXT NOT NULL, router_min_confidence REAL NOT NULL)",
    "CREATE TABLE IF NOT EXISTS chat_prefs (chat_id INTEGER PRIMARY KEY, thinking_stub INTEGER NOT NULL CHECK(thinking_stub IN (0, 1)))",
    "CREATE TABLE IF NOT EXISTS inline_allowlist (user_id INTEGER PRIMARY KEY, added_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS download_failures (created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')), url_host TEXT NOT NULL, url_path TEXT NOT NULL, stage TEXT NOT NULL, detail TEXT NOT NULL, exit_code INTEGER)",
    "CREATE TABLE IF NOT EXISTS download_failure_events (failure_rowid INTEGER NOT NULL, event_index INTEGER NOT NULL, stage TEXT NOT NULL, detail TEXT NOT NULL, exit_code INTEGER, PRIMARY KEY(failure_rowid, event_index))",
    "CREATE TABLE IF NOT EXISTS chat_turns (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, user_id INTEGER NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), content TEXT NOT NULL, created_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS chat_turns_lookup ON chat_turns(chat_id, user_id, created_at)",
    "CREATE TABLE IF NOT EXISTS chat_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, author_name TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), text TEXT NOT NULL, message_id INTEGER, flags INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, compacted_at INTEGER, thread_id INTEGER, reply_to_message_id INTEGER, trigger_message_id INTEGER)",
    "CREATE INDEX IF NOT EXISTS chat_messages_lookup ON chat_messages(chat_id, compacted_at, id)",
    "CREATE INDEX IF NOT EXISTS chat_messages_chat_id ON chat_messages(chat_id, id)",
    "CREATE INDEX IF NOT EXISTS chat_messages_telegram_lookup ON chat_messages(chat_id, message_id)",
    "CREATE INDEX IF NOT EXISTS chat_messages_selector_eligible ON chat_messages(chat_id, id) WHERE flags = 0 AND role IN ('user', 'assistant') AND trim(text) <> ''",
    "CREATE INDEX IF NOT EXISTS chat_messages_recall_authors ON chat_messages(chat_id, author_id, id) WHERE role = 'user' AND author_id > 0 AND flags = 0",
    "CREATE INDEX IF NOT EXISTS chat_messages_router_window ON chat_messages(chat_id, created_at, id) WHERE compacted_at IS NULL AND flags = 0",
    "CREATE TABLE IF NOT EXISTS chat_authors (chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, PRIMARY KEY (chat_id, author_id)) WITHOUT ROWID",
    "CREATE TRIGGER IF NOT EXISTS chat_messages_author_insert AFTER INSERT ON chat_messages FOR EACH ROW WHEN NEW.role = 'user' AND NEW.author_id > 0 AND NEW.flags = 0 BEGIN INSERT OR IGNORE INTO chat_authors (chat_id, author_id) VALUES (NEW.chat_id, NEW.author_id); END",
    "CREATE TRIGGER IF NOT EXISTS chat_messages_author_delete AFTER DELETE ON chat_messages FOR EACH ROW WHEN OLD.role = 'user' AND OLD.author_id > 0 AND OLD.flags = 0 BEGIN DELETE FROM chat_authors WHERE chat_id = OLD.chat_id AND author_id = OLD.author_id AND NOT EXISTS (SELECT 1 FROM chat_messages WHERE chat_id = OLD.chat_id AND author_id = OLD.author_id AND role = 'user' AND author_id > 0 AND flags = 0); END",
    "CREATE TRIGGER IF NOT EXISTS chat_messages_author_update AFTER UPDATE OF flags, role, author_id, chat_id ON chat_messages FOR EACH ROW WHEN (OLD.chat_id IS NOT NEW.chat_id OR OLD.author_id IS NOT NEW.author_id OR OLD.role IS NOT NEW.role OR OLD.flags IS NOT NEW.flags) AND ((OLD.role = 'user' AND OLD.author_id > 0 AND OLD.flags = 0) OR (NEW.role = 'user' AND NEW.author_id > 0 AND NEW.flags = 0)) BEGIN DELETE FROM chat_authors WHERE chat_id = OLD.chat_id AND author_id = OLD.author_id AND NOT EXISTS (SELECT 1 FROM chat_messages WHERE chat_id = OLD.chat_id AND author_id = OLD.author_id AND role = 'user' AND author_id > 0 AND flags = 0); INSERT OR IGNORE INTO chat_authors (chat_id, author_id) SELECT NEW.chat_id, NEW.author_id WHERE NEW.role = 'user' AND NEW.author_id > 0 AND NEW.flags = 0; END",
    "CREATE TABLE IF NOT EXISTS chat_summaries (chat_id INTEGER PRIMARY KEY, summary TEXT NOT NULL, through_message_id INTEGER NOT NULL, updated_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS chats (chat_id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT '', updated_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS web_auth (id INTEGER PRIMARY KEY CHECK(id = 1), password_hash TEXT NOT NULL, updated_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS web_sessions (token_hash TEXT PRIMARY KEY, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS web_sessions_expiry ON web_sessions(expires_at)",
    "DROP INDEX IF EXISTS chat_embeddings_lookup",
    "DROP TABLE IF EXISTS chat_embeddings",
    "CREATE TABLE IF NOT EXISTS memory_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS ignored_users (user_id INTEGER PRIMARY KEY, until INTEGER NOT NULL, reason TEXT NOT NULL, created_at INTEGER NOT NULL, source_chat_id INTEGER NOT NULL, source_message_id INTEGER)",
    "CREATE INDEX IF NOT EXISTS ignored_users_until ON ignored_users(until)",
    "CREATE TABLE IF NOT EXISTS bot_self_memory (topic TEXT PRIMARY KEY, fact TEXT NOT NULL, source_url TEXT NOT NULL, updated_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS llm_usage (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, user_id INTEGER NOT NULL, author_name TEXT NOT NULL, model TEXT NOT NULL, kind TEXT NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cached_tokens INTEGER NOT NULL DEFAULT 0, reasoning_tokens INTEGER NOT NULL DEFAULT 0, cost_microdollars INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS llm_usage_chat_time ON llm_usage(chat_id, created_at)",
    "CREATE INDEX IF NOT EXISTS llm_usage_time ON llm_usage(created_at)",
    "CREATE TABLE IF NOT EXISTS chat_incidents (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, created_at INTEGER NOT NULL, kind TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', value INTEGER NOT NULL DEFAULT 0)",
    "CREATE INDEX IF NOT EXISTS chat_incidents_chat_time ON chat_incidents(chat_id, created_at)",
    "CREATE INDEX IF NOT EXISTS chat_incidents_kind_time ON chat_incidents(kind, created_at)",
    "CREATE TABLE IF NOT EXISTS scheduled_tasks (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, prompt TEXT NOT NULL, cron_expr TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)), approval_status TEXT NOT NULL DEFAULT 'approved' CHECK(approval_status IN ('pending', 'approved', 'rejected', 'expired')), spend_cap_microdollars INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, approved_at INTEGER, last_run_at INTEGER, next_run_at INTEGER)",
    "CREATE INDEX IF NOT EXISTS scheduled_tasks_due ON scheduled_tasks(enabled, approval_status, next_run_at)",
    "CREATE TABLE IF NOT EXISTS scheduled_task_runs (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id INTEGER NOT NULL, chat_id INTEGER NOT NULL DEFAULT 0, \"trigger\" TEXT NOT NULL CHECK(\"trigger\" IN ('scheduled', 'manual')), status TEXT NOT NULL, error_code TEXT NOT NULL DEFAULT '', preview TEXT NOT NULL DEFAULT '', cost_microdollars INTEGER NOT NULL DEFAULT 0, started_at INTEGER NOT NULL, finished_at INTEGER, usage_baseline_id INTEGER NOT NULL DEFAULT 0)",
    "CREATE INDEX IF NOT EXISTS scheduled_task_runs_task_time ON scheduled_task_runs(task_id, started_at DESC)",
    "CREATE INDEX IF NOT EXISTS scheduled_task_runs_time ON scheduled_task_runs(started_at)",
    "CREATE TABLE IF NOT EXISTS selector_point_alloc (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, status TEXT NOT NULL CHECK(status IN ('pending', 'active', 'retired')), singleton_sha256 TEXT NOT NULL, window_sha256 TEXT NOT NULL, allocated_at INTEGER NOT NULL, retired_at INTEGER)",
    "CREATE INDEX IF NOT EXISTS selector_point_alloc_chat_status ON selector_point_alloc(chat_id, status, id)",
    "CREATE INDEX IF NOT EXISTS selector_point_alloc_message ON selector_point_alloc(chat_id, message_id, status)",
    "CREATE INDEX IF NOT EXISTS selector_point_alloc_status ON selector_point_alloc(status, id)",
    "CREATE TABLE IF NOT EXISTS selector_active (chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, point_id INTEGER NOT NULL UNIQUE, PRIMARY KEY(chat_id, message_id))",
    "CREATE INDEX IF NOT EXISTS selector_active_point ON selector_active(point_id)",
    "CREATE TABLE IF NOT EXISTS chat_selector_state (chat_id INTEGER PRIMARY KEY, collection TEXT NOT NULL, model TEXT NOT NULL, policy_version TEXT NOT NULL, snapshot_min_id INTEGER, snapshot_max_id INTEGER, snapshot_ready INTEGER NOT NULL DEFAULT 0 CHECK(snapshot_ready IN (0, 1)), dirty INTEGER NOT NULL DEFAULT 0 CHECK(dirty IN (0, 1)), dirty_generation INTEGER NOT NULL DEFAULT 0, published_generation INTEGER NOT NULL DEFAULT 0, owner_token TEXT NOT NULL DEFAULT '', lease_until INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS chat_selector_state_discovery ON chat_selector_state(dirty, snapshot_ready, updated_at, chat_id)",
    "CREATE INDEX IF NOT EXISTS chat_selector_state_urgent ON chat_selector_state(chat_id) WHERE dirty = 1 OR snapshot_ready = 0",
    "CREATE INDEX IF NOT EXISTS chat_selector_state_clean ON chat_selector_state(chat_id, snapshot_max_id) WHERE dirty = 0 AND snapshot_ready = 1",
];

/// Creates the SQLite schema and runs one-time migrations.
///
/// # Errors
///
/// Returns the SQLite error when a schema statement or migration fails.
async fn ensure_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    for &statement in SCHEMA {
        let _: SqliteQueryResult = sqlx::query(statement).execute(pool).await?;
    }
    migrate_chat_turns(pool).await?;
    migrate_chat_message_threads(pool).await?;
    migrate_chat_message_dialogue_links(pool).await?;
    // Old databases lack the parent column while SCHEMA runs.
    let _: SqliteQueryResult = sqlx::query(
        "CREATE INDEX IF NOT EXISTS chat_messages_replies \
         ON chat_messages(chat_id, reply_to_message_id, id) WHERE reply_to_message_id IS NOT NULL",
    )
    .execute(pool)
    .await?;
    migrate_scheduled_runs(pool).await?;
    init_cache(pool).await?;
    media_store::init_media_store(pool).await?;
    if let Err(error) = chat_authors::backfill_tick(pool).await {
        tracing::debug!(%error, "chat author startup backfill deferred");
    }
    Ok(())
}

/// Records the last seen title and kind of a chat on every incoming message.
///
/// The upsert has no preceding read: a message is already a write, and the
/// title is the only thing a stale row could get wrong.
///
/// # Errors
///
/// Returns the SQLite error when the write fails.
pub(crate) async fn remember_chat(
    pool: &SqlitePool,
    chat_id: ChatId,
    title: &str,
    kind: &str,
) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chats (chat_id, title, kind, updated_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT(chat_id) DO UPDATE SET title = excluded.title, kind = excluded.kind, updated_at = excluded.updated_at",
    )
    .bind(chat_id.0)
    .bind(title)
    .bind(kind)
    .bind(unix_now())
    .execute(pool)
    .await?;
    Ok(())
}

/// Reports whether replies are enabled in a group.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn group_enabled(pool: &SqlitePool, chat_id: ChatId) -> Result<bool, sqlx::Error> {
    let enabled: Option<i64> =
        sqlx::query_scalar("SELECT enabled FROM group_settings WHERE chat_id = ?")
            .bind(chat_id.0)
            .fetch_optional(pool)
            .await?;
    Ok(enabled == Some(1))
}

/// Enables or disables replies in a group.
///
/// # Errors
///
/// Returns the SQLite error when the write fails.
pub(crate) async fn set_group_enabled(
    pool: &SqlitePool,
    chat_id: ChatId,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO group_settings (chat_id, enabled) VALUES (?, ?) ON CONFLICT(chat_id) DO UPDATE SET enabled = excluded.enabled",
    )
    .bind(chat_id.0)
    .bind(i64::from(enabled))
    .execute(pool)
    .await?;
    Ok(())
}

/// Stored per-chat router override; `None` means the chat follows the global
/// `[router]` section. The row keeps raw text so a value this build cannot
/// parse is handled by the caller, not by SQL.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn chat_router_row(
    pool: &SqlitePool,
    chat_id: ChatId,
) -> Result<Option<(String, f64)>, sqlx::Error> {
    sqlx::query_as("SELECT router_mode, router_min_confidence FROM chat_settings WHERE chat_id = ?")
        .bind(chat_id.0)
        .fetch_optional(pool)
        .await
}

/// Stores the per-chat router override.
///
/// # Errors
///
/// Returns the SQLite error when the write fails.
pub(crate) async fn set_chat_router_row(
    pool: &SqlitePool,
    chat_id: ChatId,
    mode: &str,
    min_confidence: f64,
) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_settings (chat_id, router_mode, router_min_confidence) VALUES (?, ?, ?) ON CONFLICT(chat_id) DO UPDATE SET router_mode = excluded.router_mode, router_min_confidence = excluded.router_min_confidence",
    )
    .bind(chat_id.0)
    .bind(mode)
    .bind(min_confidence)
    .execute(pool)
    .await?;
    Ok(())
}

/// Deletes the per-chat router override; returns whether a row existed.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
pub(crate) async fn delete_chat_router_row(
    pool: &SqlitePool,
    chat_id: ChatId,
) -> Result<bool, sqlx::Error> {
    let rows = sqlx::query("DELETE FROM chat_settings WHERE chat_id = ?")
        .bind(chat_id.0)
        .execute(pool)
        .await?;
    Ok(rows.rows_affected() > 0)
}

/// Adds the forum topic column to `chat_messages` when upgrading an old DB.
///
/// # Errors
///
/// Returns the SQLite error when the schema lookup or migration fails.
async fn migrate_chat_message_threads(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let present: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('chat_messages') WHERE name = 'thread_id'",
    )
    .fetch_one(pool)
    .await?;
    if present == 0 {
        let _: SqliteQueryResult =
            sqlx::query("ALTER TABLE chat_messages ADD COLUMN thread_id INTEGER")
                .execute(pool)
                .await?;
    }
    Ok(())
}

/// Adds missing dialogue link columns, each independently as nullable.
///
/// # Errors
///
/// Returns the SQLite error when a schema lookup or column addition fails.
async fn migrate_chat_message_dialogue_links(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    for (column, statement) in [
        (
            "reply_to_message_id",
            "ALTER TABLE chat_messages ADD COLUMN reply_to_message_id INTEGER",
        ),
        (
            "trigger_message_id",
            "ALTER TABLE chat_messages ADD COLUMN trigger_message_id INTEGER",
        ),
    ] {
        let present: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('chat_messages') WHERE name = ?",
        )
        .bind(column)
        .fetch_one(pool)
        .await?;
        if present == 0 {
            let _: SqliteQueryResult = sqlx::query(statement).execute(pool).await?;
        }
    }
    Ok(())
}

/// Adds scheduled-run columns introduced after the table first shipped and
/// backfills each run's owning chat from its task.
///
/// # Errors
///
/// Returns the SQLite error when a schema lookup, migration, or backfill fails.
async fn migrate_scheduled_runs(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let baseline: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('scheduled_task_runs') WHERE name = 'usage_baseline_id'",
    )
    .fetch_one(pool)
    .await?;
    if baseline == 0 {
        let _: SqliteQueryResult = sqlx::query(
            "ALTER TABLE scheduled_task_runs ADD COLUMN usage_baseline_id INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    let chat: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('scheduled_task_runs') WHERE name = 'chat_id'",
    )
    .fetch_one(pool)
    .await?;
    if chat == 0 {
        let _: SqliteQueryResult = sqlx::query(
            "ALTER TABLE scheduled_task_runs ADD COLUMN chat_id INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE scheduled_task_runs SET chat_id = COALESCE((              SELECT t.chat_id FROM scheduled_tasks t WHERE t.id = scheduled_task_runs.task_id          ), 0) WHERE chat_id = 0",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Migrates legacy `chat_turns` rows once and records the marker.
///
/// # Errors
///
/// Returns the SQLite error when the read, insert, or commit fails.
async fn migrate_chat_turns(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let migrated: Option<String> =
        sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = 'chat_turns_migrated'")
            .fetch_optional(pool)
            .await?;
    if migrated.is_some() {
        return Ok(());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    let cutoff = now.saturating_sub(86_400);
    let mut tx = pool.begin().await?;
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) SELECT chat_id, CASE WHEN role = 'assistant' THEN 0 ELSE user_id END, CASE WHEN role = 'assistant' THEN 'максут' ELSE CAST(user_id AS TEXT) END, role, content, NULL, 0, created_at, NULL FROM chat_turns WHERE created_at >= ? ORDER BY id",
    )
    .bind(cutoff)
    .execute(&mut *tx)
    .await?;
    let _: SqliteQueryResult =
        sqlx::query("INSERT INTO memory_meta (key, value) VALUES ('chat_turns_migrated', '1')")
            .execute(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(())
}
