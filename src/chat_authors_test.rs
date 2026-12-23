use crate::chat_authors::backfill_tick;
use crate::chat_recall_plan::{LOOKUP_AUTHORS_SQL, load_recall_authors};
use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

/// Inserts one canonical message row for trigger and lookup tests.
async fn insert_msg(
    pool: &SqlitePool,
    chat_id: i64,
    author_id: i64,
    author_name: &str,
    role: &str,
    message_id: Option<i64>,
    flags: i64,
) -> i64 {
    let result = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, ?, ?, ?, 'text', ?, ?, 1700000000, NULL)",
    )
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(role)
    .bind(message_id)
    .bind(flags)
    .execute(pool)
    .await
    .unwrap();
    result.last_insert_rowid()
}

/// Reads sorted membership author ids for one chat.
async fn author_ids(pool: &SqlitePool, chat_id: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT author_id FROM chat_authors WHERE chat_id = ? ORDER BY author_id")
        .bind(chat_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Loads lookup author ids plus completeness for one chat.
async fn lookup_ids(pool: &SqlitePool, chat_id: i64, current: i32) -> (Vec<i64>, bool) {
    let lookup = load_recall_authors(pool, ChatId(chat_id), current)
        .await
        .unwrap();
    (
        lookup.authors.iter().map(|author| author.id).collect(),
        lookup.complete,
    )
}

/// Raw lookup row shape returned by `LOOKUP_AUTHORS_SQL`.
type RawLookupRow = (
    i64,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

/// Runs raw `LOOKUP_AUTHORS_SQL` for one chat.
async fn raw_lookup(pool: &SqlitePool, chat_id: i64) -> RawLookupRow {
    let key = format!("chat_authors_backfill:chat:{chat_id}");
    sqlx::query_as(LOOKUP_AUTHORS_SQL)
        .bind(&key)
        .bind(&key)
        .bind(chat_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs bounded ticks until the global backfill completes.
async fn finish_backfill(pool: &SqlitePool) {
    let mut guard = 0_usize;
    loop {
        let tick = backfill_tick(pool).await.unwrap();
        assert!(tick.rows <= 1024, "row bound exceeded: {}", tick.rows);
        assert!(
            tick.bytes <= 16 * 1024,
            "byte bound exceeded: {}",
            tick.bytes
        );
        if tick.complete {
            break;
        }
        guard = guard.saturating_add(1);
        assert!(guard < 50, "backfill did not converge");
    }
}

/// Opens a raw SQLite pool for constructing a legacy schema.
async fn raw_pool(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
        .unwrap()
        .create_if_missing(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

/// Creates a pre-migration database with only the legacy message and meta tables.
async fn legacy_database(path: &Path) -> SqlitePool {
    let pool = raw_pool(path).await;
    for statement in [
        "CREATE TABLE memory_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        "CREATE TABLE chat_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, author_id INTEGER NOT NULL, author_name TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), text TEXT NOT NULL, message_id INTEGER, flags INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, compacted_at INTEGER)",
    ] {
        let _: SqliteQueryResult = sqlx::query(statement).execute(&pool).await.unwrap();
    }
    pool
}

/// Inserts raw legacy rows inside one transaction.
async fn bulk_legacy_rows(pool: &SqlitePool, rows: &[(i64, i64, &str, &str, i64, i64)]) {
    let mut tx = pool.begin().await.unwrap();
    for (chat_id, author_id, author_name, role, flags, message_id) in rows {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (?, ?, ?, ?, 'legacy', ?, ?, 1700000000, NULL)",
        )
        .bind(chat_id)
        .bind(author_id)
        .bind(author_name)
        .bind(role)
        .bind(message_id)
        .bind(flags)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

/// # Panics
///
/// Panics when many messages from few authors overflow identity metadata.
#[tokio::test]
async fn many_messages_from_few_authors_remain_complete() {
    let (_dir, pool) = test_pool().await;
    let mut tx = pool.begin().await.unwrap();
    for index in 0..3000_i64 {
        let author_id = match index.checked_rem(3) {
            Some(0) => 30,
            Some(1) => 10,
            _ => 20,
        };
        let name = match author_id {
            10 => "Аня (@anya)",
            20 => "Борис",
            _ => "Вера (@vera)",
        };
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, 'user', 'text', ?, 0, 1700000000, NULL)",
        )
        .bind(author_id)
        .bind(name)
        .bind(index.saturating_add(1))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![10, 20, 30]);
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(lookup.complete, "three authors must never truncate");
    assert_eq!(
        lookup.authors.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![10, 20, 30]
    );
    assert_eq!(
        lookup.authors.first().and_then(|a| a.handle.as_deref()),
        Some("anya")
    );
}

/// # Panics
///
/// Panics when any membership trigger drifts from the canonical predicate.
#[tokio::test]
async fn triggers_cover_insert_delete_flags_role_author_chat_and_compaction() {
    let (_dir, pool) = test_pool().await;
    let first = insert_msg(&pool, 1, 7, "One", "user", Some(1), 0).await;
    let second = insert_msg(&pool, 1, 7, "One", "user", Some(2), 0).await;
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _assistant = insert_msg(&pool, 1, 7, "One", "assistant", Some(3), 0).await;
    let _zero = insert_msg(&pool, 1, 0, "Zero", "user", Some(4), 0).await;
    let _ignored = insert_msg(&pool, 1, 8, "Ignored", "user", Some(5), FLAG_IGNORED).await;
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_messages WHERE id = ?")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
            .bind(FLAG_FORGOTTEN)
            .bind(second)
            .execute(&pool)
            .await
            .unwrap();
    assert!(author_ids(&pool, 1).await.is_empty());
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET flags = 0 WHERE id = ?")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET role = 'assistant' WHERE id = ?")
            .bind(second)
            .execute(&pool)
            .await
            .unwrap();
    assert!(author_ids(&pool, 1).await.is_empty());
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET role = 'user' WHERE id = ?")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET author_id = 9 WHERE id = ?")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![9]);
    let extra = insert_msg(&pool, 1, 9, "Nine", "user", Some(6), 0).await;
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET chat_id = 2 WHERE id = ?")
        .bind(extra)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(author_ids(&pool, 1).await, vec![9]);
    assert_eq!(author_ids(&pool, 2).await, vec![9]);
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET chat_id = 2 WHERE id = ?")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    assert!(author_ids(&pool, 1).await.is_empty());
    let _: SqliteQueryResult = sqlx::query(
        "UPDATE chat_messages SET compacted_at = 123, author_name = 'Renamed' WHERE id = ?",
    )
    .bind(extra)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(author_ids(&pool, 2).await, vec![9]);
    let lookup = load_recall_authors(&pool, ChatId(2), 0).await.unwrap();
    assert_eq!(
        lookup.authors.first().map(|a| a.name.as_str()),
        Some("Renamed"),
        "rename changes the canonical displayed name without changing membership"
    );
    let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_messages WHERE chat_id = 2")
        .execute(&pool)
        .await
        .unwrap();
    assert!(author_ids(&pool, 2).await.is_empty());
}

/// # Panics
///
/// Panics when current-message, rename, forget, NULL or duplicate rules guess.
#[tokio::test]
async fn rename_forget_current_null_and_duplicate_rules() {
    let (_dir, pool) = test_pool().await;
    let _old = insert_msg(&pool, 1, 7, "Old (@old)", "user", Some(5), 0).await;
    let _new = insert_msg(&pool, 1, 7, "New (@new)", "user", Some(6), 0).await;
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(lookup.complete);
    assert_eq!(lookup.authors.first().unwrap().name, "New");
    assert_eq!(
        lookup.authors.first().unwrap().handle.as_deref(),
        Some("new")
    );
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET author_name = 'Latest (@latest)' WHERE id = ?")
            .bind(_new)
            .execute(&pool)
            .await
            .unwrap();
    let renamed = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert_eq!(renamed.authors.first().unwrap().name, "Latest");
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
            .bind(FLAG_FORGOTTEN)
            .bind(_new)
            .execute(&pool)
            .await
            .unwrap();
    let fallen_back = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(fallen_back.complete);
    assert_eq!(fallen_back.authors.first().unwrap().name, "Old");
    assert_eq!(
        fallen_back.authors.first().unwrap().handle.as_deref(),
        Some("old")
    );

    let _older = insert_msg(&pool, 2, 8, "Second", "user", Some(60), 0).await;
    let _newer = insert_msg(&pool, 2, 8, "Current", "user", Some(77), 0).await;
    let current_second = load_recall_authors(&pool, ChatId(2), 77).await.unwrap();
    assert!(current_second.complete);
    assert_eq!(current_second.authors.first().unwrap().name, "Second");

    let _solo = insert_msg(&pool, 3, 9, "Solo", "user", Some(77), 0).await;
    let omitted = load_recall_authors(&pool, ChatId(3), 77).await.unwrap();
    assert!(omitted.complete);
    assert!(
        omitted.authors.is_empty(),
        "single current message leaves no older identity"
    );

    let _null_older = insert_msg(&pool, 4, 10, "Older", "user", Some(55), 0).await;
    let _null_newest = insert_msg(&pool, 4, 10, "NullNewest", "user", None, 0).await;
    let null_selected = load_recall_authors(&pool, ChatId(4), 77).await.unwrap();
    assert!(null_selected.complete);
    assert_eq!(null_selected.authors.first().unwrap().name, "NullNewest");

    let _dup_old = insert_msg(&pool, 5, 11, "DupOld", "user", Some(77), 0).await;
    let _dup_new = insert_msg(&pool, 5, 11, "DupNew", "user", Some(77), 0).await;
    let _dup_other = insert_msg(&pool, 5, 12, "Other", "user", Some(88), 0).await;
    let duplicates = load_recall_authors(&pool, ChatId(5), 77).await.unwrap();
    assert!(
        !duplicates.complete,
        "two current-message duplicates fail closed"
    );
    assert!(
        duplicates.authors.is_empty(),
        "failed lookup returns no partial authors"
    );

    let _noncurrent_old = insert_msg(&pool, 6, 13, "DupA", "user", Some(88), 0).await;
    let _noncurrent_new = insert_msg(&pool, 6, 13, "DupB", "user", Some(88), 0).await;
    let noncurrent = load_recall_authors(&pool, ChatId(6), 77).await.unwrap();
    assert!(
        noncurrent.complete,
        "duplicate non-current ids use the newest row"
    );
    assert_eq!(noncurrent.authors.first().unwrap().name, "DupB");
}

/// # Panics
///
/// Panics when identity, name or cumulative byte caps leak partial authors.
#[tokio::test]
async fn identity_name_and_byte_caps_fail_closed() {
    let (_identity_dir, identity_pool) = test_pool().await;
    let mut tx = identity_pool.begin().await.unwrap();
    for index in 0..2048_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(100);
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at) \
             VALUES (1, ?, 'user', 'user', 'text', ?, 0, 1700000000)",
        )
        .bind(author_id)
        .bind(i64::try_from(index).unwrap().saturating_add(1))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let (ids, complete) = lookup_ids(&identity_pool, 1, 0).await;
    assert!(complete, "2048 identities fit the bound");
    assert_eq!(ids.len(), 2048);
    let _extra = insert_msg(&identity_pool, 1, 9999, "Extra", "user", Some(9999), 0).await;
    let (ids, complete) = lookup_ids(&identity_pool, 1, 0).await;
    assert!(!complete, "a 2049th identity overflows the cap");
    assert!(
        ids.is_empty(),
        "identity overflow returns no partial authors"
    );

    let (_name_dir, name_pool) = test_pool().await;
    let exact = "я".repeat(64);
    let _exact = insert_msg(&name_pool, 1, 7, &exact, "user", Some(1), 0).await;
    assert!(
        load_recall_authors(&name_pool, ChatId(1), 0)
            .await
            .unwrap()
            .complete
    );
    let overlong = "b".repeat(129);
    let _overlong = insert_msg(&name_pool, 1, 8, &overlong, "user", Some(2), 0).await;
    let (ids, complete) = lookup_ids(&name_pool, 1, 0).await;
    assert!(!complete, "a selected name over 128 bytes fails closed");
    assert!(ids.is_empty());
    assert_eq!(
        author_ids(&name_pool, 1).await,
        vec![7, 8],
        "overlong names stay members"
    );

    let (_byte_dir, byte_pool) = test_pool().await;
    let mut byte_tx = byte_pool.begin().await.unwrap();
    for index in 0..2048_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(1);
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at) \
             VALUES (1, ?, ?, 'user', 'text', ?, 0, 1700000000)",
        )
        .bind(author_id)
        .bind("a".repeat(128))
        .bind(i64::try_from(index).unwrap().saturating_add(1))
        .execute(&mut *byte_tx)
        .await
        .unwrap();
    }
    byte_tx.commit().await.unwrap();
    let (ids, complete) = lookup_ids(&byte_pool, 1, 0).await;
    assert!(!complete, "2048 names of 128 bytes reach the 256 KiB cap");
    assert!(ids.is_empty());
    let newest_id: i64 = sqlx::query_scalar(
        "SELECT id FROM chat_messages WHERE chat_id = 1 AND author_id = 1 LIMIT 1",
    )
    .fetch_one(&byte_pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query("UPDATE chat_messages SET author_name = ? WHERE id = ?")
        .bind("a".repeat(127))
        .bind(newest_id)
        .execute(&byte_pool)
        .await
        .unwrap();
    let (ids, complete) = lookup_ids(&byte_pool, 1, 0).await;
    assert!(complete, "one byte under the cap stays complete");
    assert_eq!(ids.len(), 2048);
}

