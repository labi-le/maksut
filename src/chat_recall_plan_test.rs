use crate::chat_recall_plan::{RecallAuthor, RecallAuthorLookup, load_recall_authors, plan_recall};
use crate::chat_search_query::display_day_bounds;
use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

fn author(id: i64, handle: Option<&str>, name: &str) -> RecallAuthor {
    RecallAuthor {
        id,
        handle: handle.map(str::to_owned),
        name: name.to_owned(),
    }
}

/// # Panics
///
/// Panics when planning does not match the deterministic policy.
#[test]
fn plan_recall_resolves_handle_date_and_name_tokens() {
    let complete = RecallAuthorLookup {
        complete: true,
        authors: vec![
            author(7, Some("one"), "One Name"),
            author(8, None, "Other Person"),
        ],
    };
    let plan = plan_recall("вопрос про старую тему 2026-12-20 @one", &complete).unwrap();
    assert_eq!(plan.author_id, Some(7), "handle must resolve to author 7");
    assert!(
        plan.since.is_some() && plan.until.is_some(),
        "one explicit date must set both bounds"
    );
    assert!(
        !plan.query.contains("2026-12-20") && !plan.query.contains("@one"),
        "date and handle tokens must leave the topic query"
    );
    assert_eq!(
        plan.query, "вопрос про старую тему",
        "topic query keeps only non-filter words"
    );

    let name_plan = plan_recall("что говорил Other Person про тему", &complete).unwrap();
    assert_eq!(
        name_plan.author_id,
        Some(8),
        "name tokens resolve to author 8"
    );
    assert!(
        !name_plan.query.contains("Other Person"),
        "matched author name tokens must leave the query"
    );
    assert_eq!(
        name_plan.query, "что говорил про тему",
        "remaining topic words keep their order"
    );

    assert!(
        plan_recall("   ", &complete).is_none(),
        "blank prompt must not plan recall"
    );
    for prompt in ["🙂", "2026-12-20", "@one", "One Name"] {
        assert!(
            plan_recall(prompt, &complete).is_none(),
            "prompt with an empty extracted query must not plan recall: {prompt}"
        );
    }
    let long = plan_recall(&"я".repeat(2000), &complete).unwrap();
    assert!(
        long.query.chars().count() <= 1200,
        "query must stay inside the embedding character budget"
    );
}

