use crate::MediaKind;
use crate::config::config;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use url::Url;

/// JSON escaping can use six bytes per original UTF-16 unit or file identifier byte.
fn max_items_json_bytes() -> usize {
    let cache = &config().media_cache;
    let per_item = cache
        .max_file_id_bytes
        .saturating_add(cache.max_description_utf16)
        .saturating_mul(6)
        .saturating_add(128);
    config()
        .media
        .max_files
        .saturating_mul(per_item)
        .saturating_add(2)
}

#[derive(Debug)]
/// One cached publication item.
pub(crate) struct CachedMedia {
    /// Telegram media kind.
    pub kind: MediaKind,
    /// Telegram file identifier.
    pub file_id: String,
    /// Optional caption stored with the item.
    pub description: Option<String>,
}

/// Builds the per-publication cache key.
pub(crate) fn cache_key(bot_token: &str, url: &Url) -> String {
    let mut digest = Sha256::new();
    digest.update(b"maksut/media-cache/v4-real-title\0");
    digest.update(bot_token.as_bytes());
    digest.update(b"\0");
    digest.update(url.as_str().as_bytes());
    hex_lower(&digest.finalize())
}

/// Encodes bytes as lowercase hex for the persisted cache key.
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        if let Err(error) = write!(out, "{byte:02x}") {
            tracing::warn!(%error, "hex encode write failed");
        }
    }
    out
}

/// Creates the media cache table and prunes stale rows.
///
/// # Errors
///
/// Returns the database error when the transaction cannot be completed.
pub(crate) async fn init_cache(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let _created = sqlx::query(
        "CREATE TABLE IF NOT EXISTS media_cache (
            chat_id INTEGER NOT NULL,
            cache_key TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            items_json TEXT NOT NULL,
            PRIMARY KEY(chat_id, cache_key)
        )",
    )
    .execute(&mut *transaction)
    .await?;
    prune_cache(&mut transaction).await?;
    transaction.commit().await
}

/// Removes expired and excess cache rows.
///
/// # Errors
///
/// Returns the database error when either delete fails.
async fn prune_cache(connection: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let _pruned_expired = sqlx::query(
        "DELETE FROM media_cache
         WHERE typeof(created_at) != 'integer'
            OR created_at <= unixepoch() - ?
            OR created_at > unixepoch()",
    )
    .bind(config().media_cache.ttl_seconds)
    .execute(&mut *connection)
    .await?;
    let _pruned_excess = sqlx::query(
        "DELETE FROM media_cache WHERE rowid NOT IN (
            SELECT rowid FROM media_cache ORDER BY created_at DESC, rowid DESC LIMIT ?
        )",
    )
    .bind(config().media_cache.max_publications)
    .execute(connection)
    .await?;
    Ok(())
}

/// Returns cached items for one publication key.
///
/// # Errors
///
/// Returns the database error when the transaction cannot be completed.
pub(crate) async fn lookup_cache(
    pool: &SqlitePool,
    chat_id: i64,
    key: &str,
) -> Result<Option<Vec<CachedMedia>>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    prune_cache(&mut transaction).await?;
    // Do not materialize unbounded or incorrectly typed database values in Rust.
    let row = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CASE
            WHEN typeof(items_json) = 'text' AND length(CAST(items_json AS BLOB)) <= ?
            THEN items_json ELSE NULL END
         FROM media_cache WHERE chat_id = ? AND cache_key = ?",
    )
    .bind(i64::try_from(max_items_json_bytes()).unwrap_or(i64::MAX))
    .bind(chat_id)
    .bind(key)
    .fetch_optional(&mut *transaction)
    .await?;
    let items = match row {
        None => None,
        Some(json) => {
            let items = json.and_then(|items_json| parse_items(&items_json));
            if items.is_none() {
                let _deleted =
                    sqlx::query("DELETE FROM media_cache WHERE chat_id = ? AND cache_key = ?")
                        .bind(chat_id)
                        .bind(key)
                        .execute(&mut *transaction)
                        .await?;
            }
            items
        }
    };
    transaction.commit().await?;
    tracing::debug!(
        chat_id,
        hit = items.is_some(),
        items = items.as_ref().map_or(0, Vec::len),
        "media cache lookup"
    );
    Ok(items)
}

/// Stores one successful publication, replacing any older entry.
///
/// # Errors
///
/// Returns the database error when the write fails, or a protocol error when
/// the publication is empty or carries an invalid file identifier.
pub(crate) async fn store_cache(
    pool: &SqlitePool,
    chat_id: i64,
    key: &str,
    items: &[CachedMedia],
) -> Result<(), sqlx::Error> {
    if items.is_empty()
        || items.len() > config().media.max_files
        || items.iter().any(|item| !valid_file_id(&item.file_id))
    {
        // A failed fresh publication must not leave an older usable entry behind.
        invalidate_cache(pool, chat_id, key).await?;
        return Err(sqlx::Error::Protocol("Invalid cache publication".into()));
    }
    let json = serialize_items(items)?;
    let mut transaction = pool.begin().await?;
    // Replacement gives a fresh rowid, so equally timed stores retain publication order.
    let _stored = sqlx::query(
        "INSERT OR REPLACE INTO media_cache (chat_id, cache_key, created_at, items_json)
         VALUES (?, ?, unixepoch(), ?)",
    )
    .bind(chat_id)
    .bind(key)
    .bind(json)
    .execute(&mut *transaction)
    .await?;
    prune_cache(&mut transaction).await?;
    transaction.commit().await?;
    tracing::debug!(chat_id, items = items.len(), "media cache stored");
    Ok(())
}