/// # Panics
///
/// Panics when empty or new chats wait for a backfill marker.
#[tokio::test]
async fn empty_and_new_chats_are_complete_after_global_migration() {
    let (_dir, pool) = test_pool().await;
    let empty = load_recall_authors(&pool, ChatId(42), 0).await.unwrap();
    assert!(
        empty.complete,
        "an empty chat has a complete empty author set"
    );
    assert!(empty.authors.is_empty());
    let _new_row = insert_msg(&pool, 42, 7, "One (@one)", "user", Some(1), 0).await;
    let lookup = load_recall_authors(&pool, ChatId(42), 0).await.unwrap();
    assert!(lookup.complete, "a new chat is maintained by triggers");
    assert_eq!(lookup.authors.first().unwrap().id, 7);
}

/// # Panics
///
/// Panics when legacy chat_turns rows miss completed membership.
#[tokio::test]
async fn legacy_chat_turns_rows_are_membership_complete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let legacy = legacy_database(&path).await;
    let _: SqliteQueryResult = sqlx::query(
        "CREATE TABLE chat_turns (id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id INTEGER NOT NULL, user_id INTEGER NOT NULL, role TEXT NOT NULL CHECK(role IN ('user', 'assistant')), content TEXT NOT NULL, created_at INTEGER NOT NULL)",
    )
    .execute(&legacy)
    .await
    .unwrap();
    let now = unix_now();
    for (user_id, role, content) in [(5_i64, "user", "migrated"), (6_i64, "assistant", "bot")] {
        let _: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_turns (chat_id, user_id, role, content, created_at) VALUES (1, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(role)
        .bind(content)
        .bind(now)
        .execute(&legacy)
        .await
        .unwrap();
    }
    bulk_legacy_rows(&legacy, &[(3, 7, "Old", "user", 0, 11)]).await;
    legacy.close().await;
    let url = format!("sqlite://{}", path.display());
    let pool = open_database(&url).await.unwrap();
    assert_eq!(
        author_ids(&pool, 1).await,
        vec![5],
        "assistant migration adds no author"
    );
    assert_eq!(author_ids(&pool, 3).await, vec![7]);
    let migrated: Option<String> =
        sqlx::query_scalar("SELECT value FROM memory_meta WHERE key = 'chat_turns_migrated'")
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(migrated.as_deref(), Some("1"));
    assert!(lookup_ids(&pool, 1, 0).await.1);
    assert!(lookup_ids(&pool, 3, 0).await.1);
}

