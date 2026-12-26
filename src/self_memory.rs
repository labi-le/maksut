//! Owner memory: `bot_self_memory` is canonical, Qdrant indexes code facts only.
//!
//! Owner directives (`source_url` empty) stay fully injected on every turn;
//! ranking them could drop a directive that does not match the current query,
//! which the owner prompt forbids.
//!
//! A Qdrant or embedding failure never loses a write: the row is committed
//! first, the mirror is logged, and the indexer's idempotent backfill repairs
//! the point later.

use crate::qdrant::QdrantClient;
use crate::*;
use core::{fmt::Write as _, iter::repeat_n, slice};
use serde_json::json;

/// Storage failures keep these exact strings: `src/web_api.rs` maps them to a
/// 500, and every other error is a rejected value. Hoisted so a reword is a
/// build error rather than a silent status regression.
pub(crate) const STORE_FACT_FAILURE: &str = "не удалось сохранить факт";
/// Failure message for a memory update.
pub(crate) const MEMORY_UPDATE_FAILURE: &str = "не удалось обновить память";

/// The best-effort Qdrant mirror runs after the row is committed.
///
/// A slow embedding service (`memory.embedding_*` budgets up to
/// `llm.request_timeout_secs * retry.llm.attempts`) or a wedged Qdrant
/// (`memory.qdrant_timeout_secs`, up to 60 s) must not hold the caller past
/// `web::REQUEST_TIMEOUT`, which would answer 504 for a write that already
/// succeeded. The indexer's idempotent backfill repairs a dropped point.
const SELF_INDEX_BUDGET: Duration = Duration::from_secs(5);

/// Stores one owner fact and mirrors it into the Qdrant index.
///
/// # Errors
///
/// Returns the operator-facing message when the input fails validation or the
/// row cannot be written.
pub(crate) async fn record_self_fact(
    chat: &ChatConfig,
    pool: &SqlitePool,
    base: &Path,
    topic_in: &str,
    fact_in: &str,
    source_url_in: &str,
) -> Result<(), String> {
    let (topic, fact, source_url) = normalize_fact(topic_in, fact_in, source_url_in);
    if topic.is_empty() {
        return Err("укажи topic".into());
    }
    if fact.is_empty() {
        return if source_url.is_empty() {
            remove_fact(pool, &topic).await
        } else {
            Err("укажи fact".into())
        };
    }
    validate_fact(&topic, &fact, &source_url, base)?;
    store_fact(chat, pool, &topic, &fact, &source_url).await
}

/// A failure of an owner-facing memory write, classified for the HTTP layer.
#[derive(Debug)]
pub(crate) enum MemoryWriteError {
    /// The exact topic does not exist.
    NotFound,
    /// The requested topic is already taken.
    Conflict(String),
    /// The submitted value failed validation.
    Rejected(String),
    /// SQLite or the index could not store the row.
    Storage(String),
}

/// Classifies the fixed storage messages returned by `record_self_fact`.
fn classify_write(error: String) -> MemoryWriteError {
    match error.as_str() {
        STORE_FACT_FAILURE | MEMORY_UPDATE_FAILURE => MemoryWriteError::Storage(error),
        _ => MemoryWriteError::Rejected(error),
    }
}

/// Maps a SQLite failure of the rename path to a storage error.
fn storage_failure(error: &sqlx::Error) -> MemoryWriteError {
    tracing::warn!(%error, "self memory rename failed");
    MemoryWriteError::Storage(MEMORY_UPDATE_FAILURE.to_owned())
}

/// Normalizes a topic exactly like a stored row key.
pub(crate) fn normalized_topic(raw: &str) -> String {
    raw.trim()
        .replace("[owner]", "[ owner ]")
        .replace('\n', " ")
        .chars()
        .take(config().code.topic_max_chars)
        .collect()
}

/// Trims and bounds the incoming topic, fact, and source URL.
fn normalize_fact(topic_in: &str, fact_in: &str, source_url_in: &str) -> (String, String, String) {
    let topic = normalized_topic(topic_in);
    let raw_fact = fact_in
        .trim()
        .replace("[owner]", "[ owner ]")
        .replace('\n', " ");
    let prefix = format!("{}:", topic.to_lowercase());
    let stripped_fact = if raw_fact.to_lowercase().starts_with(&prefix) {
        raw_fact
            .get(prefix.len()..)
            .unwrap_or(&raw_fact)
            .trim_start()
    } else {
        raw_fact.as_str()
    };
    let fact: String = stripped_fact
        .chars()
        .take(config().code.fact_max_chars)
        .collect();
    let trimmed_source_url = source_url_in.trim();
    let source_url = trimmed_source_url
        .strip_prefix("https://github.com/labi-le/maxwell/blob/main/")
        .map_or_else(
            || trimmed_source_url.to_owned(),
            |rest| format!("{}/{rest}", code_inspect::GITHUB_BLOB_BASE),
        );
    (topic, fact, source_url)
}

