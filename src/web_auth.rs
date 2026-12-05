//! Password authentication backed by `Argon2id` hashes and opaque sessions.

use crate::media_cache::hex_lower;
use crate::*;
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher as _, PasswordVerifier as _};
use sha2::{Digest as _, Sha256};
use sqlx::sqlite::SqliteQueryResult;
use std::io;

/// Shortest password accepted.
const PASSWORD_MIN_CHARS: usize = 10;
/// Longest password accepted.
const PASSWORD_MAX_CHARS: usize = 256;
/// `CSPRNG` bytes behind one session token.
const SESSION_TOKEN_BYTES: usize = 32;

/// Why a password change was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PasswordError {
    /// The new password is shorter than the minimum.
    TooShort,
    /// The new password is longer than the maximum.
    TooLong,
    /// The current password did not match the stored hash.
    Wrong,
    /// No password has been set yet.
    NotConfigured,
    /// A password has already been set.
    AlreadyConfigured,
    /// The password store could not be read or written.
    Storage,
}

impl PasswordError {
    /// Returns the visitor-facing message for this refusal.
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::TooShort => "Пароль должен быть не короче 10 символов",
            Self::TooLong => "Пароль должен быть не длиннее 256 символов",
            Self::Wrong => "Неверный пароль",
            Self::NotConfigured => "Пароль ещё не задан",
            Self::AlreadyConfigured => "Пароль уже задан",
            Self::Storage => "Не удалось сохранить пароль",
        }
    }
}

/// Reports whether a password hash exists.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn configured(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM web_auth WHERE id = 1")
        .fetch_one(pool)
        .await?;
    Ok(count > 0)
}

/// Sets the first password, refusing once a hash exists.
///
/// # Errors
///
/// Returns [`PasswordError::TooShort`] or [`PasswordError::TooLong`] outside
/// `10..=256` characters, [`PasswordError::AlreadyConfigured`] when a hash is
/// already stored, and [`PasswordError::Storage`] on a database failure.
pub(crate) async fn set_initial(pool: &SqlitePool, password: &str) -> Result<(), PasswordError> {
    check_length(password)?;
    if configured(pool)
        .await
        .map_err(|error| storage_error(&error))?
    {
        return Err(PasswordError::AlreadyConfigured);
    }
    let hash = hash_password(password)?;
    let inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO web_auth (id, password_hash, updated_at) VALUES (1, ?, ?) \
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(hash)
    .bind(now_secs())
    .execute(pool)
    .await
    .map_err(|error| storage_error(&error))?;
    if inserted.rows_affected() == 0 {
        return Err(PasswordError::AlreadyConfigured);
    }
    Ok(())
}

/// Replaces the password after checking the current one.
///
/// # Errors
///
/// Returns [`PasswordError::NotConfigured`] when no hash exists,
/// [`PasswordError::Wrong`] when `current` does not match, the length variants
/// for a bad `new`, and [`PasswordError::Storage`] on a database failure.
pub(crate) async fn change(
    pool: &SqlitePool,
    current: &str,
    new: &str,
) -> Result<(), PasswordError> {
    let Some(hash) = stored_hash(pool)
        .await
        .map_err(|error| storage_error(&error))?
    else {
        return Err(PasswordError::NotConfigured);
    };
    let parsed = PasswordHash::new(&hash).map_err(|error| {
        tracing::error!(%error, "stored password hash is malformed");
        PasswordError::Storage
    })?;
    if Argon2::default()
        .verify_password(current.as_bytes(), &parsed)
        .is_err()
    {
        return Err(PasswordError::Wrong);
    }
    check_length(new)?;
    let new_hash = hash_password(new)?;
    let _: SqliteQueryResult =
        sqlx::query("UPDATE web_auth SET password_hash = ?, updated_at = ? WHERE id = 1")
            .bind(new_hash)
            .bind(now_secs())
            .execute(pool)
            .await
            .map_err(|error| storage_error(&error))?;
    Ok(())
}

