use crate::test_support::*;
use crate::*;
use serde_json::json;

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn an_empty_list_allows_only_the_owner() {
    let (_dir, pool) = test_pool().await;
    let owner = UserId(1);
    let other = UserId(2);
    assert!(
        inline_access::allowed(&pool, owner, owner).await,
        "the owner never needs a row"
    );
    assert!(
        !inline_access::allowed(&pool, other, owner).await,
        "an empty list must fail closed, not spend a model call"
    );

    assert!(inline_access::add(&pool, other).await.unwrap());
    assert!(inline_access::allowed(&pool, other, owner).await);
    assert!(
        !inline_access::add(&pool, other).await.unwrap(),
        "adding the same id twice reports the existing row"
    );

    assert!(inline_access::remove(&pool, other).await.unwrap());
    assert!(!inline_access::allowed(&pool, other, owner).await);
    assert!(!inline_access::remove(&pool, other).await.unwrap());
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn reset_clears_every_stored_id() {
    let (_dir, pool) = test_pool().await;
    assert!(inline_access::add(&pool, UserId(21)).await.unwrap());
    assert!(inline_access::add(&pool, UserId(22)).await.unwrap());
    assert_eq!(inline_access::list(&pool).await.unwrap().len(), 2);

    assert_eq!(inline_access::reset(&pool).await.unwrap(), 2);
    assert_eq!(inline_access::list(&pool).await.unwrap().len(), 0);
    assert!(!inline_access::allowed(&pool, UserId(21), UserId(1)).await);
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn the_owner_tool_lists_adds_removes_and_clears() {
    let (_dir, pool) = test_pool().await;
    let url = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat_cfg = ChatConfig::new(
        url.clone(),
        "key".into(),
        "model".into(),
        url,
        SearchProvider::DuckDuckGo,
        None,
    );
    let stickers = StickerReplies::for_tests();
    let catalog = StickerCatalog::for_tests(&[]);
    let ctx = ToolContext {
        scheduled_run: false,
        chat: &chat_cfg,
        pool: &pool,
        stickers: &stickers,
        catalog: &catalog,
        proposal: None,
        owner: true,
        chat_id: ChatId(-911_010),
        user_id: UserId(1),
        sender_name: "owner",
        username: None,
        message_id: 1,
        reply_user_id: None,
        bot: None,
        progress: None,
        read_url_targets: &[],
        replay_ids: &[],
    };
    let denied = ToolContext {
        scheduled_run: false,
        owner: false,
        ..ctx
    };
    assert!(
        inline_access::run_tool(&json!({"action": "get"}), &denied)
            .await
            .contains("только владельцу")
    );

    assert!(
        inline_access::run_tool(&json!({"action": "add", "user_id": 42_u64}), &ctx)
            .await
            .contains("добавил 42")
    );
    let listed = inline_access::run_tool(&json!({"action": "get"}), &ctx).await;
    assert!(listed.contains("\"total\":1"), "{listed}");
    assert!(
        inline_access::run_tool(&json!({"action": "remove", "user_id": 42_u64}), &ctx)
            .await
            .contains("убрал 42")
    );
    assert!(
        inline_access::run_tool(&json!({"action": "reset"}), &ctx)
            .await
            .contains("уже пуст")
    );
    assert!(
        inline_access::run_tool(&json!({"action": "add"}), &ctx)
            .await
            .contains("нужен user_id")
    );

    for user_id in 1..=501_i64 {
        let _row = sqlx::query("INSERT INTO inline_allowlist (user_id, added_at) VALUES (?, ?)")
            .bind(user_id)
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let long = inline_access::run_tool(&json!({"action": "get"}), &ctx).await;
    let payload = long.split_once("JSON):\n").unwrap().1;
    let value: Value = serde_json::from_str(payload).unwrap();
    assert_eq!(value["count"], 500_i64);
    assert_eq!(
        value["total"], 501_i64,
        "total must count every stored id, not the display page"
    );
    assert_eq!(value["truncated"], true);
}