/// Rejects facts that carry secrets or a non-owner source URL.
///
/// # Errors
///
/// Returns the rejection message when the security filter refuses the fact.
fn validate_fact(topic: &str, fact: &str, source_url: &str, base: &Path) -> Result<(), String> {
    let mask = FLAG_INJECTION | FLAG_SECRET;
    if source_url.is_empty() {
        let lowered_topic = topic.to_lowercase();
        let lowered_fact = fact.to_lowercase();
        if (memory_guard::detect_flags(topic) & FLAG_SECRET) != 0
            || (memory_guard::detect_flags(fact) & FLAG_SECRET) != 0
            || lowered_topic.contains("http://")
            || lowered_topic.contains("https://")
            || lowered_fact.contains("http://")
            || lowered_fact.contains("https://")
        {
            return Err("заметка отклонена фильтром безопасности".into());
        }
        return Ok(());
    }
    if !code_inspect::valid_self_source_url(base, source_url) {
        return Err(
            "source_url должен быть ссылкой https://github.com/labi-le/maksut/blob/main/<path>[#L<n>]"
                .into(),
        );
    }
    if (memory_guard::detect_flags(topic) & mask) != 0
        || (memory_guard::detect_flags(fact) & mask) != 0
        || validate_memory_note(topic).is_err()
        || validate_memory_note(fact).is_err()
    {
        return Err("факт отклонён фильтром безопасности".into());
    }
    Ok(())
}

/// Deletes the fact and drops its indexed points.
///
/// # Errors
///
/// Returns the storage failure message when the delete fails.
async fn remove_fact(pool: &SqlitePool, topic: &str) -> Result<(), String> {
    let deleted = delete_self_fact(pool, topic).await?;
    mirror_delete_points(&deleted).await;
    Ok(())
}

/// Drops the indexed points of deleted topics, best effort.
async fn mirror_delete_points(topics: &[String]) {
    if topics.is_empty() {
        return;
    }
    if let Some(client) = QdrantClient::from_config() {
        let mirror = async {
            if let Err(reason) = qdrant_index::delete_self_points(&client, topics).await {
                tracing::warn!("self memory qdrant delete failed: {reason}");
            }
        };
        if time::timeout(SELF_INDEX_BUDGET, mirror).await.is_err() {
            tracing::warn!(stage = "self-memory-index", "self memory delete timed out");
        }
    }
}

/// Writes the row, evicts old rows, and mirrors both changes to Qdrant.
///
/// # Errors
///
/// Returns the storage failure message when the upsert fails.
async fn store_fact(
    chat: &ChatConfig,
    pool: &SqlitePool,
    topic: &str,
    fact: &str,
    source_url: &str,
) -> Result<(), String> {
    let _written = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(topic) DO UPDATE SET fact = excluded.fact, source_url = excluded.source_url, updated_at = excluded.updated_at",
    )
    .bind(topic)
    .bind(fact)
    .bind(source_url)
    .bind(unix_now())
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(error = %error, "self memory store failed");
        STORE_FACT_FAILURE.to_owned()
    })?;
    evict_and_mirror(chat, pool, topic, fact, source_url).await;
    Ok(())
}

/// Inserts the row only when its topic is free.
///
/// `ON CONFLICT DO NOTHING` makes the existence check and the insert one
/// statement: two concurrent creates for one topic cannot overwrite the stored
/// fact, and the loser sees `rows_affected == 0`.
///
/// # Errors
///
/// Returns the storage failure message when the insert fails.
async fn insert_fact(
    pool: &SqlitePool,
    topic: &str,
    fact: &str,
    source_url: &str,
) -> Result<bool, String> {
    let inserted = sqlx::query(
        "INSERT INTO bot_self_memory (topic, fact, source_url, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(topic) DO NOTHING",
    )
    .bind(topic)
    .bind(fact)
    .bind(source_url)
    .bind(unix_now())
    .execute(pool)
    .await
    .map_err(|error| {
        tracing::warn!(error = %error, "self memory store failed");
        STORE_FACT_FAILURE.to_owned()
    })?
    .rows_affected();
    Ok(inserted == 1)
}