/// # Panics
///
/// Panics when bounded backfill progress is lost, unbounded, or duplicated.
#[tokio::test]
async fn resumable_backfill_is_bounded_idempotent_and_fail_closed_while_pending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bulk.db");
    let legacy = legacy_database(&path).await;
    let mut rows = Vec::new();
    for index in 0..1500_usize {
        let author_id = if index.checked_rem(2) == Some(0) {
            7
        } else {
            8
        };
        let message_id = i64::try_from(index).unwrap();
        rows.push((1_i64, author_id, "Bulk", "user", 0_i64, message_id));
    }
    for index in 0..10_usize {
        rows.push((2_i64, 9, "Second", "user", 0, i64::try_from(index).unwrap()));
    }
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let url = format!("sqlite://{}", path.display());
    let pool = open_database(&url).await.unwrap();
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:chat:1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(
        marker.as_deref().is_some_and(|value| value != "done"),
        "large legacy chat keeps persisted progress, not a done marker"
    );
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(
        !complete && ids.is_empty(),
        "pending chat disables author filters"
    );
    pool.close().await;
    let pool = open_database(&url).await.unwrap();
    let mut guard = 0_usize;
    loop {
        let tick = backfill_tick(&pool).await.unwrap();
        assert!(tick.rows <= 1024, "row bound exceeded: {}", tick.rows);
        assert!(
            tick.bytes <= 16 * 1024,
            "byte bound exceeded: {}",
            tick.bytes
        );
        if tick.complete {
            break;
        }
        guard = guard.saturating_add(1);
        assert!(guard < 50, "backfill did not converge");
    }
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(complete);
    assert_eq!(ids, vec![7, 8]);
    let expected: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT DISTINCT chat_id, author_id FROM chat_messages \
         WHERE role = 'user' AND author_id > 0 AND flags = 0 ORDER BY chat_id, author_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut actual: Vec<(i64, i64)> =
        sqlx::query_as("SELECT chat_id, author_id FROM chat_authors ORDER BY chat_id, author_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(actual, expected);
    let after_done = backfill_tick(&pool).await.unwrap();
    assert!(after_done.complete && after_done.rows == 0);
    let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_authors")
        .execute(&pool)
        .await
        .unwrap();
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM memory_meta WHERE key LIKE 'chat_authors_backfill:%'")
            .execute(&pool)
            .await
            .unwrap();
    loop {
        if backfill_tick(&pool).await.unwrap().complete {
            break;
        }
    }
    actual =
        sqlx::query_as("SELECT chat_id, author_id FROM chat_authors ORDER BY chat_id, author_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(actual, expected, "rebuilding backfill is idempotent");
}

/// # Panics
///
/// Panics when concurrent canonical writes race the membership backfill.
#[tokio::test]
async fn concurrent_writes_during_backfill_keep_membership_exact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let legacy = legacy_database(&path).await;
    let mut rows = Vec::new();
    for index in 0..1200_usize {
        let author_id =
            20_i64.saturating_add(i64::try_from(index.checked_rem(3).unwrap_or(0)).unwrap());
        rows.push((
            1_i64,
            author_id,
            "Race",
            "user",
            0_i64,
            i64::try_from(index).unwrap(),
        ));
    }
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let writer_pool = pool.clone();
    let writer = tokio::spawn(async move {
        for index in 0..40_i64 {
            let legacy_id =
                1_i64.saturating_add(i64::try_from(index.checked_rem(1200).unwrap_or(0)).unwrap());
            match index.checked_rem(3) {
                Some(0) => {
                    let _: SqliteQueryResult =
                        sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
                            .bind(FLAG_FORGOTTEN)
                            .bind(legacy_id)
                            .execute(&writer_pool)
                            .await
                            .unwrap();
                }
                Some(1) => {
                    let _: SqliteQueryResult =
                        sqlx::query("UPDATE chat_messages SET chat_id = 3 WHERE id = ?")
                            .bind(legacy_id)
                            .execute(&writer_pool)
                            .await
                            .unwrap();
                }
                _ => {
                    let _: SqliteQueryResult =
                        sqlx::query("DELETE FROM chat_messages WHERE id = ?")
                            .bind(legacy_id)
                            .execute(&writer_pool)
                            .await
                            .unwrap();
                }
            }
            let id = insert_msg(
                &writer_pool,
                1,
                1000_i64.saturating_add(index.checked_rem(3).unwrap_or(0)),
                "Writer",
                "user",
                Some(10_000_i64.saturating_add(index)),
                0,
            )
            .await;
            if index.checked_rem(4) == Some(0) {
                let _: SqliteQueryResult =
                    sqlx::query("UPDATE chat_messages SET flags = flags | ? WHERE id = ?")
                        .bind(FLAG_FORGOTTEN)
                        .bind(id)
                        .execute(&writer_pool)
                        .await
                        .unwrap();
            }
            if index.checked_rem(5) == Some(0) {
                let _: SqliteQueryResult =
                    sqlx::query("UPDATE chat_messages SET chat_id = 2 WHERE id = ?")
                        .bind(id)
                        .execute(&writer_pool)
                        .await
                        .unwrap();
            }
            if index.checked_rem(7) == Some(0) {
                let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_messages WHERE id = ?")
                    .bind(id)
                    .execute(&writer_pool)
                    .await
                    .unwrap();
            }
            tokio::task::yield_now().await;
        }
    });
    let mut guard = 0_usize;
    loop {
        let tick = backfill_tick(&pool).await.unwrap();
        if tick.complete {
            break;
        }
        guard = guard.saturating_add(1);
        assert!(guard < 50, "concurrent backfill did not converge");
        tokio::task::yield_now().await;
    }
    writer.await.unwrap();
    let _after = backfill_tick(&pool).await.unwrap();
    let expected: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT DISTINCT chat_id, author_id FROM chat_messages \
         WHERE role = 'user' AND author_id > 0 AND flags = 0 ORDER BY chat_id, author_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let actual: Vec<(i64, i64)> =
        sqlx::query_as("SELECT chat_id, author_id FROM chat_authors ORDER BY chat_id, author_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(actual, expected);
}

/// # Panics
///
/// Panics when oversized selected names allocate or fail to fail closed.
#[tokio::test]
async fn oversized_newest_and_second_names_fail_closed() {
    let (_dir, pool) = test_pool().await;
    let big = "x".repeat(4096);
    let _small = insert_msg(&pool, 1, 7, "Small", "user", Some(1), 0).await;
    let _big = insert_msg(&pool, 1, 7, &big, "user", Some(2), 0).await;
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(!complete && ids.is_empty(), "overlong newest fails closed");
    let raw = raw_lookup(&pool, 1).await;
    assert_eq!(
        raw.3, None,
        "SQL guard must return NULL for overlong newest"
    );
    assert_eq!(raw.6.as_deref(), Some("Small"));

    let _big_second = insert_msg(&pool, 2, 8, &big, "user", Some(60), 0).await;
    let _current = insert_msg(&pool, 2, 8, "Current", "user", Some(77), 0).await;
    let (ids, complete) = lookup_ids(&pool, 2, 77).await;
    assert!(
        !complete && ids.is_empty(),
        "overlong second row fails closed"
    );
    let raw = raw_lookup(&pool, 2).await;
    assert_eq!(raw.3.as_deref(), Some("Current"));
    assert_eq!(
        raw.6, None,
        "SQL guard must return NULL for overlong second"
    );

    let _small_second = insert_msg(&pool, 3, 9, "SmallSecond", "user", Some(60), 0).await;
    let _big_newest = insert_msg(&pool, 3, 9, &big, "user", Some(77), 0).await;
    let lookup = load_recall_authors(&pool, ChatId(3), 77).await.unwrap();
    assert!(lookup.complete);
    assert_eq!(
        lookup.authors.first().map(|author| author.name.as_str()),
        Some("SmallSecond"),
        "guard on an unselected overlong newest row preserves the second row"
    );
    let raw = raw_lookup(&pool, 3).await;
    assert_eq!(raw.3, None);
    assert_eq!(raw.6.as_deref(), Some("SmallSecond"));
}

/// # Panics
///
/// Panics when mixed rows do not consume the exact 24-byte budget boundary.
#[tokio::test]
async fn mixed_rows_consume_exact_byte_budget_at_682_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed-bytes.db");
    let legacy = legacy_database(&path).await;
    let rows: Vec<(i64, i64, &str, &str, i64, i64)> = (0..1500_usize)
        .map(|index| {
            if index.checked_rem(2) == Some(0) {
                (
                    1_i64,
                    7,
                    "Eligible",
                    "user",
                    0_i64,
                    i64::try_from(index).unwrap(),
                )
            } else {
                (
                    1_i64,
                    8,
                    "Ignored",
                    "user",
                    FLAG_IGNORED,
                    i64::try_from(index).unwrap(),
                )
            }
        })
        .collect();
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let tick = backfill_tick(&pool).await.unwrap();
    assert_eq!(tick.rows, 682, "exact row boundary from 16 KiB / 24 bytes");
    assert_eq!(tick.bytes, 16_368, "exact byte boundary");
    assert_eq!(tick.chats, 0, "chat is not done after a partial batch");
    assert!(!tick.complete);
    assert_eq!(
        author_ids(&pool, 1).await,
        vec![7],
        "ineligible rows consume budget without becoming members"
    );
}

