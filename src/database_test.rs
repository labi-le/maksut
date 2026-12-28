use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

async fn raw_sqlite_pool(url: &str) -> SqlitePool {
    let options = SqliteConnectOptions::from_str(url)
        .unwrap()
        .create_if_missing(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

async fn dialogue_column_notnull(pool: &SqlitePool, name: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT \"notnull\" FROM pragma_table_info('chat_messages') WHERE name = ?")
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn chat_message_indexes(pool: &SqlitePool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'chat_messages'",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A group toggle persists across reopening the database.
///
/// # Panics
///
/// Panics when the database cannot be opened or a toggle does not round-trip.
#[tokio::test]
async fn group_toggle_survives_reopening_database() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("state.db").display());
    let pool = open_database(&url).await.unwrap();
    let chat = ChatId(-100_123);
    assert!(!group_enabled(&pool, chat).await.unwrap());
    set_group_enabled(&pool, chat, true).await.unwrap();
    pool.close().await;
    let reopened_pool = open_database(&url).await.unwrap();
    assert!(group_enabled(&reopened_pool, chat).await.unwrap());
    set_group_enabled(&reopened_pool, chat, false)
        .await
        .unwrap();
    assert!(!group_enabled(&reopened_pool, chat).await.unwrap());
}

/// Chat router rows round-trip and delete.
///
/// # Panics
///
/// Panics when a router row does not round-trip or the delete result differs.
#[tokio::test]
async fn chat_router_rows_roundtrip_and_delete() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-100_456);
    assert!(chat_router_row(&pool, chat).await.unwrap().is_none());

    set_chat_router_row(&pool, chat, "jev", 0.42).await.unwrap();
    assert_eq!(
        chat_router_row(&pool, chat).await.unwrap(),
        Some(("jev".to_owned(), 0.42_f64))
    );
    assert!(delete_chat_router_row(&pool, chat).await.unwrap());
    assert!(!delete_chat_router_row(&pool, chat).await.unwrap());
    assert!(chat_router_row(&pool, chat).await.unwrap().is_none());
}

/// Fresh databases carry both dialogue link columns as nullable.
///
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn fresh_chat_messages_have_nullable_dialogue_columns() {
    let (_dir, pool) = test_pool().await;
    for column in ["reply_to_message_id", "trigger_message_id"] {
        assert_eq!(
            dialogue_column_notnull(&pool, column).await,
            Some(0),
            "{column}"
        );
    }
    let indexes = chat_message_indexes(&pool).await;
    assert!(
        indexes.iter().any(|name| name == "chat_messages_lookup"),
        "{indexes:?}"
    );
}

