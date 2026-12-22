use crate::test_support::*;
use crate::*;
use serde_json::json;

/// Per-chat ids are unique per test: the resolution cache is process-wide and
/// keyed by chat id, exactly like production.
#[tokio::test]
///
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn set_resolve_and_reset_roundtrip_through_the_cache() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-910_001);
    let stored = chat_settings::set(
        &pool,
        chat,
        RouterSettingsUpdate {
            mode: Some(RouterMode::Off),
            min_confidence: Some(0.25_f64),
        },
    )
    .await
    .unwrap();
    assert_eq!(stored.mode, RouterMode::Off);
    assert_eq!(stored.min_confidence, 0.25_f64);
    assert_eq!(router_settings(&pool, chat).await, stored);

    // The write path refreshed the cache, so a row edited behind the bot's back
    // is invisible until the TTL expires or the entry is invalidated.
    let _updated =
        sqlx::query("UPDATE chat_settings SET router_min_confidence = 0.75 WHERE chat_id = ?")
            .bind(chat.0)
            .execute(&pool)
            .await
            .unwrap();
    assert_eq!(
        router_settings(&pool, chat).await.min_confidence,
        0.25_f64,
        "a cached chat must not pay for a SQLite read per message"
    );

    chat_prefs::set(&pool, chat, true).await.unwrap();
    assert!(chat_settings::reset(&pool, chat).await.unwrap());
    assert_eq!(
        router_settings(&pool, chat).await,
        ChatRouterSettings::global(),
        "reset must drop the cached override at once"
    );
    assert!(
        chat_prefs::stored(&pool, chat).await.unwrap().is_none(),
        "the shared reset path must clear the thinking-stub override too"
    );
    assert!(
        !chat_settings::reset(&pool, chat).await.unwrap(),
        "a second reset reports that no override existed"
    );
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn a_garbage_row_falls_back_to_the_global_section() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-910_002);
    let _inserted = sqlx::query(
        "INSERT INTO chat_settings (chat_id, router_mode, router_min_confidence) VALUES (?, ?, ?)",
    )
    .bind(chat.0)
    .bind("wat")
    .bind(7.5_f64)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        router_settings(&pool, chat).await,
        ChatRouterSettings::global(),
        "an unknown mode and an out-of-range threshold must not disable the chat"
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn validation_refuses_jev_without_a_client_and_bad_thresholds() {
    let jev = RouterSettingsUpdate {
        mode: Some(RouterMode::Jev),
        min_confidence: None,
    };
    assert!(jev.validate(false).is_err());
    jev.validate(true).unwrap();

    for bad in [1.5_f64, -0.1_f64, f64::NAN, f64::INFINITY] {
        let update = RouterSettingsUpdate {
            mode: None,
            min_confidence: Some(bad),
        };
        assert!(update.validate(true).is_err(), "{bad}");
    }
    RouterSettingsUpdate::default().validate(true).unwrap();
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn set_refuses_invalid_values_and_an_empty_update() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-910_003);
    let out_of_range = chat_settings::set(
        &pool,
        chat,
        RouterSettingsUpdate {
            mode: None,
            min_confidence: Some(2.0_f64),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(out_of_range, SettingsError::Refused(_)));

    let empty = chat_settings::set(&pool, chat, RouterSettingsUpdate::default())
        .await
        .unwrap_err();
    assert!(matches!(empty, SettingsError::Refused(_)));
    assert!(chat_router_row(&pool, chat).await.unwrap().is_none());
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn owner_tool_gets_sets_and_resets_the_current_chat() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-910_004);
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
        chat_id: chat,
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

    let read = run_tool(&json!({"action": "get"}), &ctx).await;
    assert!(read.contains("-910004"), "{read}");
    assert!(read.contains("\"per_chat\":false"), "{read}");

    let written = run_tool(
        &json!({"action": "set", "router_mode": "off", "router_min_confidence": 0.3_f64}),
        &ctx,
    )
    .await;
    assert!(written.contains("порог 0.3"), "{written}");

    let read_after_set = run_tool(&json!({"action": "get"}), &ctx).await;
    assert!(
        read_after_set.contains("\"per_chat\":true"),
        "{read_after_set}"
    );
    assert!(
        read_after_set.contains("\"router_min_confidence\":0.3"),
        "{read_after_set}"
    );

    let reset = run_tool(&json!({"action": "reset"}), &ctx).await;
    assert!(reset.contains("сбросил"), "{reset}");
    let again = run_tool(&json!({"action": "reset"}), &ctx).await;
    assert!(again.contains("не было"), "{again}");

    let stub_set = run_tool(&json!({"action": "set", "thinking_stub": true}), &ctx).await;
    assert!(stub_set.contains("включена"), "{stub_set}");
    let read_stub = run_tool(&json!({"action": "get"}), &ctx).await;
    assert!(read_stub.contains("\"thinking_stub\":true"), "{read_stub}");
    assert!(
        read_stub.contains("\"per_chat\":true"),
        "a chat with only a stub override still has per-chat settings: {read_stub}"
    );
    let stub_reset = run_tool(&json!({"action": "reset"}), &ctx).await;
    assert!(stub_reset.contains("сбросил"), "{stub_reset}");
    let read_default = run_tool(&json!({"action": "get"}), &ctx).await;
    assert!(
        read_default.contains(&format!(
            "\"thinking_stub\":{}",
            config().chat.thinking_stub
        )),
        "{read_default}"
    );

    let empty_set = run_tool(&json!({"action": "set"}), &ctx).await;
    assert!(empty_set.contains("thinking_stub"), "{empty_set}");

    let bad_action = run_tool(&json!({"action": "wat"}), &ctx).await;
    assert!(bad_action.contains("get, set или reset"), "{bad_action}");
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn list_reports_stored_overrides() {
    let (_dir, pool) = test_pool().await;
    for (chat, confidence) in [(ChatId(-910_005), 0.2_f64), (ChatId(-910_006), 0.4_f64)] {
        let _stored = chat_settings::set(
            &pool,
            chat,
            RouterSettingsUpdate {
                mode: Some(RouterMode::Off),
                min_confidence: Some(confidence),
            },
        )
        .await
        .unwrap();
    }
    let rows = chat_admin::list_chat_overviews(&pool).await.unwrap();
    let seen: Vec<(i64, f64)> = rows
        .iter()
        .map(|row| (row.chat_id, row.router.min_confidence))
        .collect();
    assert!(seen.contains(&(-910_005, 0.2_f64)), "{seen:?}");
    assert!(seen.contains(&(-910_006, 0.4_f64)), "{seen:?}");
}

#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn a_stored_row_overrides_the_global_mode_and_threshold() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-910_008);
    let _inserted = sqlx::query(
        "INSERT INTO chat_settings (chat_id, router_mode, router_min_confidence) VALUES (?, ?, ?)",
    )
    .bind(chat.0)
    .bind("jev")
    .bind(0.5_f64)
    .execute(&pool)
    .await
    .unwrap();

    let settings = router_settings(&pool, chat).await;
    assert_eq!(settings.mode, RouterMode::Jev);
    assert_eq!(settings.min_confidence, 0.5_f64);
    assert_ne!(
        settings,
        ChatRouterSettings::global(),
        "a stored row must be able to differ from the global [router] section"
    );
}