/// # Panics
///
/// Panics when a committed batch is reported despite a failed COMMIT.
#[tokio::test]
async fn failed_batch_commit_discards_provisional_counters() {
    let (_dir, pool) = test_pool().await;
    let _row = insert_msg(&pool, 1, 7, "One", "user", Some(1), 0).await;
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM memory_meta WHERE key = 'chat_authors_backfill:global'")
            .execute(&pool)
            .await
            .unwrap();
    let mut reader = pool.begin().await.unwrap();
    let _seen: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&mut *reader)
    .await
    .unwrap();
    let tick = time::timeout(Duration::from_secs(2), backfill_tick(&pool))
        .await
        .unwrap()
        .unwrap();
    assert!(!tick.complete);
    assert_eq!(
        (tick.rows, tick.bytes, tick.chats),
        (0, 0, 0),
        "rolled-back batch must not contribute counters"
    );
    drop(reader);
    finish_backfill(&pool).await;
    assert!(lookup_ids(&pool, 1, 0).await.1);
}

/// # Panics
///
/// Panics when a done chat is unreadable while the global sweep is pending.
#[tokio::test]
async fn done_chat_is_readable_while_global_backfill_pending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("done-chat.db");
    let legacy = legacy_database(&path).await;
    let mut rows = vec![
        (1_i64, 7, "Early", "user", 0_i64, 1_i64),
        (1_i64, 7, "Early", "user", 0_i64, 2_i64),
    ];
    for index in 0..1500_usize {
        rows.push((
            2_i64,
            8,
            "Pending",
            "user",
            0_i64,
            i64::try_from(index).unwrap(),
        ));
    }
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let global: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(global.is_none(), "global sweep remains pending");
    let done_marker: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:chat:1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(done_marker.as_deref(), Some("done"));
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(complete, "chat with its own done marker is readable");
    assert_eq!(ids, vec![7]);
    assert!(
        !lookup_ids(&pool, 2, 0).await.1,
        "pending chat stays disabled"
    );
}