/// Deletes the cache entry for one publication key.
///
/// # Errors
///
/// Returns the database error when the delete fails.
pub(crate) async fn invalidate_cache(
    pool: &SqlitePool,
    chat_id: i64,
    key: &str,
) -> Result<(), sqlx::Error> {
    let _deleted = sqlx::query("DELETE FROM media_cache WHERE chat_id = ? AND cache_key = ?")
        .bind(chat_id)
        .bind(key)
        .execute(pool)
        .await?;
    tracing::debug!(chat_id, "media cache invalidated");
    Ok(())
}

/// Whether a file identifier fits the cache column constraints.
fn valid_file_id(file_id: &str) -> bool {
    !file_id.is_empty()
        && file_id.len() <= config().media_cache.max_file_id_bytes
        && !file_id
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Cuts a description to the stored UTF-16 length.
fn description_prefix(description: &str) -> &str {
    let mut units = 0_usize;
    for (offset, ch) in description.char_indices() {
        units = units.saturating_add(ch.len_utf16());
        if units > config().media_cache.max_description_utf16 {
            return description.get(..offset).unwrap_or_default();
        }
    }
    description
}

/// Serializes cached items into the persisted JSON column.
///
/// # Errors
///
/// Returns a protocol error when the items cannot be encoded as UTF-8 JSON.
fn serialize_items(items: &[CachedMedia]) -> Result<String, sqlx::Error> {
    let capacity = 2_usize.saturating_add(
        items
            .iter()
            .map(|item| {
                64_usize.saturating_add(item.file_id.len()).saturating_add(
                    item.description.as_ref().map_or(4, |description| {
                        description
                            .len()
                            .min(config().media_cache.max_description_utf16.saturating_mul(4))
                    }),
                )
            })
            .sum::<usize>(),
    );
    let mut json = Vec::with_capacity(capacity);
    json.push(b'[');
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            json.push(b',');
        }
        let kind = match item.kind {
            MediaKind::Photo => b"{\"kind\":\"photo\",\"file_id\":".as_slice(),
            MediaKind::Video => b"{\"kind\":\"video\",\"file_id\":".as_slice(),
            MediaKind::Audio => b"{\"kind\":\"audio\",\"file_id\":".as_slice(),
            MediaKind::Document => b"{\"kind\":\"document\",\"file_id\":".as_slice(),
        };
        json.extend_from_slice(kind);
        serde_json::to_writer(&mut json, &item.file_id).map_err(|error| {
            sqlx::Error::Protocol(format!("Unable to encode cache publication: {error}"))
        })?;
        json.extend_from_slice(b",\"description\":");
        let description = item.description.as_deref().map(description_prefix);
        serde_json::to_writer(&mut json, &description).map_err(|error| {
            sqlx::Error::Protocol(format!("Unable to encode cache publication: {error}"))
        })?;
        json.push(b'}');
    }
    json.push(b']');
    String::from_utf8(json).map_err(|error| {
        sqlx::Error::Protocol(format!("Unable to encode cache publication: {error}"))
    })
}

/// Parses and validates one persisted items blob.
fn parse_items(json: &str) -> Option<Vec<CachedMedia>> {
    let Value::Array(values) = serde_json::from_str::<Value>(json).ok()? else {
        return None;
    };
    if values.is_empty() || values.len() > config().media.max_files {
        return None;
    }
    let mut items = Vec::with_capacity(values.len());
    for value in values {
        let Value::Object(mut object) = value else {
            return None;
        };
        if object.len() != 3 {
            return None;
        }
        let kind = match object.remove("kind")?.as_str()? {
            "photo" => MediaKind::Photo,
            "video" => MediaKind::Video,
            "audio" => MediaKind::Audio,
            "document" => MediaKind::Document,
            _ => return None,
        };
        let Value::String(file_id) = object.remove("file_id")? else {
            return None;
        };
        if !valid_file_id(&file_id) {
            return None;
        }
        let description = match object.remove("description")? {
            Value::Null => None,
            Value::String(description) => {
                if description
                    .encode_utf16()
                    .take(config().media_cache.max_description_utf16.saturating_add(1))
                    .count()
                    > config().media_cache.max_description_utf16
                {
                    return None;
                }
                Some(description)
            }
            Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => return None,
        };
        items.push(CachedMedia {
            kind,
            file_id,
            description,
        });
    }
    Some(items)
}
