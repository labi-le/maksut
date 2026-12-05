use crate::*;

/// Message-to-blob binding.
///
/// `storage_key` is the sha256 of the bytes and the only pointer into the
/// object store; `file_id` is kept for a cheap Telegram re-send and may expire.
pub(crate) struct MediaBinding<'src> {
    /// Telegram chat that owns the message.
    pub chat_id: i64,
    /// Telegram message id the blob was attached to.
    pub message_id: i64,
    /// Media kind, such as `photo` or `video`.
    pub kind: &'src str,
    /// Telegram file unique id used for de-duplication.
    pub file_unique_id: &'src str,
    /// Current Telegram file id; may expire.
    pub file_id: &'src str,
    /// sha256 of the stored bytes.
    pub storage_key: &'src str,
}

/// One object-store blob row.
pub(crate) struct BlobRecord<'src> {
    /// sha256 of the bytes and the object-store key.
    pub sha256: &'src str,
    /// Media kind.
    pub kind: &'src str,
    /// Size in bytes.
    pub bytes: i64,
    /// Unix timestamp of the first upload.
    pub created_at: i64,
}

/// A resolved message-to-blob binding with its optional description.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StoredChatMedia {
    /// Telegram chat that owns the message.
    pub chat_id: i64,
    /// Telegram message id.
    pub message_id: i64,
    /// Media kind.
    pub kind: String,
    /// Current Telegram file id.
    pub file_id: String,
    /// sha256 of the stored bytes.
    pub storage_key: String,
    /// Cached text description; empty when the blob was never described.
    pub description: Option<String>,
}