/// # Panics
///
/// Panics when ambiguous or malformed inputs set a filter.
#[test]
fn plan_recall_rejects_ambiguous_handles_dates_and_truncated_metadata() {
    let duplicate_handles = RecallAuthorLookup {
        complete: true,
        authors: vec![author(7, Some("dup"), "A"), author(8, Some("dup"), "B")],
    };
    let ambiguous = plan_recall("2026-12-20 и 2026-12-19 @dup", &duplicate_handles).unwrap();
    assert_eq!(
        (ambiguous.author_id, ambiguous.since, ambiguous.until),
        (None, None, None),
        "duplicate handles and two distinct dates must leave every filter unset"
    );

    let complete = RecallAuthorLookup {
        complete: true,
        authors: vec![
            author(7, Some("one"), "One Name"),
            author(8, None, "Other Person"),
            author(9, Some("other"), "Other Person"),
        ],
    };
    let truncated = plan_recall(
        "@one тема",
        &RecallAuthorLookup {
            complete: false,
            authors: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        truncated.author_id, None,
        "incomplete metadata disables author filters"
    );
    assert_eq!(
        truncated.query, "тема",
        "explicit handle removal still applies"
    );
    let truncated_name = plan_recall(
        "Other Person тема",
        &RecallAuthorLookup {
            complete: false,
            authors: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(
        truncated_name.author_id, None,
        "incomplete metadata never matches names"
    );
    assert!(
        truncated_name.query.contains("Other Person"),
        "name tokens stay in the topic when metadata is disabled"
    );

    let unknown_handle = plan_recall("@missing Other Person тема", &complete).unwrap();
    assert_eq!(
        unknown_handle.author_id, None,
        "a present but unknown handle must not fall through to name tokens"
    );
    assert!(
        !unknown_handle.query.contains("@missing"),
        "unknown explicit handle tokens are still removed"
    );
    assert!(
        unknown_handle.query.contains("Other Person"),
        "name tokens stay when handle resolution fails"
    );

    let ambiguous_name = plan_recall("Other Person тема", &complete).unwrap();
    assert_eq!(
        ambiguous_name.author_id, None,
        "two authors sharing a name must leave the author filter unset"
    );

    let substring_only = plan_recall(
        "Anna тема",
        &RecallAuthorLookup {
            complete: true,
            authors: vec![author(10, None, "Ann")],
        },
    )
    .unwrap();
    assert_eq!(
        substring_only.author_id, None,
        "author name matching uses whole normalized tokens, not substrings"
    );

    let same_handle_twice = plan_recall("@one @one тема", &complete).unwrap();
    assert_eq!(
        same_handle_twice.author_id,
        Some(7),
        "repeated handles for one author still identify one author"
    );
    let two_handles = plan_recall("@one @other тема", &complete).unwrap();
    assert_eq!(
        two_handles.author_id, None,
        "two handles for different authors must leave the author filter unset"
    );
}

/// # Panics
///
/// Panics when recognized dates do not follow display-zone bounds.
#[test]
fn plan_recall_parses_supported_dates_and_keeps_relative_text() {
    let lookup = RecallAuthorLookup {
        complete: true,
        authors: Vec::new(),
    };
    let expected = display_day_bounds("2026-12-20").unwrap();
    let dotted = plan_recall("тема 20.12.2026", &lookup).unwrap();
    assert_eq!(
        (dotted.since, dotted.until),
        (Some(expected.0), Some(expected.1)),
        "dotted dates use the same display-zone bounds"
    );
    assert_eq!(dotted.query, "тема", "dotted date span leaves the query");
    let russian = plan_recall("тема 20 декабря 2026", &lookup).unwrap();
    assert_eq!(
        (russian.since, russian.until),
        (Some(expected.0), Some(expected.1)),
        "Russian day-month-year dates use the same display-zone bounds"
    );
    assert_eq!(russian.query, "тема", "Russian date span leaves the query");
    let repeated = plan_recall("2026-12-20 и 20.12.2026 тема", &lookup).unwrap();
    assert_eq!(
        (repeated.since, repeated.until),
        (Some(expected.0), Some(expected.1)),
        "the same calendar day repeated in two formats still sets bounds"
    );
    let malformed = plan_recall("2026-02-30 тема", &lookup).unwrap();
    assert_eq!(
        (malformed.since, malformed.until),
        (None, None),
        "malformed date text must leave date filters unset"
    );
    let malformed_dotted = plan_recall("32.12.2026 тема", &lookup).unwrap();
    assert_eq!(
        (malformed_dotted.since, malformed_dotted.until),
        (None, None),
        "malformed dotted dates must leave date filters unset"
    );
    let relative = plan_recall("вчера тема", &lookup).unwrap();
    assert_eq!(
        (relative.since, relative.until),
        (None, None),
        "relative dates stay out of date filters"
    );
    assert!(
        relative.query.contains("вчера"),
        "relative date text remains in the topic query"
    );
}

/// # Panics
///
/// Panics when the metadata scan exceeds its bounds or leaks another chat.
#[tokio::test]
async fn recall_author_metadata_is_bounded_and_parses_identities() {
    let (_dir, pool) = test_pool().await;
    record_message(
        &pool,
        RecordMessage::new(ChatId(1), 7, "One Name (@one)", "user", "first")
            .with_message_id(Some(5_i32)),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(ChatId(1), 8, "Other Person", "user", "second")
            .with_message_id(Some(6_i32)),
    )
    .await
    .unwrap();
    record_message(
        &pool,
        RecordMessage::new(ChatId(2), 9, "Foreign (@foreign)", "user", "other chat")
            .with_message_id(Some(7_i32)),
    )
    .await
    .unwrap();
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(lookup.complete, "bounded chat metadata must be complete");
    assert_eq!(
        lookup.authors.len(),
        2,
        "only current-chat authors are returned"
    );
    let one = lookup
        .authors
        .iter()
        .find(|entry| entry.id == 7)
        .expect("author 7 present");
    assert_eq!(
        one.handle.as_deref(),
        Some("one"),
        "handle is parsed from author_name"
    );
    assert_eq!(
        one.name, "One Name",
        "display name excludes the handle suffix"
    );
    assert!(
        lookup.authors.iter().all(|entry| entry.id != 9),
        "another chat's author must not leak"
    );

    let excluding_current = load_recall_authors(&pool, ChatId(1), 6).await.unwrap();
    assert_eq!(
        excluding_current.authors.len(),
        1,
        "the current message's author row is excluded"
    );
    assert_eq!(
        excluding_current.authors.first().map(|entry| entry.id),
        Some(7),
        "remaining author is the non-current message author"
    );
}

/// # Panics
///
/// Panics when mixed rows under the cap drop an eligible author or count ignored bytes.
#[tokio::test]
async fn recall_author_metadata_examines_mixed_rows_under_cap() {
    let (_dir, pool) = test_pool().await;
    let mut tx = pool.begin().await.unwrap();
    for index in 0..2047_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(100);
        let is_assistant = index.checked_rem(2) == Some(0);
        let role = if is_assistant { "assistant" } else { "user" };
        let flags = if is_assistant { 0 } else { FLAG_IGNORED };
        let author_name = if index == 0 {
            "x".repeat(200)
        } else {
            format!("ignored{index}")
        };
        let message_id = i32::try_from(index).unwrap().saturating_add(1);
        let _row: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, ?, 'ignored', ?, ?, ?, NULL)",
        )
        .bind(author_id)
        .bind(author_name)
        .bind(role)
        .bind(message_id)
        .bind(flags)
        .bind(1_700_000_000_i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let _eligible: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (1, 7, 'One Name (@one)', 'user', 'eligible', 9998, 0, 1700000001, NULL)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(
        lookup.complete,
        "ineligible rows do not consume the identity cap"
    );
    assert_eq!(
        lookup.authors.len(),
        1,
        "only canonical user rows contribute author identities"
    );
    assert_eq!(
        lookup.authors.first().map(|author| author.id),
        Some(7),
        "eligible author survives ignored and assistant rows"
    );
}

/// # Panics
///
/// Panics when ineligible rows hide an old eligible author.
#[tokio::test]
async fn recall_author_metadata_ignores_ineligible_rows_beyond_old_row_window() {
    let (_dir, pool) = test_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let _oldest: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (1, 7, 'Seven (@seven)', 'user', 'old eligible', 9999, 0, 1699999999, NULL)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for index in 0..2049_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(100);
        let is_assistant = index.checked_rem(3) == Some(0);
        let role = if is_assistant { "assistant" } else { "user" };
        let flags = if is_assistant { 0 } else { FLAG_IGNORED };
        let message_id = i32::try_from(index).unwrap().saturating_add(1);
        let _row: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, ?, 'newer mixed', ?, ?, 1700000000, NULL)",
        )
        .bind(author_id)
        .bind(format!("mixed{index}"))
        .bind(role)
        .bind(message_id)
        .bind(flags)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(
        lookup.complete,
        "ineligible rows never hide a canonical author identity"
    );
    assert_eq!(
        lookup
            .authors
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        vec![7],
        "the old eligible author remains the only membership row"
    );
    let plan = plan_recall("@seven тема", &lookup).unwrap();
    assert_eq!(
        plan.author_id,
        Some(7),
        "the old eligible author still resolves from complete metadata"
    );
}