/// # Panics
///
/// Panics when lock waits exceed the tick budget or startup state is corrupted.
#[tokio::test]
async fn backfill_tick_lock_wait_is_bounded_and_defers() {
    let (_dir, pool) = test_pool().await;
    let lock = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let started = time::Instant::now();
    let tick = time::timeout(Duration::from_secs(2), backfill_tick(&pool))
        .await
        .unwrap()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "lock wait exceeded bound: {elapsed:?}"
    );
    assert_eq!(tick.rows, 0);
    assert!(!tick.complete);
    drop(lock);
    let completed = backfill_tick(&pool).await.unwrap();
    assert!(completed.complete);
}

/// # Panics
///
/// Panics when connection acquisition waits beyond the tick budget.
#[tokio::test]
async fn backfill_tick_pool_wait_is_bounded_and_defers() {
    let (_dir, pool) = test_pool().await;
    let mut held = Vec::new();
    for _ in 0..5_usize {
        held.push(pool.acquire().await.unwrap());
    }
    let started = time::Instant::now();
    let tick = time::timeout(Duration::from_secs(2), backfill_tick(&pool))
        .await
        .unwrap()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "pool wait exceeded bound: {elapsed:?}"
    );
    assert_eq!(tick.rows, 0);
    assert!(!tick.complete);
    drop(held);
}

