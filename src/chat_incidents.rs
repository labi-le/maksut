//! Runtime incidents the chat pipeline can observe but not explain from
//! stored messages alone.
//!
//! Rows carry only a stable kind, an enum or numeric detail, and one value, so
//! user text, URLs with query strings, and provider bodies never reach the
//! table. The daily chat audit reads the window and turns recurring kinds into
//! GitHub issues.

use crate::*;

/// Retention window for incident rows.
const RETENTION_SECS: i64 = 30 * 86_400;
/// Hard cap on stored incident rows.
const MAX_ROWS: i64 = 50_000;
/// Kinds listed in one digest; anything beyond this is still counted.
const MAX_KINDS: i64 = 32;
/// Examples kept per kind.
const EXAMPLES_PER_KIND: i64 = 3;

/// One incident write.
pub(crate) struct Incident<'write> {
    /// Chat where the failure happened.
    pub chat_id: i64,
    /// Telegram message that triggered the turn.
    pub message_id: i32,
    /// Stable kind, for example `empty_reply`.
    pub kind: &'write str,
    /// Enum or numeric detail without user text.
    pub detail: &'write str,
    /// Status, duration, or size attached to the incident.
    pub value: i64,
}

/// One example row attached to a kind summary.
pub(crate) struct IncidentExample {
    /// Telegram message id.
    pub message_id: i64,
    /// Unix seconds when the incident was recorded.
    pub created_at: i64,
    /// Stored enum or numeric detail.
    pub detail: String,
}

/// Counts and examples for one incident kind.
pub(crate) struct IncidentGroup {
    /// Stable kind.
    pub kind: String,
    /// Rows in the audit window.
    pub count: i64,
    /// Newest examples, at most [`EXAMPLES_PER_KIND`].
    pub examples: Vec<IncidentExample>,
}

/// Stores one incident, logging but never failing the chat path.
pub(crate) async fn record(pool: &SqlitePool, incident: Incident<'_>) {
    let result = sqlx::query(
        "INSERT INTO chat_incidents (chat_id, message_id, created_at, kind, detail, value) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(incident.chat_id)
    .bind(i64::from(incident.message_id))
    .bind(unix_now())
    .bind(incident.kind)
    .bind(incident.detail)
    .bind(incident.value)
    .execute(pool)
    .await;
    if let Err(error) = result {
        tracing::warn!(kind = incident.kind, %error, "chat incident write failed");
    }
}

/// Groups one chat's incidents since `since` for the digest.
///
/// # Errors
///
/// Returns the SQLite error when either query fails.
pub(crate) async fn summary(
    pool: &SqlitePool,
    chat_id: i64,
    since: i64,
) -> Result<Vec<IncidentGroup>, sqlx::Error> {
    let kinds: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind, COUNT(*) FROM chat_incidents \
         WHERE chat_id = ? AND created_at >= ? \
         GROUP BY kind ORDER BY COUNT(*) DESC, kind LIMIT ?",
    )
    .bind(chat_id)
    .bind(since)
    .bind(MAX_KINDS)
    .fetch_all(pool)
    .await?;
    let mut groups = Vec::with_capacity(kinds.len());
    for (kind, count) in kinds {
        let examples: Vec<(i64, i64, String)> = sqlx::query_as(
            "SELECT message_id, created_at, detail FROM chat_incidents \
             WHERE chat_id = ? AND created_at >= ? AND kind = ? \
             ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(chat_id)
        .bind(since)
        .bind(&kind)
        .bind(EXAMPLES_PER_KIND)
        .fetch_all(pool)
        .await?;
        groups.push(IncidentGroup {
            kind,
            count,
            examples: examples
                .into_iter()
                .map(|(message_id, created_at, detail)| IncidentExample {
                    message_id,
                    created_at,
                    detail,
                })
                .collect(),
        });
    }
    Ok(groups)
}

/// Deletes rows older than the retention window and rows above the cap.
///
/// # Errors
///
/// Returns the SQLite error when a delete fails.
pub(crate) async fn purge(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let cutoff = unix_now().saturating_sub(RETENTION_SECS);
    let _expired = sqlx::query("DELETE FROM chat_incidents WHERE created_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await?;
    let _overflow = sqlx::query(
        "DELETE FROM chat_incidents WHERE id NOT IN \
         (SELECT id FROM chat_incidents ORDER BY id DESC LIMIT ?)",
    )
    .bind(MAX_ROWS)
    .execute(pool)
    .await?;
    Ok(())
}