/// Legacy rows and indexes survive the dialogue migration and a restart, and
/// new links persist across that restart.
///
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn legacy_chat_messages_migrate_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("state.db").display());
    let legacy = raw_sqlite_pool(&url).await;
    let _: SqliteQueryResult = sqlx::query(
        "CREATE TABLE chat_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, author_name TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), text TEXT NOT NULL, message_id INTEGER, flags INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, compacted_at INTEGER, thread_id INTEGER)",
    )
    .execute(&legacy)
    .await
    .unwrap();
    let _: SqliteQueryResult =
        sqlx::query("CREATE INDEX legacy_dialogue_marker ON chat_messages(created_at)")
            .execute(&legacy)
            .await
            .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "CREATE INDEX chat_messages_lookup ON chat_messages(chat_id, compacted_at, id)",
    )
    .execute(&legacy)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) VALUES (7, -100_1, 10, 'old', 'user', 'старое', 70, 6, 1_700_000_000, NULL, 55), (19, -100_1, 0, 'максут', 'assistant', 'ответ', 80, 4, 1_700_000_001, 1_700_000_002, NULL)",
    )
    .execute(&legacy)
    .await
    .unwrap();
    legacy.close().await;

    let pool = open_database(&url).await.unwrap();
    for column in ["reply_to_message_id", "trigger_message_id"] {
        assert_eq!(
            dialogue_column_notnull(&pool, column).await,
            Some(0),
            "{column}"
        );
    }
    type LegacyRow = (
        i64,
        i64,
        i64,
        String,
        String,
        String,
        Option<i64>,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
    );
    let rows: Vec<LegacyRow> = sqlx::query_as(
        "SELECT id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id FROM chat_messages ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                7,
                -100_1,
                10,
                "old".to_owned(),
                "user".to_owned(),
                "старое".to_owned(),
                Some(70),
                6,
                1_700_000_000,
                None,
                Some(55),
            ),
            (
                19,
                -100_1,
                0,
                "максут".to_owned(),
                "assistant".to_owned(),
                "ответ".to_owned(),
                Some(80),
                4,
                1_700_000_001,
                Some(1_700_000_002),
                None,
            ),
        ]
    );
    let links: Vec<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT id, reply_to_message_id, trigger_message_id FROM chat_messages ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(links, vec![(7, None, None), (19, None, None)]);
    let indexes = chat_message_indexes(&pool).await;
    for name in [
        "legacy_dialogue_marker",
        "chat_messages_lookup",
        "chat_messages_chat_id",
        "chat_messages_telegram_lookup",
        "chat_messages_selector_eligible",
        "chat_messages_recall_authors",
        "chat_messages_router_window",
    ] {
        assert!(
            indexes.iter().any(|index| index == name),
            "missing index {name}: {indexes:?}"
        );
    }
    record_message(
        &pool,
        RecordMessage::new(ChatId(-100_1), 10, "new", "user", "новое")
            .with_message_id(Some(90_i32))
            .with_thread_id(Some(55))
            .with_flags(2)
            .with_dialogue_links(Some(70_i32), Some(71_i32)),
    )
    .await
    .unwrap();
    pool.close().await;

    let reopened = open_database(&url).await.unwrap();
    for column in ["reply_to_message_id", "trigger_message_id"] {
        assert_eq!(
            dialogue_column_notnull(&reopened, column).await,
            Some(0),
            "{column}"
        );
    }
    let linked: (Option<i64>, Option<i64>, Option<i64>, i64, Option<i64>, String) = sqlx::query_as(
        "SELECT reply_to_message_id, trigger_message_id, thread_id, flags, message_id, text FROM chat_messages WHERE chat_id = ? AND message_id = ?",
    )
    .bind(-100_1_i64)
    .bind(90_i64)
    .fetch_one(&reopened)
    .await
    .unwrap();
    assert_eq!(
        linked,
        (
            Some(70),
            Some(71),
            Some(55),
            2,
            Some(90),
            "новое".to_owned()
        )
    );
    let historical: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages WHERE id IN (7, 19) AND reply_to_message_id IS NULL AND trigger_message_id IS NULL",
    )
    .fetch_one(&reopened)
    .await
    .unwrap();
    assert_eq!(historical, 2);
}

/// Each missing dialogue column is added without touching an existing one.
///
/// # Panics
///
/// Panics when a fixture or assertion fails.
#[tokio::test]
async fn partial_dialogue_columns_are_added_independently() {
    for present in ["reply_to_message_id", "trigger_message_id"] {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("state.db").display());
        let raw = raw_sqlite_pool(&url).await;
        let create = format!(
            "CREATE TABLE chat_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, author_name TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), text TEXT NOT NULL, message_id INTEGER, flags INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, compacted_at INTEGER, thread_id INTEGER, {present} INTEGER)"
        );
        let _: SqliteQueryResult = sqlx::query(sqlx::AssertSqlSafe(create))
            .execute(&raw)
            .await
            .unwrap();
        let insert = format!(
            "INSERT INTO chat_messages (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id, {present}) VALUES (3, -100_2, 10, 'old', 'user', 'частично', 30, 1, 1_700_000_000, NULL, 7, 444)"
        );
        let _: SqliteQueryResult = sqlx::query(sqlx::AssertSqlSafe(insert))
            .execute(&raw)
            .await
            .unwrap();
        raw.close().await;

        for reopen in 0..2 {
            let pool = open_database(&url).await.unwrap();
            for column in ["reply_to_message_id", "trigger_message_id"] {
                assert_eq!(
                    dialogue_column_notnull(&pool, column).await,
                    Some(0),
                    "{column} reopen={reopen}"
                );
            }
            let reply: Option<i64> =
                sqlx::query_scalar("SELECT reply_to_message_id FROM chat_messages WHERE id = 3")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let trigger: Option<i64> =
                sqlx::query_scalar("SELECT trigger_message_id FROM chat_messages WHERE id = 3")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let expected = if present == "reply_to_message_id" {
                (Some(444), None)
            } else {
                (None, Some(444))
            };
            assert_eq!((reply, trigger), expected, "reopen={reopen}");
            pool.close().await;
        }
    }
}