/// Evicts old rows and mirrors the write to Qdrant.
async fn evict_and_mirror(
    chat: &ChatConfig,
    pool: &SqlitePool,
    topic: &str,
    fact: &str,
    source_url: &str,
) {
    // Eviction is part of the write, so the index must drop the same topics;
    // otherwise a later read could still surface an evicted fact from Qdrant.
    let evicted: Vec<String> = sqlx::query_scalar(
        "DELETE FROM bot_self_memory WHERE topic NOT IN (SELECT topic FROM bot_self_memory ORDER BY updated_at DESC, topic ASC LIMIT ?) RETURNING topic",
    )
    .bind(config().code.memory_max_rows)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    if let Some(client) = QdrantClient::from_config() {
        let mirror = async {
            if !evicted.is_empty()
                && let Err(reason) = qdrant_index::delete_self_points(&client, &evicted).await
            {
                tracing::warn!("self memory qdrant eviction failed: {reason}");
            }
            if !source_url.is_empty() {
                match qdrant_index::index_self_fact(chat, &client, topic, fact, source_url).await {
                    Ok(()) => {}
                    Err(reason) => tracing::warn!("self memory qdrant write failed: {reason}"),
                }
            }
        };
        if time::timeout(SELF_INDEX_BUDGET, mirror).await.is_err() {
            tracing::warn!(stage = "self-memory-index", "self memory write timed out");
        }
    }
}

/// Creates one new owner fact, refusing a topic that already exists.
///
/// The existence check and the insert are one `INSERT ... ON CONFLICT DO
/// NOTHING` statement, so two concurrent creates for one topic cannot overwrite
/// the stored fact; the loser gets [`MemoryWriteError::Conflict`]. Validation
/// and the Qdrant mirror stay on the same path as [`record_self_fact`].
///
/// # Errors
///
/// Returns [`MemoryWriteError::Rejected`] for an empty or refused value,
/// [`MemoryWriteError::Conflict`] when the topic is taken, and
/// [`MemoryWriteError::Storage`] when the row cannot be written.
pub(crate) async fn create_self_fact(
    chat: &ChatConfig,
    pool: &SqlitePool,
    base: &Path,
    topic_in: &str,
    fact_in: &str,
    source_url_in: &str,
) -> Result<(), MemoryWriteError> {
    let (topic, fact, source_url) = normalize_fact(topic_in, fact_in, source_url_in);
    if topic.is_empty() {
        return Err(MemoryWriteError::Rejected("укажи topic".into()));
    }
    if fact.is_empty() {
        return Err(MemoryWriteError::Rejected("укажи fact".into()));
    }
    validate_fact(&topic, &fact, &source_url, base).map_err(MemoryWriteError::Rejected)?;
    let created = insert_fact(pool, &topic, &fact, &source_url)
        .await
        .map_err(classify_write)?;
    if !created {
        return Err(MemoryWriteError::Conflict(
            "topic уже существует; используйте PUT".into(),
        ));
    }
    evict_and_mirror(chat, pool, &topic, &fact, &source_url).await;
    Ok(())
}

/// Rewrites one stored fact, creating a new key when `new_topic` differs.
///
/// An owner directive keeps its empty `source_url`; a code fact keeps a
/// validated GitHub source. A rename is one SQL statement inside a transaction,
/// so a conflict with the target key leaves the old row untouched.
///
/// # Errors
///
/// Returns [`MemoryWriteError::NotFound`] for an unknown source topic,
/// [`MemoryWriteError::Conflict`] when the target key exists,
/// [`MemoryWriteError::Rejected`] for a refused value, and
/// [`MemoryWriteError::Storage`] when the row cannot be written.
pub(crate) async fn update_self_fact(
    chat: &ChatConfig,
    pool: &SqlitePool,
    base: &Path,
    old_topic: &str,
    new_topic: &str,
    fact_in: &str,
    source_url_in: Option<&str>,
) -> Result<(), MemoryWriteError> {
    let existing = get_self_fact(pool, old_topic)
        .await
        .map_err(|error| storage_failure(&error))?
        .ok_or(MemoryWriteError::NotFound)?;
    let source_input = source_url_in.unwrap_or(existing.source_url.as_str());
    let (topic, fact, source_url) = normalize_fact(new_topic, fact_in, source_input);
    if topic.is_empty() {
        return Err(MemoryWriteError::Rejected("укажи topic".into()));
    }
    if fact.is_empty() {
        return Err(MemoryWriteError::Rejected("укажи fact".into()));
    }
    let owner = existing.source_url.trim().is_empty();
    if owner && !source_url.is_empty() {
        return Err(MemoryWriteError::Rejected(
            "у записи владельца source_url остаётся пустым".into(),
        ));
    }
    if !owner && source_url.is_empty() {
        return Err(MemoryWriteError::Rejected(
            "для код-факта нужен source_url".into(),
        ));
    }
    validate_fact(&topic, &fact, &source_url, base).map_err(MemoryWriteError::Rejected)?;
    if topic == existing.topic {
        return store_fact(chat, pool, &topic, &fact, &source_url)
            .await
            .map_err(classify_write);
    }
    rename_fact(chat, pool, &existing, &topic, &fact, &source_url).await
}

