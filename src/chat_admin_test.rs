//! Owner-facing chat inventory and per-chat memory: what the Mini App reads
//! and the two safe actions it can take.

use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

fn chat(id: i64) -> ChatId {
    ChatId(id)
}

/// A chat known only through messages, a stored router row, or a group toggle
/// still appears once with those columns merged; a summary-only chat stays hidden.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn lists_every_known_chat_once() {
    let (_dir, pool) = test_pool().await;
    let settings_chat = -910_101_i64;
    let message_chat = -910_102_i64;
    let summary_chat = -910_103_i64;
    let named_chat = -910_104_i64;

    remember_chat(&pool, chat(named_chat), "Названный чат", "supergroup")
        .await
        .unwrap();
    set_chat_router_row(&pool, chat(settings_chat), "off", 0.3)
        .await
        .unwrap();
    set_group_enabled(&pool, chat(settings_chat), true)
        .await
        .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(message_chat), 1, "Owner", "user", "привет"),
    )
    .await
    .unwrap();
    let _inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) VALUES (?, 'сводка', 0, 1)",
    )
    .bind(summary_chat)
    .execute(&pool)
    .await
    .unwrap();

    let rows = chat_admin::list_chat_overviews(&pool).await.unwrap();
    let ids: Vec<i64> = rows.iter().map(|row| row.chat_id).collect();
    assert_eq!(ids, vec![named_chat, message_chat, settings_chat]);

    let named = rows.iter().find(|row| row.chat_id == named_chat).unwrap();
    assert_eq!(named.title, "Названный чат");
    assert_eq!(named.kind, "supergroup");
    assert_eq!(named.enabled, Some(false));

    let settings = rows
        .iter()
        .find(|row| row.chat_id == settings_chat)
        .unwrap();
    assert_eq!(settings.enabled, Some(true));
    assert_eq!(settings.router.mode, RouterMode::Off);
    assert!((settings.router.min_confidence - 0.3).abs() < f64::EPSILON);

    let message = rows.iter().find(|row| row.chat_id == message_chat).unwrap();
    assert_eq!(message.messages_total, 1);
    assert_eq!(message.messages_active, 1);
    assert_eq!(message.enabled, Some(false));
}

/// `messages_active` mirrors `load_memory`: flagged rows and compacted rows are
/// not replayed, so they must not be counted as active.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn active_count_excludes_flagged_and_compacted_messages() {
    let (_dir, pool) = test_pool().await;
    let id = -910_106_i64;
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "видно"),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "секрет").with_flags(FLAG_SECRET),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "старое"),
    )
    .await
    .unwrap();
    let _marked = sqlx::query("UPDATE chat_messages SET compacted_at = 1 WHERE text = 'старое'")
        .execute(&pool)
        .await
        .unwrap();
    let rows = chat_admin::list_chat_overviews(&pool).await.unwrap();
    let row = rows.iter().find(|row| row.chat_id == id).unwrap();
    assert_eq!(row.messages_total, 3);
    assert_eq!(row.messages_active, 1);
}

/// A private chat never reports the group toggle.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn private_chats_have_no_group_toggle() {
    let (_dir, pool) = test_pool().await;
    remember_chat(&pool, chat(910_105), "Owner", "private")
        .await
        .unwrap();
    let rows = chat_admin::list_chat_overviews(&pool).await.unwrap();
    assert_eq!(rows[0].enabled, None);
}

/// The chat view expands the flag bitmask newest-first and ignores stored
/// summaries.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn chat_memory_renders_messages_without_summary() {
    let (_dir, pool) = test_pool().await;
    let id = -910_110_i64;
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "первое"),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(id), 2, "Гость", "user", "второе").with_flags(FLAG_SECRET),
    )
    .await
    .unwrap();
    let _inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) VALUES (?, 'старая сводка', 0, 5)",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();

    let view = chat_admin::chat_memory_page(&pool, id, None, chat_admin::MESSAGE_LIMIT)
        .await
        .unwrap();
    let texts: Vec<&str> = view.messages.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(texts, vec!["второе", "первое"]);
    assert_eq!(view.messages[0].flags & FLAG_SECRET, FLAG_SECRET);
}

/// A media binding surfaces the stored kind, mime, description, size, and availability.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn chat_memory_exposes_stored_media() {
    let (_dir, pool) = test_pool().await;
    let id = -910_113_i64;
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "[вложение]")
            .with_message_id(Some(120_i32)),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "просто текст"),
    )
    .await
    .unwrap();
    let key = "a".repeat(64);
    let _blob: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media_blobs (sha256, kind, bytes, created_at, description, mime) \
         VALUES (?, 'photo', 2048, 1, 'кот на столе', 'image/jpeg')",
    )
    .bind(key.as_str())
    .execute(&pool)
    .await
    .unwrap();
    let _media: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media (chat_id, message_id, kind, file_unique_id, file_id, storage_key, created_at) \
         VALUES (?, 120, 'photo', 'unique', 'file', ?, 1)",
    )
    .bind(id)
    .bind(key.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let view = chat_admin::chat_memory_page(&pool, id, None, chat_admin::MESSAGE_LIMIT)
        .await
        .unwrap();
    let photo = view
        .messages
        .iter()
        .find(|row| row.text == "[вложение]")
        .unwrap();
    let media = photo.media.as_ref().unwrap();
    assert_eq!(media.kind, "photo");
    assert_eq!(media.mime, "image/jpeg");
    assert_eq!(media.description, "кот на столе");
    assert_eq!(media.bytes, 2048);
    assert!(media.available);

    let text = view
        .messages
        .iter()
        .find(|row| row.text == "просто текст")
        .unwrap();
    assert!(text.media.is_none());
}