/// # Panics
///
/// Panics when a failed global-marker COMMIT still reports completion.
#[tokio::test]
async fn failed_global_commit_does_not_report_complete() {
    let (_dir, pool) = test_pool().await;
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM memory_meta WHERE key = 'chat_authors_backfill:global'")
            .execute(&pool)
            .await
            .unwrap();
    let mut reader = pool.begin().await.unwrap();
    let seen: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&mut *reader)
    .await
    .unwrap();
    assert!(
        seen.is_none(),
        "reader holds a shared lock before the write"
    );
    let tick = time::timeout(Duration::from_secs(2), backfill_tick(&pool))
        .await
        .unwrap()
        .unwrap();
    assert!(
        !tick.complete,
        "a failed COMMIT must not report global completion"
    );
    assert_eq!(
        (tick.rows, tick.bytes, tick.chats),
        (0, 0, 0),
        "rolled-back global step must not contribute counters"
    );
    drop(reader);
    finish_backfill(&pool).await;
    let done: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(done.as_deref(), Some("done"));
}

/// # Panics
///
/// Panics when cancelling a blocked tick leaks locks or stops future progress.
#[tokio::test]
async fn cancelled_tick_releases_locks_and_resumes() {
    let (_dir, pool) = test_pool().await;
    let _: SqliteQueryResult =
        sqlx::query("DELETE FROM memory_meta WHERE key = 'chat_authors_backfill:global'")
            .execute(&pool)
            .await
            .unwrap();
    let mut reader = pool.begin().await.unwrap();
    let _seen: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&mut *reader)
    .await
    .unwrap();
    let cancelled = time::timeout(Duration::from_millis(10), backfill_tick(&pool)).await;
    match cancelled {
        Err(_) => {}
        Ok(Ok(tick)) => {
            assert!(!tick.complete);
            assert_eq!((tick.rows, tick.bytes, tick.chats), (0, 0, 0));
        }
        Ok(Err(error)) => panic!("blocked tick returned an unexpected error: {error}"),
    }
    drop(reader);
    finish_backfill(&pool).await;
    let done: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:global'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(done.as_deref(), Some("done"));
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO memory_meta (key, value) VALUES ('cancel-lock-probe', 'ok') \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .execute(&pool)
    .await
    .unwrap();
}

