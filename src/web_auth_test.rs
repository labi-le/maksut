use crate::test_support::test_pool;
use crate::web_auth::{
    PasswordError, change, configured, create_session, delete_other_sessions, delete_session,
    session_valid, set_initial, verify,
};
use sqlx::sqlite::SqliteQueryResult;

/// Password used across the happy paths.
const PASSWORD: &str = "correct horse battery";
/// A second valid password, long enough for `change`.
const OTHER: &str = "другой надёжный пароль";

/// Setup stores a hash once and refuses a second attempt.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn setup_works_once_and_refuses_a_second_time() {
    let (_dir, pool) = test_pool().await;
    assert!(!configured(&pool).await.unwrap());
    set_initial(&pool, PASSWORD).await.unwrap();
    assert!(configured(&pool).await.unwrap());
    assert_eq!(
        set_initial(&pool, OTHER).await,
        Err(PasswordError::AlreadyConfigured)
    );
    assert!(verify(&pool, PASSWORD).await.unwrap());
    assert!(!verify(&pool, OTHER).await.unwrap());
}

/// Verification fails for a wrong password and before setup.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn verify_rejects_wrong_password_and_missing_setup() {
    let (_dir, pool) = test_pool().await;
    assert!(!verify(&pool, PASSWORD).await.unwrap());
    set_initial(&pool, PASSWORD).await.unwrap();
    assert!(!verify(&pool, "неверный пароль!").await.unwrap());
    assert!(verify(&pool, PASSWORD).await.unwrap());
}

/// A change requires the current password and invalidates the old one.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn change_requires_the_current_password() {
    let (_dir, pool) = test_pool().await;
    assert_eq!(
        change(&pool, PASSWORD, OTHER).await,
        Err(PasswordError::NotConfigured)
    );
    set_initial(&pool, PASSWORD).await.unwrap();
    assert_eq!(
        change(&pool, OTHER, "совсем новый пароль").await,
        Err(PasswordError::Wrong)
    );
    assert!(verify(&pool, PASSWORD).await.unwrap());
    change(&pool, PASSWORD, OTHER).await.unwrap();
    assert!(!verify(&pool, PASSWORD).await.unwrap());
    assert!(verify(&pool, OTHER).await.unwrap());
}

/// Passwords outside the accepted length range are refused.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn refuses_passwords_outside_the_length_range() {
    let (_dir, pool) = test_pool().await;
    assert_eq!(
        set_initial(&pool, "short").await,
        Err(PasswordError::TooShort)
    );
    assert!(!configured(&pool).await.unwrap());
    let long = "a".repeat(257);
    assert_eq!(
        set_initial(&pool, long.as_str()).await,
        Err(PasswordError::TooLong)
    );
    set_initial(&pool, PASSWORD).await.unwrap();
    assert_eq!(
        change(&pool, PASSWORD, "short").await,
        Err(PasswordError::TooShort)
    );
    assert_eq!(
        change(&pool, PASSWORD, long.as_str()).await,
        Err(PasswordError::TooLong)
    );
    assert!(verify(&pool, PASSWORD).await.unwrap());
}

/// The database keeps a `SHA-256` digest, never the token itself.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn session_token_is_stored_only_as_sha256() {
    let (_dir, pool) = test_pool().await;
    let token = create_session(&pool, 3600).await.unwrap();
    assert_eq!(token.len(), 64);
    assert!(token.chars().all(|character| character.is_ascii_hexdigit()));
    let stored: String = sqlx::query_scalar("SELECT token_hash FROM web_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored.len(), 64);
    assert!(
        stored
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
    assert_ne!(stored, token);
    assert!(session_valid(&pool, &token).await.unwrap());
}

/// An expired session is rejected and its row is removed.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn expired_session_is_rejected_and_pruned() {
    let (_dir, pool) = test_pool().await;
    let token = create_session(&pool, 3600).await.unwrap();
    let _expired: SqliteQueryResult = sqlx::query("UPDATE web_sessions SET expires_at = 0")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!session_valid(&pool, &token).await.unwrap());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM web_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

/// Deleting one session leaves the others alive.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn delete_session_removes_only_that_token() {
    let (_dir, pool) = test_pool().await;
    let first = create_session(&pool, 3600).await.unwrap();
    let second = create_session(&pool, 3600).await.unwrap();
    delete_session(&pool, &first).await.unwrap();
    assert!(!session_valid(&pool, &first).await.unwrap());
    assert!(session_valid(&pool, &second).await.unwrap());
}

/// Deleting the other sessions keeps only the named token.
///
/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn delete_other_sessions_keeps_only_the_named_token() {
    let (_dir, pool) = test_pool().await;
    let kept = create_session(&pool, 3600).await.unwrap();
    let other = create_session(&pool, 3600).await.unwrap();
    delete_other_sessions(&pool, &kept).await.unwrap();
    assert!(session_valid(&pool, &kept).await.unwrap());
    assert!(!session_valid(&pool, &other).await.unwrap());
}