/// Moves one row to a new topic and mirrors both sides to Qdrant.
///
/// # Errors
///
/// Returns [`MemoryWriteError::Conflict`] when the target key exists,
/// [`MemoryWriteError::NotFound`] when the source row vanished, and
/// [`MemoryWriteError::Storage`] when the transaction fails.
async fn rename_fact(
    chat: &ChatConfig,
    pool: &SqlitePool,
    existing: &SelfFact,
    topic: &str,
    fact: &str,
    source_url: &str,
) -> Result<(), MemoryWriteError> {
    let mut transaction = pool
        .begin()
        .await
        .map_err(|error| storage_failure(&error))?;
    let occupied: Option<i64> = sqlx::query_scalar("SELECT 1 FROM bot_self_memory WHERE topic = ?")
        .bind(topic)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| storage_failure(&error))?;
    if occupied.is_some() {
        return Err(MemoryWriteError::Conflict("такой topic уже занят".into()));
    }
    let updated = sqlx::query(
        "UPDATE bot_self_memory SET topic = ?, fact = ?, source_url = ?, updated_at = ? WHERE topic = ?",
    )
    .bind(topic)
    .bind(fact)
    .bind(source_url)
    .bind(unix_now())
    .bind(&existing.topic)
    .execute(&mut *transaction)
    .await
    .map_err(|error| storage_failure(&error))?;
    if updated.rows_affected() == 0 {
        return Err(MemoryWriteError::NotFound);
    }
    transaction
        .commit()
        .await
        .map_err(|error| storage_failure(&error))?;
    if let Some(client) = QdrantClient::from_config() {
        let old_topic = existing.topic.clone();
        let mirror = async {
            if !existing.source_url.trim().is_empty()
                && let Err(reason) =
                    qdrant_index::delete_self_points(&client, slice::from_ref(&old_topic)).await
            {
                tracing::warn!("self memory qdrant rename delete failed: {reason}");
            }
            if !source_url.is_empty()
                && let Err(reason) =
                    qdrant_index::index_self_fact(chat, &client, topic, fact, source_url).await
            {
                tracing::warn!("self memory qdrant rename write failed: {reason}");
            }
        };
        if time::timeout(SELF_INDEX_BUDGET, mirror).await.is_err() {
            tracing::warn!(stage = "self-memory-index", "self memory rename timed out");
        }
    }
    Ok(())
}

/// Deletes a topic from `bot_self_memory`.
///
/// When the exact topic key is absent, falls back to a case-insensitive or stem
/// match over existing topic keys (and, if no topic matches, over owner-directive
/// `fact` text where `source_url` is empty) so `remember_self(topic="денис",
/// fact="")` removes `"обращение к денису"` and
/// `remember_self(topic="питерский жаргон", fact="")` removes a directive
/// stored under another key whose body mentions those words.
///
/// # Errors
///
/// Returns the storage failure message when the delete or row load fails.
async fn delete_self_fact(pool: &SqlitePool, topic: &str) -> Result<Vec<String>, String> {
    let exact = sqlx::query("DELETE FROM bot_self_memory WHERE topic = ?")
        .bind(topic)
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "self memory exact delete failed");
            MEMORY_UPDATE_FAILURE.to_owned()
        })?;
    if exact.rows_affected() > 0 {
        return Ok(vec![topic.to_owned()]);
    }
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT topic, fact, source_url FROM bot_self_memory")
            .fetch_all(pool)
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "self memory rows load failed");
                MEMORY_UPDATE_FAILURE.to_owned()
            })?;
    let lower_target = topic.to_lowercase();
    let target_stems: Vec<String> = lower_target
        .split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .map(|word| word.chars().take(4).collect())
        .collect();
    let matches_text = |text: &str| {
        let lower = text.to_lowercase();
        let stem_hit = !target_stems.is_empty()
            && lower
                .split(|separator: char| !separator.is_alphanumeric())
                .filter(|word| word.chars().count() >= 4)
                .any(|word| target_stems.iter().any(|stem| word.starts_with(stem)));
        lower == lower_target || lower.contains(&lower_target) || stem_hit
    };
    let mut doomed: Vec<String> = rows
        .iter()
        .filter(|(existing, _, _)| matches_text(existing))
        .map(|(existing, _, _)| existing.clone())
        .collect();
    if doomed.is_empty() {
        doomed = rows
            .into_iter()
            .filter(|(_, existing_fact, src)| src.trim().is_empty() && matches_text(existing_fact))
            .map(|(existing, _, _)| existing)
            .collect();
    }
    for chunk in doomed.chunks(64) {
        let placeholders = repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
        let query = format!("DELETE FROM bot_self_memory WHERE topic IN ({placeholders})");
        let mut request = sqlx::query(sqlx::AssertSqlSafe(query));
        for pending_topic in chunk {
            request = request.bind(pending_topic.as_str());
        }
        let _deleted_in_chunk = request.execute(pool).await.map_err(|error| {
            tracing::warn!(error = %error, "self memory chunk delete failed");
            MEMORY_UPDATE_FAILURE.to_owned()
        })?;
    }
    Ok(doomed)
}