/// Forgetting one message hides it from replay and leaves the other rows and
/// the transcript intact.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn forget_soft_deletes_one_message() {
    let (_dir, pool) = test_pool().await;
    let id = -910_112_i64;
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "оставить"),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "забыть"),
    )
    .await
    .unwrap();
    let row: i64 = sqlx::query_scalar("SELECT id FROM chat_messages WHERE text = 'забыть'")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(
        chat_admin::forget_chat_message(&pool, id, row)
            .await
            .unwrap(),
        chat_admin::ForgetOutcome::Forgotten
    );
    assert_eq!(
        chat_admin::forget_chat_message(&pool, id, row)
            .await
            .unwrap(),
        chat_admin::ForgetOutcome::AlreadyForgotten
    );
    assert_eq!(
        chat_admin::forget_chat_message(&pool, id, row + 1000)
            .await
            .unwrap(),
        chat_admin::ForgetOutcome::Missing
    );
    let (flags, compacted, text): (i64, Option<i64>, String) =
        sqlx::query_as("SELECT flags, compacted_at, text FROM chat_messages WHERE id = ?")
            .bind(row)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(flags & FLAG_FORGOTTEN, FLAG_FORGOTTEN);
    assert!(compacted.is_some());
    assert_eq!(text, "забыть", "the transcript must survive a forget");
    let other: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_messages WHERE flags = 0")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(other, 1);
}

/// A historically compacted row can be forgotten without deleting its text or
/// overwriting its historical timestamp.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn forget_allows_historically_compacted_message() {
    let (_dir, pool) = test_pool().await;
    let id = -910_115_i64;
    record_message(
        &pool,
        RecordMessage::new(chat(id), 1, "Owner", "user", "вне контекста"),
    )
    .await
    .unwrap();
    let row: i64 = sqlx::query_scalar("SELECT id FROM chat_messages")
        .fetch_one(&pool)
        .await
        .unwrap();
    let _marked = sqlx::query("UPDATE chat_messages SET compacted_at = 12345 WHERE id = ?")
        .bind(row)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        chat_admin::forget_chat_message(&pool, id, row)
            .await
            .unwrap(),
        chat_admin::ForgetOutcome::Forgotten
    );
    let (flags, compacted, text): (i64, Option<i64>, String) =
        sqlx::query_as("SELECT flags, compacted_at, text FROM chat_messages WHERE id = ?")
            .bind(row)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(flags & FLAG_FORGOTTEN, FLAG_FORGOTTEN);
    assert_eq!(compacted, Some(12345));
    assert_eq!(text, "вне контекста");
    assert_eq!(
        chat_admin::forget_chat_message(&pool, id, row)
            .await
            .unwrap(),
        chat_admin::ForgetOutcome::AlreadyForgotten
    );
}

/// Recording a chat updates the title and kind of an existing row without
/// duplicating it.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn remember_chat_upserts_one_row() {
    let (_dir, pool) = test_pool().await;
    remember_chat(&pool, chat(-910_114), "Старое имя", "group")
        .await
        .unwrap();
    remember_chat(&pool, chat(-910_114), "Новое имя", "supergroup")
        .await
        .unwrap();
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT title, kind FROM chats")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![("Новое имя".to_owned(), "supergroup".to_owned())]
    );
}

/// Cursor pagination returns older pages in descending id order.
///
/// # Panics
///
/// Panics when the fixture or an assertion fails.
#[tokio::test]
async fn chat_memory_page_paginates_with_before_id_and_has_more() {
    let (_dir, pool) = test_pool().await;
    let id = -910_116_i64;
    for idx in 1_i32..=5_i32 {
        let text = format!("msg-{idx}");
        record_message(
            &pool,
            RecordMessage::new(chat(id), 1, "Owner", "user", &text),
        )
        .await
        .unwrap();
    }
    let _inserted: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_summaries (chat_id, summary, through_message_id, updated_at) VALUES (?, 'сводка', 0, 5)",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();

    let first = chat_admin::chat_memory_page(&pool, id, None, 2)
        .await
        .unwrap();
    assert!(first.has_more);
    let first_texts: Vec<&str> = first.messages.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(first_texts, vec!["msg-5", "msg-4"]);

    let cursor = first.messages.last().unwrap().id;
    let second = chat_admin::chat_memory_page(&pool, id, Some(cursor), 2)
        .await
        .unwrap();
    assert!(second.has_more);
    let second_texts: Vec<&str> = second
        .messages
        .iter()
        .map(|row| row.text.as_str())
        .collect();
    assert_eq!(second_texts, vec!["msg-3", "msg-2"]);

    let cursor2 = second.messages.last().unwrap().id;
    let third = chat_admin::chat_memory_page(&pool, id, Some(cursor2), 2)
        .await
        .unwrap();
    assert!(!third.has_more);
    let third_texts: Vec<&str> = third.messages.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(third_texts, vec!["msg-1"]);
}