/// Checks `password` against the stored hash; unset means no match.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
pub(crate) async fn verify(pool: &SqlitePool, password: &str) -> Result<bool, sqlx::Error> {
    let Some(hash) = stored_hash(pool).await? else {
        return Ok(false);
    };
    let Ok(parsed) = PasswordHash::new(&hash) else {
        tracing::warn!("stored password hash is malformed");
        return Ok(false);
    };
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// Creates a session and returns its token; only the digest is stored.
///
/// # Errors
///
/// Returns an error when the token cannot be generated or the row cannot be
/// written.
pub(crate) async fn create_session(
    pool: &SqlitePool,
    ttl_secs: u64,
) -> Result<String, sqlx::Error> {
    let token = random_token_hex()?;
    let token_hash = token_digest(&token);
    let now = now_secs();
    let expires_at = i64::try_from(ttl_secs).map_or(i64::MAX, |ttl| now.saturating_add(ttl));
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO web_sessions (token_hash, created_at, expires_at) VALUES (?, ?, ?)",
    )
    .bind(&token_hash)
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(token)
}

/// Reports whether `token` names a live session, pruning it when expired.
///
/// # Errors
///
/// Returns the SQLite error when the row cannot be read or deleted.
pub(crate) async fn session_valid(pool: &SqlitePool, token: &str) -> Result<bool, sqlx::Error> {
    let token_hash = token_digest(token);
    let stored_expiry: Option<i64> =
        sqlx::query_scalar("SELECT expires_at FROM web_sessions WHERE token_hash = ?")
            .bind(&token_hash)
            .fetch_optional(pool)
            .await?;
    match stored_expiry {
        None => Ok(false),
        Some(expires_at) if expires_at <= now_secs() => {
            delete_token_hash(pool, &token_hash).await?;
            Ok(false)
        }
        Some(_) => Ok(true),
    }
}

/// Deletes the session named by `token`.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
pub(crate) async fn delete_session(pool: &SqlitePool, token: &str) -> Result<(), sqlx::Error> {
    delete_token_hash(pool, &token_digest(token)).await
}

/// Deletes every session except the one named by `keep`.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
pub(crate) async fn delete_other_sessions(
    pool: &SqlitePool,
    keep: &str,
) -> Result<(), sqlx::Error> {
    let token_hash = token_digest(keep);
    let _: SqliteQueryResult = sqlx::query("DELETE FROM web_sessions WHERE token_hash <> ?")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Returns the stored `PHC` string, or `None` when no password is set.
///
/// # Errors
///
/// Returns the SQLite error when the lookup fails.
async fn stored_hash(pool: &SqlitePool) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT password_hash FROM web_auth WHERE id = 1")
        .fetch_optional(pool)
        .await
}

/// Rejects passwords outside the accepted length range.
///
/// # Errors
///
/// Returns [`PasswordError::TooShort`] or [`PasswordError::TooLong`].
fn check_length(password: &str) -> Result<(), PasswordError> {
    let chars = password.chars().count();
    if chars < PASSWORD_MIN_CHARS {
        return Err(PasswordError::TooShort);
    }
    if chars > PASSWORD_MAX_CHARS {
        return Err(PasswordError::TooLong);
    }
    Ok(())
}

/// Hashes `password` with `Argon2id` and a fresh random salt.
///
/// # Errors
///
/// Returns [`PasswordError::Storage`] when hashing fails.
fn hash_password(password: &str) -> Result<String, PasswordError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| {
            tracing::error!(%error, "password hash failed");
            PasswordError::Storage
        })
}

/// Logs and classifies a store failure without leaking row data.
fn storage_error(error: &sqlx::Error) -> PasswordError {
    tracing::error!(%error, "password store operation failed");
    PasswordError::Storage
}

/// Generates a fresh session token as lowercase hex.
///
/// # Errors
///
/// Returns an error when the system random source fails.
fn random_token_hex() -> Result<String, sqlx::Error> {
    let mut bytes = [0_u8; SESSION_TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "session token generation failed");
        sqlx::Error::Io(io::Error::other("session token RNG failure"))
    })?;
    Ok(hex_lower(&bytes))
}

/// Returns the `SHA-256` hex digest that stands in for a token in storage.
fn token_digest(token: &str) -> String {
    hex_lower(&Sha256::digest(token.as_bytes()))
}

/// Deletes the row whose digest is `token_hash`.
///
/// # Errors
///
/// Returns the SQLite error when the delete fails.
async fn delete_token_hash(pool: &SqlitePool, token_hash: &str) -> Result<(), sqlx::Error> {
    let _: SqliteQueryResult = sqlx::query("DELETE FROM web_sessions WHERE token_hash = ?")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Returns the current Unix time in whole seconds.
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}