/// # Panics
///
/// Panics when an orphaned progress marker survives deleting all legacy rows.
#[tokio::test]
async fn orphan_progress_marker_completes_after_legacy_rows_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orphan-delete.db");
    let legacy = legacy_database(&path).await;
    let rows: Vec<(i64, i64, &str, &str, i64, i64)> = (0..1500_usize)
        .map(|index| {
            (
                1_i64,
                7,
                "Legacy",
                "user",
                0_i64,
                i64::try_from(index).unwrap(),
            )
        })
        .collect();
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let active: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:active'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(active.as_deref(), Some("1"));
    let _: SqliteQueryResult = sqlx::query("DELETE FROM chat_messages WHERE chat_id = 1")
        .execute(&pool)
        .await
        .unwrap();
    finish_backfill(&pool).await;
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:chat:1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(marker.as_deref(), Some("done"));
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(complete && ids.is_empty());
    let _new_row = insert_msg(&pool, 1, 7, "New", "user", Some(1), 0).await;
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(lookup.complete);
    assert_eq!(lookup.authors.first().map(|author| author.id), Some(7));
}

/// # Panics
///
/// Panics when moving every legacy row leaves the old chat marker pending.
#[tokio::test]
async fn orphan_progress_marker_completes_after_legacy_rows_moved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orphan-move.db");
    let legacy = legacy_database(&path).await;
    let rows: Vec<(i64, i64, &str, &str, i64, i64)> = (0..1500_usize)
        .map(|index| {
            (
                1_i64,
                7,
                "Legacy",
                "user",
                0_i64,
                i64::try_from(index).unwrap(),
            )
        })
        .collect();
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let _: SqliteQueryResult =
        sqlx::query("UPDATE chat_messages SET chat_id = 9 WHERE chat_id = 1")
            .execute(&pool)
            .await
            .unwrap();
    finish_backfill(&pool).await;
    let (old_ids, old_complete) = lookup_ids(&pool, 1, 0).await;
    assert!(old_complete && old_ids.is_empty());
    let (moved_ids, moved_complete) = lookup_ids(&pool, 9, 0).await;
    assert!(moved_complete);
    assert_eq!(moved_ids, vec![7]);
}