/// One `bot_self_memory` row as the web settings page renders it.
#[derive(Clone, Debug)]
pub(crate) struct SelfFact {
    /// Topic key of the fact.
    pub topic: String,
    /// Stored fact text.
    pub fact: String,
    /// Source URL; empty for owner directives.
    pub source_url: String,
    /// Unix timestamp of the last write.
    pub updated_at: i64,
}

/// Lists the most recently updated facts.
///
/// # Errors
///
/// Returns the database error when the query fails.
pub(crate) async fn list_self_facts(
    pool: &SqlitePool,
    limit: i64,
) -> Result<Vec<SelfFact>, sqlx::Error> {
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT topic, fact, source_url, updated_at FROM bot_self_memory \
         ORDER BY updated_at DESC, topic ASC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(topic, fact, source_url, updated_at)| SelfFact {
            topic,
            fact,
            source_url,
            updated_at,
        })
        .collect())
}

/// Upper bound on one owner memory dump. Rows stay in the table until
/// eviction, so the dump must not inherit `code.memory_max_rows`; the prompt
/// budget `code.memory_max_chars` does not apply either.
pub(crate) const SELF_MEMORY_DUMP_LIMIT: i64 = 1000;

/// Exact stored rows for the owner's `list_self_memory` tool.
///
/// Deliberately separate from [`render_self_memory`]: the prompt copy stops at
/// `code.memory_max_chars` and can drop any trailing row, while this dump has
/// to equal the table content the owner asked about. `[owner]` is defanged as
/// in the prompt copy so a stored note cannot pose as a directive marker.
///
/// The output is bounded by `code.max_output_chars` like every other owner code
/// read: a full table (up to 1000 rows of 2000 characters) would otherwise land
/// in one tool message and be resent on every following round. The truncation
/// marker states how many rows are missing instead of dropping them silently.
///
/// Owner directives (`source_url` empty) are returned only when
/// `include_directives` is set, which the caller derives from a private chat:
/// in a group the owner is still the owner, but every participant reads the
/// answer, and `SYSTEM_PROMPT` forbids listing those directives to non-owners.
/// The header then states how many were hidden instead of dropping them
/// silently.
///
/// # Errors
///
/// Returns the database error when the query fails.
pub(crate) async fn dump_self_memory(
    pool: &SqlitePool,
    include_directives: bool,
) -> Result<String, sqlx::Error> {
    let rows = list_self_facts(pool, SELF_MEMORY_DUMP_LIMIT).await?;
    let hidden = rows
        .iter()
        .filter(|row| !include_directives && row.source_url.trim().is_empty())
        .count();
    let visible: Vec<SelfFact> = rows
        .into_iter()
        .filter(|row| include_directives || !row.source_url.trim().is_empty())
        .collect();
    let total = visible.len();
    let budget = config().code.max_output_chars;
    let mut out = format!("bot_self_memory: {total} rows");
    if hidden > 0 {
        let noun = if hidden == 1 {
            "owner directive hidden"
        } else {
            "owner directives hidden"
        };
        _ = write!(out, ", {hidden} {noun} in a group chat");
    }
    let mut shown = 0_usize;
    for row in visible {
        let line = json!({
            "topic": row.topic.replace("[owner]", "[ owner ]"),
            "fact": row.fact.replace("[owner]", "[ owner ]"),
            "source_url": row.source_url.replace("[owner]", "[ owner ]"),
        })
        .to_string();
        let used = out
            .chars()
            .count()
            .saturating_add(line.chars().count())
            .saturating_add(1);
        if shown > 0 && used > budget {
            break;
        }
        out.push('\n');
        out.push_str(&line);
        shown = shown.saturating_add(1);
    }
    if shown < total {
        _ = write!(
            out,
            "\n... truncated: {shown} of {total} rows (code.max_output_chars {budget})"
        );
    }
    Ok(out)
}

