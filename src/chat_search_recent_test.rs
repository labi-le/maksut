use crate::chat_search_recent::{self, RecentOutputRow, RecentQuery};
use crate::chat_search_selector_render::{CanonicalOutputRow, ContextOutputRow, RenderedSelection};
use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;
use std::collections::HashSet;

#[expect(
    clippy::too_many_arguments,
    reason = "test row builder mirrors the table columns under test"
)]
async fn insert_row(
    pool: &SqlitePool,
    id: i64,
    chat_id: i64,
    role: &str,
    author_id: i64,
    author_name: &str,
    text: &str,
    message_id: Option<i64>,
    flags: i64,
    thread_id: Option<i32>,
    created_at: i64,
) {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages \
         (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at, thread_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
    )
    .bind(id)
    .bind(chat_id)
    .bind(author_id)
    .bind(author_name)
    .bind(role)
    .bind(text)
    .bind(message_id)
    .bind(flags)
    .bind(created_at)
    .bind(thread_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn mark_media(pool: &SqlitePool, chat_id: i64, message_id: i64, key: &str) {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media_blobs (sha256, kind, bytes, created_at, description) \
         VALUES (?, 'photo', 10, 200, 'x')",
    )
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_media \
         (chat_id, message_id, kind, file_unique_id, file_id, storage_key, created_at) \
         VALUES (?, ?, 'photo', 'u', 'f', ?, 200)",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
}

async fn load_hits(
    pool: &SqlitePool,
    chat_id: ChatId,
    current_message_id: i32,
    query: &str,
    snapshot_max_id: Option<i64>,
    replay_ids: &[i64],
) -> Vec<RecentOutputRow> {
    let exclude_ids = HashSet::new();
    let exclude_texts = HashSet::new();
    chat_search_recent::load(RecentQuery {
        pool,
        chat_id,
        current_message_id,
        query,
        now: 1000,
        snapshot_max_id,
        replay_ids,
        exclude_ids: &exclude_ids,
        exclude_texts,
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn loads_only_eligible_tail_or_replayed_exact_phrase_rows() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(-4_680_813_787_i64);
    let other = ChatId(-111_i64);
    let phrase = "Максут, в моём первом заказе напиток тархун. Ответь только названием напитка.";
    let phrase_lower = "в моём первом заказе напиток тархун";
    insert_row(
        &pool,
        100,
        chat.0,
        "user",
        42,
        "owner",
        "ответь на моё сообщение",
        Some(2383),
        0,
        None,
        500,
    )
    .await;
    insert_row(
        &pool,
        5,
        chat.0,
        "user",
        11,
        "boris",
        phrase_lower,
        Some(2376),
        0,
        None,
        101,
    )
    .await;
    insert_row(
        &pool,
        6,
        chat.0,
        "user",
        12,
        "vera",
        phrase_lower,
        Some(2377),
        0,
        None,
        102,
    )
    .await;
    insert_row(
        &pool,
        50,
        chat.0,
        "user",
        10,
        "anna",
        phrase,
        Some(2375),
        0,
        None,
        200,
    )
    .await;
    insert_row(
        &pool,
        4,
        chat.0,
        "user",
        10,
        "anna",
        phrase,
        Some(2374),
        0,
        None,
        199,
    )
    .await;
    insert_row(
        &pool,
        61,
        chat.0,
        "user",
        13,
        "galina",
        phrase,
        Some(2378),
        0,
        None,
        201,
    )
    .await;
    let long_text = format!("{} {phrase_lower} {}", "префикс ".repeat(80), "суффикс");
    insert_row(
        &pool,
        63,
        chat.0,
        "user",
        14,
        "dmitry",
        &long_text,
        Some(2379),
        0,
        None,
        202,
    )
    .await;
    insert_row(
        &pool,
        51,
        other.0,
        "user",
        15,
        "foreign",
        phrase,
        Some(2380),
        0,
        None,
        200,
    )
    .await;
    insert_row(
        &pool,
        52,
        chat.0,
        "user",
        16,
        "forgot",
        phrase,
        Some(2381),
        16,
        None,
        200,
    )
    .await;
    insert_row(
        &pool,
        53,
        chat.0,
        "user",
        17,
        "flagged",
        phrase,
        Some(2382),
        2,
        None,
        200,
    )
    .await;
    insert_row(
        &pool,
        54,
        chat.0,
        "user",
        18,
        "future",
        phrase,
        Some(2384),
        0,
        None,
        1001,
    )
    .await;
    insert_row(
        &pool,
        55,
        chat.0,
        "user",
        19,
        "othertopic",
        phrase,
        Some(2385),
        0,
        Some(7),
        200,
    )
    .await;
    insert_row(
        &pool,
        56,
        chat.0,
        "user",
        20,
        "media",
        phrase,
        Some(2386),
        0,
        None,
        200,
    )
    .await;
    mark_media(&pool, chat.0, 2386, "media-key").await;
    insert_row(
        &pool,
        57,
        chat.0,
        "assistant",
        0,
        "bot",
        phrase,
        Some(2387),
        0,
        None,
        200,
    )
    .await;
    insert_row(
        &pool, 58, chat.0, "user", 21, "notg", phrase, None, 0, None, 200,
    )
    .await;
    insert_row(
        &pool,
        59,
        chat.0,
        "user",
        22,
        "other",
        "совсем другое",
        Some(2388),
        0,
        None,
        203,
    )
    .await;

    let hits = load_hits(
        &pool,
        chat,
        2383,
        "В МОЁМ ПЕРВОМ ЗАКАЗЕ НАПИТОК ТАРХУН",
        Some(10),
        &[5, 4],
    )
    .await;
    let ids: Vec<i64> = hits.iter().map(|hit| hit.message_id).collect();
    assert_eq!(ids, vec![63, 61, 50, 5]);
    let long_hit = hits.iter().find(|hit| hit.message_id == 63).unwrap();
    assert!(long_hit.text.contains(phrase_lower), "{}", long_hit.text);
    assert!(long_hit.text.chars().count() <= config().memory.search_chunk_chars);
    let original = hits.iter().find(|hit| hit.message_id == 50).unwrap();
    assert!(original.text.contains(phrase_lower));
    assert_eq!(original.author_id, 10);
}

#[tokio::test]
async fn absent_or_unverifiable_current_scope_matches_nothing() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(1);
    let phrase = "в моём первом заказе напиток тархун";
    insert_row(
        &pool,
        1,
        1,
        "user",
        10,
        "anna",
        phrase,
        Some(2375),
        0,
        None,
        100,
    )
    .await;
    let hits = load_hits(&pool, chat, 999, phrase, Some(0), &[]).await;
    assert!(hits.is_empty());
    insert_row(
        &pool,
        2,
        1,
        "user",
        20,
        "owner",
        "вопрос",
        Some(999),
        0,
        Some(-1),
        100,
    )
    .await;
    let hits = load_hits(&pool, chat, 999, phrase, Some(0), &[]).await;
    assert!(hits.is_empty());
    insert_row(
        &pool,
        8,
        1,
        "user",
        20,
        "owner",
        "вопрос",
        Some(3000),
        0,
        Some(5),
        104,
    )
    .await;
    insert_row(
        &pool,
        9,
        1,
        "user",
        11,
        "topic",
        phrase,
        Some(3001),
        0,
        Some(5),
        104,
    )
    .await;
    insert_row(
        &pool,
        4,
        1,
        "user",
        11,
        "topic",
        phrase,
        Some(2376),
        0,
        Some(5),
        101,
    )
    .await;
    insert_row(
        &pool,
        5,
        1,
        "user",
        12,
        "general",
        phrase,
        Some(2377),
        0,
        None,
        102,
    )
    .await;
    insert_row(
        &pool,
        6,
        1,
        "user",
        13,
        "other",
        phrase,
        Some(2378),
        0,
        Some(6),
        103,
    )
    .await;
    let hits = load_hits(&pool, chat, 3000, phrase, Some(0), &[]).await;
    assert_eq!(
        hits.iter().map(|hit| hit.message_id).collect::<Vec<_>>(),
        vec![4]
    );
}

#[tokio::test]
async fn scan_is_limited_to_newest_two_hundred_raw_rows_and_hit_cap() {
    let (_dir, pool) = test_pool().await;
    let chat = ChatId(1);
    let phrase = "тархун в первом заказе";
    insert_row(
        &pool,
        1,
        1,
        "user",
        10,
        "anna",
        phrase,
        Some(2375),
        0,
        None,
        100,
    )
    .await;
    for id in 2..=200 {
        insert_row(
            &pool,
            id,
            1,
            "assistant",
            0,
            "bot",
            "шум",
            Some(1000 + id),
            0,
            None,
            100,
        )
        .await;
    }
    insert_row(
        &pool,
        201,
        1,
        "user",
        20,
        "owner",
        "вопрос",
        Some(3000),
        0,
        None,
        100,
    )
    .await;
    let hits = load_hits(&pool, chat, 3000, phrase, Some(0), &[]).await;
    assert!(hits.is_empty());

    let (_cap_dir, cap_pool) = test_pool().await;
    insert_row(
        &cap_pool,
        20,
        1,
        "user",
        20,
        "owner",
        "вопрос",
        Some(3000),
        0,
        None,
        101,
    )
    .await;
    for id in 10..17 {
        insert_row(
            &cap_pool,
            id,
            1,
            "user",
            100 + id,
            &format!("author{id}"),
            &format!("{phrase} {id}"),
            Some(4000 + id),
            0,
            None,
            100,
        )
        .await;
    }
    let hits = load_hits(&cap_pool, chat, 3000, phrase, Some(0), &[]).await;
    assert_eq!(hits.len(), config().memory.search_recent_messages.min(5));
    assert_eq!(hits.first().map(|hit| hit.message_id), Some(16));
}

#[test]
fn fit_evidence_budget_drops_links_then_context_and_keeps_rows_and_recent() {
    let row = CanonicalOutputRow {
        message_id: "1".to_owned(),
        author: "ann".to_owned(),
        author_id: 1,
        created_at: 0,
        date: "d".to_owned(),
        text: "selected".to_owned(),
    };
    let context_rows: Vec<ContextOutputRow> = (0..30)
        .map(|index| ContextOutputRow {
            for_message_id: "1".to_owned(),
            message_id: format!("c{index}"),
            author: "ann".to_owned(),
            author_id: 1,
            created_at: 0,
            date: "d".to_owned(),
            text: "y".repeat(180),
        })
        .collect();
    let mut rendered = RenderedSelection {
        rows: vec![row],
        context_rows,
        linked_evidence: Some("linked".to_owned()),
        block: String::new(),
        block_chars: 0,
    };
    let mut recent = vec![RecentOutputRow {
        message_id: 2,
        created_at: 0,
        date: "d".to_owned(),
        author: "ann".to_owned(),
        author_id: 1,
        text: "тархун".to_owned(),
    }];
    chat_search_recent::fit_evidence_budget(&mut rendered, &mut recent);
    assert_eq!(rendered.rows.len(), 1);
    assert!(rendered.linked_evidence.is_none());
    assert!(rendered.context_rows.len() < 30);
    assert_eq!(recent.len(), 1);
    assert!(chat_search_recent::evidence_chars(&rendered, &recent) <= 4000);
}
