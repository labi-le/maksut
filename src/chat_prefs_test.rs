use crate::test_support::*;
use crate::*;

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn stored_override_wins_and_reset_returns_to_the_default() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-911_001);
    let default = config().chat.thinking_stub;
    assert_eq!(chat_prefs::thinking_stub(&pool, chat).await, default);

    chat_prefs::set(&pool, chat, !default).await.unwrap();
    assert_eq!(
        chat_prefs::thinking_stub(&pool, chat).await,
        !default,
        "a stored per-chat row must override the global default"
    );
    assert_eq!(
        chat_prefs::stored(&pool, chat).await.unwrap(),
        Some(!default)
    );

    // The write path refreshed the cache, so a row edited behind the bot's back
    // is invisible until the TTL expires or the entry is invalidated.
    let _updated = sqlx::query("UPDATE chat_prefs SET thinking_stub = ? WHERE chat_id = ?")
        .bind(i64::from(default))
        .bind(chat.0)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        chat_prefs::thinking_stub(&pool, chat).await,
        !default,
        "a cached chat must not pay for a SQLite read per message"
    );

    assert!(chat_prefs::reset(&pool, chat).await.unwrap());
    assert_eq!(chat_prefs::thinking_stub(&pool, chat).await, default);
    assert!(
        !chat_prefs::reset(&pool, chat).await.unwrap(),
        "a second reset reports that no override existed"
    );
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn separate_chats_do_not_share_the_flag() {
    let (_dir, pool) = test_pool().await;
    let enabled = ChatId(-911_002);
    let untouched = ChatId(-911_003);
    chat_prefs::set(&pool, enabled, true).await.unwrap();
    assert!(chat_prefs::thinking_stub(&pool, enabled).await);
    assert_eq!(
        chat_prefs::thinking_stub(&pool, untouched).await,
        config().chat.thinking_stub
    );
}