/// Reads one fact by its exact topic key.
///
/// # Errors
///
/// Returns the database error when the query fails.
pub(crate) async fn get_self_fact(
    pool: &SqlitePool,
    topic: &str,
) -> Result<Option<SelfFact>, sqlx::Error> {
    let row: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT topic, fact, source_url, updated_at FROM bot_self_memory WHERE topic = ?",
    )
    .bind(topic)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(stored_topic, stored_fact, stored_url, stored_updated_at)| SelfFact {
            topic: stored_topic,
            fact: stored_fact,
            source_url: stored_url,
            updated_at: stored_updated_at,
        },
    ))
}

/// Deletes any exact topic, code fact or owner directive, and drops its Qdrant
/// point best effort.
///
/// The web editor must not call `delete_self_fact`: that path exists for
/// `remember_self` and its fuzzy fallback could remove a row the UI never
/// showed.
///
/// # Errors
///
/// Returns the storage failure message when the delete fails.
pub(crate) async fn delete_self_topic_any(pool: &SqlitePool, topic: &str) -> Result<bool, String> {
    let deleted = sqlx::query("DELETE FROM bot_self_memory WHERE topic = ?")
        .bind(topic)
        .execute(pool)
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "self memory topic delete failed");
            MEMORY_UPDATE_FAILURE.to_owned()
        })?
        .rows_affected()
        > 0;
    if deleted {
        mirror_delete_points(&[topic.to_owned()]).await;
    }
    Ok(deleted)
}

/// Renders owner directives and code facts within the prompt budget.
fn render_self_memory(rows: impl Iterator<Item = (String, String, String)>) -> Option<String> {
    let mut out = String::new();
    for (topic, fact, source_url) in rows {
        let escaped_topic = topic.replace("[owner]", "[ owner ]");
        let escaped_fact = fact.replace("[owner]", "[ owner ]");
        let line = if source_url.trim().is_empty() {
            format!("- [owner] {escaped_topic}: {escaped_fact}\n")
        } else {
            format!("- {escaped_topic}: {escaped_fact} ({source_url})\n")
        };
        if out.chars().count().saturating_add(line.chars().count()) > config().code.memory_max_chars
            && !out.is_empty()
        {
            break;
        }
        out.push_str(&line);
    }
    (!out.trim().is_empty()).then_some(out.trim_end().to_owned())
}

/// Loads every stored fact for the prompt.
///
/// # Errors
///
/// Returns the database error when the query fails.
pub(crate) async fn load_self_memory(pool: &SqlitePool) -> Result<Option<String>, sqlx::Error> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT topic, fact, source_url FROM bot_self_memory ORDER BY updated_at DESC, topic ASC LIMIT ?",
    )
    .bind(config().code.memory_max_rows)
    .fetch_all(pool)
    .await?;
    Ok(render_self_memory(rows.into_iter()))
}

/// Memory for one chat turn.
///
/// Owner directives (`source_url` empty) are always injected in full; only code
/// facts are ranked through Qdrant, and the fallback is the complete SQLite
/// set, so a failed index never drops a fact.
///
/// # Errors
///
/// Returns the database error when the fallback queries fail.
pub(crate) async fn load_self_memory_for(
    chat: &ChatConfig,
    pool: &SqlitePool,
    query: &str,
) -> Result<Option<String>, sqlx::Error> {
    let client = QdrantClient::from_config();
    load_self_memory_with(chat, pool, query, client.as_ref()).await
}