/// Creates the chat media tables and indexes when they are absent.
///
/// # Errors
///
/// Returns the SQLite error when a schema statement fails.
pub(crate) async fn init_media_store(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let _blobs_table = sqlx::query(
        "CREATE TABLE IF NOT EXISTS chat_media_blobs (sha256 TEXT PRIMARY KEY, kind TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL, description TEXT NOT NULL DEFAULT '', described_at INTEGER NOT NULL DEFAULT 0, transcription TEXT NOT NULL DEFAULT '', transcribed_at INTEGER NOT NULL DEFAULT 0)",
    )
    .execute(pool)
    .await?;
    let _description_column =
        sqlx::query("ALTER TABLE chat_media_blobs ADD COLUMN description TEXT NOT NULL DEFAULT ''")
            .execute(pool)
            .await;
    let _described_at_column = sqlx::query(
        "ALTER TABLE chat_media_blobs ADD COLUMN described_at INTEGER NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await;
    let _transcription_column = sqlx::query(
        "ALTER TABLE chat_media_blobs ADD COLUMN transcription TEXT NOT NULL DEFAULT ''",
    )
    .execute(pool)
    .await;
    let _transcribed_at_column = sqlx::query(
        "ALTER TABLE chat_media_blobs ADD COLUMN transcribed_at INTEGER NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await;
    let _media_table = sqlx::query(
        "CREATE TABLE IF NOT EXISTS chat_media (chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, kind TEXT NOT NULL, file_unique_id TEXT NOT NULL, file_id TEXT NOT NULL, storage_key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(chat_id, message_id))",
    )
    .execute(pool)
    .await?;
    let _blob_index =
        sqlx::query("CREATE INDEX IF NOT EXISTS chat_media_blob ON chat_media(storage_key)")
            .execute(pool)
            .await?;
    Ok(())
}

/// Returns the cached description of a blob, if it has one.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn blob_description(
    pool: &SqlitePool,
    sha256: &str,
) -> Result<Option<String>, sqlx::Error> {
    let found: Option<String> =
        sqlx::query_scalar("SELECT description FROM chat_media_blobs WHERE sha256 = ?")
            .bind(sha256)
            .fetch_optional(pool)
            .await?;
    Ok(found.filter(|text| !text.trim().is_empty()))
}

/// Stores the description of a blob with the time it was produced.
///
/// # Errors
///
/// Returns the SQLite error when the update fails.
pub(crate) async fn set_blob_description(
    pool: &SqlitePool,
    sha256: &str,
    description: &str,
    described_at: i64,
) -> Result<(), sqlx::Error> {
    let _updated = sqlx::query(
        "UPDATE chat_media_blobs SET description = ?, described_at = ? WHERE sha256 = ?",
    )
    .bind(description)
    .bind(described_at)
    .bind(sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// Returns the cached on-demand transcription of a blob, if it has one.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn blob_transcription(
    pool: &SqlitePool,
    sha256: &str,
) -> Result<Option<String>, sqlx::Error> {
    let found: Option<String> =
        sqlx::query_scalar("SELECT transcription FROM chat_media_blobs WHERE sha256 = ?")
            .bind(sha256)
            .fetch_optional(pool)
            .await?;
    Ok(found.filter(|text| !text.trim().is_empty()))
}

/// Stores the transcription of a blob with the time it was produced.
///
/// # Errors
///
/// Returns the SQLite error when the update fails.
pub(crate) async fn set_blob_transcription(
    pool: &SqlitePool,
    sha256: &str,
    transcription: &str,
    transcribed_at: i64,
) -> Result<(), sqlx::Error> {
    let _updated = sqlx::query(
        "UPDATE chat_media_blobs SET transcription = ?, transcribed_at = ? WHERE sha256 = ?",
    )
    .bind(transcription)
    .bind(transcribed_at)
    .bind(sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// Returns the stored size of a blob, if the row exists.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn blob_bytes(
    pool: &SqlitePool,
    sha256: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT bytes FROM chat_media_blobs WHERE sha256 = ?")
        .bind(sha256)
        .fetch_optional(pool)
        .await
}

/// Resolves a binding by a Telegram or a `chat_messages` row message id, or by
/// storage key.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn lookup_binding(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: Option<i64>,
    storage_key: Option<&str>,
) -> Result<Option<StoredChatMedia>, sqlx::Error> {
    let row: Option<(i64, i64, String, String, String, String)> = match (message_id, storage_key) {
        (Some(msg_id), _) => {
            sqlx::query_as(
                "SELECT c.chat_id, c.message_id, c.kind, c.file_id, c.storage_key, COALESCE(b.description, '') \
                 FROM chat_media c \
                 LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
                 WHERE c.chat_id = ? AND (c.message_id = ? OR c.message_id = (SELECT message_id FROM chat_messages WHERE chat_id = ? AND id = ?)) \
                 ORDER BY c.created_at DESC LIMIT 1",
            )
            .bind(chat_id)
            .bind(msg_id)
            .bind(chat_id)
            .bind(msg_id)
            .fetch_optional(pool)
            .await?
        }
        (None, Some(key)) => {
            sqlx::query_as(
                "SELECT c.chat_id, c.message_id, c.kind, c.file_id, c.storage_key, COALESCE(b.description, '') \
                 FROM chat_media c \
                 LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
                 WHERE c.chat_id = ? AND c.storage_key = ? \
                 ORDER BY c.created_at DESC LIMIT 1",
            )
            .bind(chat_id)
            .bind(key)
            .fetch_optional(pool)
            .await?
        }
        (None, None) => None,
    };
    Ok(row.map(stored_media))
}

/// Resolves a binding by the exact Telegram message id.
///
/// Unlike [`lookup_binding`], the id is never translated through
/// `chat_messages`: the triggering message's id is a Telegram id, while
/// `chat_messages.id` is a global AUTOINCREMENT that drifts away from it.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn lookup_telegram_binding(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i64,
) -> Result<Option<StoredChatMedia>, sqlx::Error> {
    // `(chat_id, message_id)` is the primary key, so at most one row matches.
    let row: Option<(i64, i64, String, String, String, String)> = sqlx::query_as(
        "SELECT c.chat_id, c.message_id, c.kind, c.file_id, c.storage_key, COALESCE(b.description, '') \
         FROM chat_media c \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE c.chat_id = ? AND c.message_id = ?",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(stored_media))
}

/// Resolves the newest photo or sticker binding of one chat.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn latest_image_binding(
    pool: &SqlitePool,
    chat_id: i64,
) -> Result<Option<StoredChatMedia>, sqlx::Error> {
    // `created_at` is the ingest time: per-message persist tasks run under
    // `garage.concurrency`, so an older photo may be written later. Telegram
    // message ids are the chat's real order and index through the PK.
    let row: Option<(i64, i64, String, String, String, String)> = sqlx::query_as(
        "SELECT c.chat_id, c.message_id, c.kind, c.file_id, c.storage_key, COALESCE(b.description, '') \
         FROM chat_media c \
         LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key \
         WHERE c.chat_id = ? AND c.kind IN ('photo', 'sticker') \
         ORDER BY c.message_id DESC LIMIT 1",
    )
    .bind(chat_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(stored_media))
}