/// # Panics
///
/// Panics when a failed batch commits partial membership or advances progress.
#[tokio::test]
async fn injected_failure_rolls_back_membership_and_progress_marker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollback.db");
    let legacy = legacy_database(&path).await;
    let mut rows = Vec::new();
    for index in 0..700_usize {
        rows.push((
            1_i64,
            7,
            "Early",
            "user",
            0_i64,
            i64::try_from(index).unwrap(),
        ));
    }
    for index in 700..1500_usize {
        rows.push((
            1_i64,
            9,
            "Late",
            "user",
            0_i64,
            i64::try_from(index).unwrap(),
        ));
    }
    bulk_legacy_rows(&legacy, &rows).await;
    legacy.close().await;
    let pool = open_database(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "CREATE TRIGGER chat_authors_injected_failure BEFORE UPDATE ON memory_meta \
         WHEN OLD.key = 'chat_authors_backfill:chat:1' AND OLD.value <> NEW.value \
         AND NEW.value <> 'done' BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:chat:1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    let result = backfill_tick(&pool).await;
    assert!(result.is_err(), "injected membership failure must surface");
    let after: Option<String> = sqlx::query_scalar(
        "SELECT value FROM memory_meta WHERE key = 'chat_authors_backfill:chat:1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(before, after, "failed batch must not advance its marker");
    assert_eq!(author_ids(&pool, 1).await, vec![7]);
    let _: SqliteQueryResult = sqlx::query("DROP TRIGGER chat_authors_injected_failure")
        .execute(&pool)
        .await
        .unwrap();
    finish_backfill(&pool).await;
    let (ids, complete) = lookup_ids(&pool, 1, 0).await;
    assert!(complete);
    assert_eq!(ids, vec![7, 9]);
}

/// # Panics
///
/// Panics when the lookup plan scans history or misses the partial index.
#[tokio::test]
async fn lookup_query_plan_is_bounded_and_uses_partial_index() {
    let (_dir, pool) = test_pool().await;
    let marker = "chat_authors_backfill:chat:1";
    let explain = format!("EXPLAIN QUERY PLAN {LOOKUP_AUTHORS_SQL}");
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(explain))
        .bind(marker)
        .bind(marker)
        .bind(1_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    let text = plan
        .iter()
        .map(|row| row.3.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("SEARCH a USING PRIMARY KEY"),
        "membership lookup must use the WITHOUT ROWID primary key: {text}"
    );
    assert_eq!(
        text.matches("SEARCH m USING INDEX chat_messages_recall_authors")
            .count(),
        2,
        "both canonical probes must use the partial index: {text}"
    );
    assert!(
        !text.contains("SCAN m"),
        "canonical table scan forbidden: {text}"
    );
    assert!(!LOOKUP_AUTHORS_SQL.contains("GROUP BY"));
    assert!(!LOOKUP_AUTHORS_SQL.contains("ROW_NUMBER"));
}