/// Same selection with an explicit index client, so a test can exercise the
/// ranked path without installing the process-wide configuration.
///
/// # Errors
///
/// Returns the database error when the fallback queries fail.
pub(crate) async fn load_self_memory_with(
    chat: &ChatConfig,
    pool: &SqlitePool,
    query: &str,
    client: Option<&QdrantClient>,
) -> Result<Option<String>, sqlx::Error> {
    let Some(qdrant) = client else {
        return load_self_memory(pool).await;
    };
    let directives: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT topic, fact, source_url FROM bot_self_memory \
         WHERE trim(source_url) = '' ORDER BY updated_at DESC, topic ASC LIMIT ?",
    )
    .bind(config().code.memory_max_rows)
    .fetch_all(pool)
    .await?;
    let fact_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM bot_self_memory WHERE trim(source_url) <> ''")
            .fetch_one(pool)
            .await?;
    // Ranking only pays for itself when facts exceed what the prompt can hold.
    let fact_count_usize = usize::try_from(fact_count).unwrap_or(usize::MAX);
    let facts = if fact_count > 0 {
        if fact_count_usize <= config().memory.self_fact_limit {
            load_self_facts(pool).await?
        } else {
            match ranked_self_facts(chat, qdrant, query, fact_count_usize).await {
                Some(rows) => rows,
                None => load_self_facts(pool).await?,
            }
        }
    } else {
        Vec::new()
    };
    Ok(render_self_memory(directives.into_iter().chain(facts)))
}

/// Loads all code facts without ranking.
///
/// # Errors
///
/// Returns the database error when the query fails.
async fn load_self_facts(pool: &SqlitePool) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT topic, fact, source_url FROM bot_self_memory \
         WHERE trim(source_url) <> '' ORDER BY updated_at DESC, topic ASC LIMIT ?",
    )
    .bind(config().code.memory_max_rows)
    .fetch_all(pool)
    .await
}

/// Ranks code facts through Qdrant, returning `None` when ranking yields nothing.
async fn ranked_self_facts(
    chat: &ChatConfig,
    client: &QdrantClient,
    query: &str,
    fact_count: usize,
) -> Option<Vec<(String, String, String)>> {
    let limit = config().memory.self_fact_limit.min(fact_count.max(1));
    match qdrant_index::search_self_facts(chat, client, query, limit).await {
        Ok(facts) if !facts.is_empty() => Some(
            facts
                .into_iter()
                .map(|fact| (fact.topic, fact.fact, fact.source_url))
                .collect(),
        ),
        Ok(_) => None,
        Err(reason) => {
            tracing::warn!("self memory qdrant search failed: {reason}");
            None
        }
    }
}

/// Collects lowercase `@handles` from free text.
fn extract_at_handles(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter(|word| !word.contains("://") && !word.contains('/'))
        .flat_map(|word| {
            word.split(|character: char| {
                !(character.is_alphanumeric() || character == '@' || character == '_')
            })
        })
        .filter(|tok| {
            tok.strip_prefix('@')
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('@'))
        })
        .map(str::to_lowercase)
        .collect()
}

/// Builds the handle set for one speaker, including the username.
fn speaker_handles(sender_name: &str, username: Option<&str>) -> Vec<String> {
    let mut handles = extract_at_handles(sender_name);
    if let Some(clean_name) = username
        .map(|name| name.trim_start_matches('@').trim())
        .filter(|name| !name.is_empty())
    {
        let handle = format!("@{}", clean_name.to_lowercase());
        if !handles.contains(&handle) {
            handles.push(handle);
        }
    }
    handles
}

/// Builds four-letter name stems for speaker matching.
fn speaker_name_stems(sender_name: &str, owner: bool) -> Vec<String> {
    let head = sender_name.split('(').next().unwrap_or(sender_name);
    let mut stems: Vec<String> = head
        .split(|separator: char| !separator.is_alphanumeric())
        .filter_map(|word| {
            let lower = word.to_lowercase();
            (lower.chars().count() >= 4).then(|| lower.chars().take(4).collect())
        })
        .collect();
    if owner {
        let owner_stem = "дени".to_owned();
        if !stems.contains(&owner_stem) {
            stems.push(owner_stem);
        }
    }
    stems
}

/// Known participant name stems used to spot third-party directives.
const KNOWN_PARTICIPANT_STEMS: &[&str] = &[
    "дени", "вади", "даня", "дани", "ваня", "вани", "влад", "кири", "андр", "олег", "венд", "игор",
];

/// Reads the topic from an `- [owner] topic: fact` line.
fn directive_topic(line: &str) -> Option<&str> {
    line.strip_prefix("- [owner] ")?
        .split_once(':')
        .map(|(topic, _)| topic.trim())
}