/// # Panics
///
/// Panics when caps produce partial identities or guessed filters.
#[tokio::test]
async fn recall_author_metadata_truncates_at_identity_byte_and_name_caps() {
    let (_dir, pool) = test_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let _oldest: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (1, 99, 'Old Author', 'user', 'oldest', 9999, 0, 1699999999, NULL)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for index in 0..2049_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(100);
        let name = if index == 2048 {
            "One Name (@one)".to_owned()
        } else {
            format!("user{index}")
        };
        let message_id = i32::try_from(index).unwrap().saturating_add(1);
        let _row: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, 'user', ?, ?, 0, ?, NULL)",
        )
        .bind(author_id)
        .bind(name)
        .bind(format!("message {index}"))
        .bind(message_id)
        .bind(1_700_000_000_i64)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let lookup = load_recall_authors(&pool, ChatId(1), 0).await.unwrap();
    assert!(
        !lookup.complete,
        "a 2049th identity row must mark metadata incomplete"
    );
    assert!(
        lookup.authors.is_empty(),
        "truncated metadata returns no partial authors"
    );
    let handle_plan = plan_recall("@one тема", &lookup).unwrap();
    assert_eq!(
        handle_plan.author_id, None,
        "a truncated lookup must not guess an author from a partial set"
    );
    let name_plan = plan_recall("One Name тема", &lookup).unwrap();
    assert_eq!(
        name_plan.author_id, None,
        "a truncated lookup must not guess from a name seen inside the cap"
    );
    let outside_plan = plan_recall("Old Author тема", &lookup).unwrap();
    assert_eq!(
        outside_plan.author_id, None,
        "an author outside the scan never becomes a filter"
    );

    assert_byte_and_name_caps().await;
}

/// # Panics
///
/// Panics when the byte or per-name cap returns partial authors.
async fn assert_byte_and_name_caps() {
    let (_byte_dir, byte_pool) = test_pool().await;
    let mut byte_tx = byte_pool.begin().await.unwrap();
    let long_name = "a".repeat(128);
    for index in 0..2048_usize {
        let author_id = i64::try_from(index).unwrap().saturating_add(1);
        let _row: SqliteQueryResult = sqlx::query(
            "INSERT INTO chat_messages (chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
             VALUES (1, ?, ?, 'user', 'text', ?, 0, ?, NULL)",
        )
        .bind(author_id)
        .bind(&long_name)
        .bind(i32::try_from(index).unwrap().saturating_add(1))
        .bind(1_700_000_000_i64)
        .execute(&mut *byte_tx)
        .await
        .unwrap();
    }
    byte_tx.commit().await.unwrap();
    let byte_lookup = load_recall_authors(&byte_pool, ChatId(1), 0).await.unwrap();
    assert!(
        !byte_lookup.complete,
        "the byte cap must mark metadata incomplete"
    );
    assert!(
        byte_lookup.authors.is_empty(),
        "byte-cap truncation returns no authors"
    );

    let (_name_dir, name_pool) = test_pool().await;
    let overlong_name = "b".repeat(129);
    record_message(
        &name_pool,
        RecordMessage::new(ChatId(1), 7, &overlong_name, "user", "too long"),
    )
    .await
    .unwrap();
    let name_lookup = load_recall_authors(&name_pool, ChatId(1), 0).await.unwrap();
    assert!(
        !name_lookup.complete,
        "a name over 128 bytes must disable metadata instead of truncating it"
    );
    assert!(
        name_lookup.authors.is_empty(),
        "overlong name returns no authors"
    );
}