/// Builds a stored media row from the six selected columns.
fn stored_media(
    (chat_id, message_id, kind, file_id, storage_key, desc): (
        i64,
        i64,
        String,
        String,
        String,
        String,
    ),
) -> StoredChatMedia {
    StoredChatMedia {
        chat_id,
        message_id,
        kind,
        file_id,
        storage_key,
        description: (!desc.trim().is_empty()).then_some(desc),
    }
}

/// Replaces the cached Telegram file id of one binding.
///
/// # Errors
///
/// Returns the SQLite error when the update fails.
pub(crate) async fn refresh_binding_file_id(
    pool: &SqlitePool,
    chat_id: i64,
    message_id: i64,
    file_id: &str,
) -> Result<(), sqlx::Error> {
    let _refreshed =
        sqlx::query("UPDATE chat_media SET file_id = ? WHERE chat_id = ? AND message_id = ?")
            .bind(file_id)
            .bind(chat_id)
            .bind(message_id)
            .execute(pool)
            .await?;
    Ok(())
}

/// Reports whether a blob with this sha256 is already stored.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn blob_known(pool: &SqlitePool, sha256: &str) -> Result<bool, sqlx::Error> {
    let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM chat_media_blobs WHERE sha256 = ?")
        .bind(sha256)
        .fetch_optional(pool)
        .await?;
    Ok(found.is_some())
}

/// Inserts a blob row unless the sha256 is already known.
///
/// # Errors
///
/// Returns the SQLite error when the insert fails.
pub(crate) async fn insert_blob(
    pool: &SqlitePool,
    record: &BlobRecord<'_>,
) -> Result<(), sqlx::Error> {
    let _inserted = sqlx::query(
        "INSERT INTO chat_media_blobs (sha256, kind, bytes, created_at) VALUES (?, ?, ?, ?) ON CONFLICT(sha256) DO NOTHING",
    )
    .bind(record.sha256)
    .bind(record.kind)
    .bind(record.bytes)
    .bind(record.created_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Inserts a message-to-blob binding unless the message is already bound.
///
/// # Errors
///
/// Returns the SQLite error when the insert fails.
pub(crate) async fn insert_binding(
    pool: &SqlitePool,
    binding: &MediaBinding<'_>,
    created_at: i64,
) -> Result<(), sqlx::Error> {
    let _bound = sqlx::query(
        "INSERT INTO chat_media (chat_id, message_id, kind, file_unique_id, file_id, storage_key, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(chat_id, message_id) DO NOTHING",
    )
    .bind(binding.chat_id)
    .bind(binding.message_id)
    .bind(binding.kind)
    .bind(binding.file_unique_id)
    .bind(binding.file_id)
    .bind(binding.storage_key)
    .bind(created_at)
    .execute(pool)
    .await?;
    Ok(())
}