/// Reports whether a directive names a participant other than the speaker.
fn topic_names_other_participant(line: &str, speaker_stems: &[String]) -> bool {
    let Some(topic) = directive_topic(line) else {
        return false;
    };
    let topic_hit = topic
        .split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .any(|word| {
            let lower = word.to_lowercase();
            KNOWN_PARTICIPANT_STEMS
                .iter()
                .any(|known| lower.starts_with(known))
                && !speaker_stems
                    .iter()
                    .any(|speaker_stem| lower.starts_with(speaker_stem))
        });
    if topic_hit {
        return true;
    }
    line.split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .any(|word| {
            let lower = word.to_lowercase();
            KNOWN_PARTICIPANT_STEMS
                .iter()
                .any(|known| *known != "дени" && lower.starts_with(known))
                && !speaker_stems
                    .iter()
                    .any(|speaker_stem| lower.starts_with(speaker_stem))
        })
}

/// Reports whether a directive topic matches the speaker's stems.
fn topic_matches_speaker(line: &str, stems: &[String]) -> bool {
    let Some(topic) = directive_topic(line) else {
        return false;
    };
    topic
        .split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .any(|word| {
            let lower = word.to_lowercase();
            stems
                .iter()
                .any(|speaker_stem| lower.starts_with(speaker_stem))
        })
}

/// Reports whether a directive line addresses the speaker.
fn line_matches_speaker(line: &str, speaker_handles: &[String], speaker_stems: &[String]) -> bool {
    let line_handles = extract_at_handles(line);
    if !line_handles.is_empty() {
        return line_handles
            .iter()
            .any(|line_handle| speaker_handles.iter().any(|handle| handle == line_handle))
            || topic_matches_speaker(line, speaker_stems);
    }
    topic_matches_speaker(line, speaker_stems)
        || !topic_names_other_participant(line, speaker_stems)
}

/// Keeps code-verified facts and only speaker-matching per-user directives.
///
/// For non-owners, only per-user `- [owner]` directives whose `@handle` or
/// topic name explicitly matches the current speaker survive; all rows stay
/// visible on owner turns so the owner sees every rule.
pub(crate) fn filter_self_memory(
    self_memory: &str,
    sender_name: &str,
    username: Option<&str>,
    owner: bool,
) -> String {
    if owner {
        return self_memory.to_owned();
    }
    let handles = speaker_handles(sender_name, username);
    let stems = speaker_name_stems(sender_name, owner);
    self_memory
        .lines()
        .filter(|line| {
            !line.starts_with("- [owner]")
                || extract_at_handles(line)
                    .iter()
                    .any(|line_handle| handles.iter().any(|handle| handle == line_handle))
                || topic_matches_speaker(line, &stems)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reports whether the prompt is asking about memory or directives.
fn prompt_inspects_directives(prompt: &str) -> bool {
    const STEMS: &str = "памят директив запомн забуд удал список помниш обща общени обраща обращени называе отвечае разговарива";
    const WORDS: &str = "правило правила правил правилам правилах правилами кого кому";
    prompt
        .to_lowercase()
        .split(|separator: char| !separator.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .any(|word| {
            WORDS
                .split_ascii_whitespace()
                .any(|candidate| candidate == word)
                || STEMS
                    .split_ascii_whitespace()
                    .any(|stem| word.starts_with(stem))
        })
}

/// Filters memory for a prompt, keeping relevant owner directives.
pub(crate) fn filter_self_memory_for_prompt(
    self_memory: &str,
    sender_name: &str,
    username: Option<&str>,
    owner: bool,
    prompt: &str,
) -> String {
    if owner && !prompt_inspects_directives(prompt) {
        let handles = speaker_handles(sender_name, username);
        let stems = speaker_name_stems(sender_name, owner);
        return self_memory
            .lines()
            .filter(|line| {
                !line.starts_with("- [owner]")
                    || line_matches_speaker(line, &handles, &stems)
                    || directive_topic(line).is_some_and(|topic| {
                        let lowered_topic = topic.to_lowercase();
                        !lowered_topic.is_empty() && prompt.to_lowercase().contains(&lowered_topic)
                    })
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    filter_self_memory(self_memory, sender_name, username, owner)
}

/// Retains `- [owner]` directives that are general or match the current speaker.
pub(crate) fn speaker_owner_directives(
    self_memory: &str,
    sender_name: &str,
    username: Option<&str>,
    owner: bool,
    _reply_context: Option<&str>,
) -> String {
    let handles = speaker_handles(sender_name, username);
    let stems = speaker_name_stems(sender_name, owner);
    self_memory
        .lines()
        .filter(|line| {
            line.starts_with("- [owner]") && line_matches_speaker(line, &handles, &stems)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
