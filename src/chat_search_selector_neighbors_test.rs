use crate::chat_horizon::CanonicalRow;
use crate::chat_search_selector_neighbors::{NeighborQuery, load_candidates};
use crate::chat_search_selector_policy as policy;
use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

async fn insert_row(
    pool: &SqlitePool,
    id: i64,
    message_id: Option<i64>,
    flags: i64,
    role: &str,
    text: &str,
    created_at: i64,
) {
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages (id, chat_id, author_id, author_name, role, text, message_id, flags, created_at, compacted_at) \
         VALUES (?, 1, 10, 'ann', ?, ?, ?, ?, ?, NULL)",
    )
    .bind(id)
    .bind(role)
    .bind(text)
    .bind(message_id)
    .bind(flags)
    .bind(created_at)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn canonical_neighbors_beyond_horizon_match_frozen_policy_with_filters() {
    let (_dir, pool) = test_pool().await;
    let now = 10_000_i64;
    insert_row(&pool, 61, None, 0, "user", "p1", 10).await;
    insert_row(&pool, 62, None, 0, "user", "p2", 15).await;
    insert_row(&pool, 63, None, 0, "user", "replayed", 20).await;
    insert_row(&pool, 64, None, 0, "user", "candidate", 30).await;
    insert_row(&pool, 65, None, 0, "user", "f1", 30).await;
    insert_row(&pool, 66, None, 0, "assistant", "f2", 40).await;
    insert_row(&pool, 67, Some(777), 0, "user", "current", 30).await;
    insert_row(&pool, 68, None, 4, "user", "flagged", 30).await;
    insert_row(&pool, 70, None, 0, "user", "future", now + 10).await;
    insert_row(&pool, 71, None, 0, "user", "spaces   ", 30).await;
    let snapshot = vec![CanonicalRow {
        id: 64,
        author_id: 10,
        author_name: "ann".to_owned(),
        created_at: 30,
        telegram_message_id: None,
        text: "candidate".to_owned(),
    }];
    let loaded = load_candidates(&NeighborQuery {
        pool: &pool,
        chat_id: 1,
        snapshot_rows: &snapshot,
        union_ids: &[64],
        current_message_id: 777,
        replay_ids: &[63],
        now,
        deadline: time::Instant::now() + Duration::from_secs(5),
    })
    .await
    .unwrap();
    let full_eligible = vec![
        policy::PolicyRow {
            message_id: 61,
            author: "ann".to_owned(),
            author_id: 10,
            created_at: 10,
            text: "p1".to_owned(),
        },
        policy::PolicyRow {
            message_id: 62,
            author: "ann".to_owned(),
            author_id: 10,
            created_at: 15,
            text: "p2".to_owned(),
        },
        policy::PolicyRow {
            message_id: 64,
            author: "ann".to_owned(),
            author_id: 10,
            created_at: 30,
            text: "candidate".to_owned(),
        },
        policy::PolicyRow {
            message_id: 65,
            author: "ann".to_owned(),
            author_id: 10,
            created_at: 30,
            text: "f1".to_owned(),
        },
        policy::PolicyRow {
            message_id: 66,
            author: "ann".to_owned(),
            author_id: 0,
            created_at: 40,
            text: "f2".to_owned(),
        },
    ];
    let expected = policy::build_candidates(&full_eligible, &[64]).unwrap();
    assert_eq!(loaded, expected);
    let prev: Vec<i64> = loaded[0]
        .context_previous
        .iter()
        .map(|row| row.message_id)
        .collect();
    assert_eq!(prev, vec![61, 62]);
    let following: Vec<i64> = loaded[0]
        .context_following
        .iter()
        .map(|row| row.message_id)
        .collect();
    assert_eq!(following, vec![65, 66]);
}

#[tokio::test]
async fn incomplete_neighbor_scan_fails_closed_instead_of_truncating() {
    let (_dir, pool) = test_pool().await;
    insert_row(&pool, 1, None, 0, "user", "valid old", 10).await;
    for id in 2..=65 {
        insert_row(&pool, id, None, 4, "user", "ineligible", 20).await;
    }
    let snapshot = vec![CanonicalRow {
        id: 100,
        author_id: 10,
        author_name: "ann".to_owned(),
        created_at: 20,
        telegram_message_id: None,
        text: "candidate".to_owned(),
    }];
    assert_eq!(
        load_candidates(&NeighborQuery {
            pool: &pool,
            chat_id: 1,
            snapshot_rows: &snapshot,
            union_ids: &[100],
            current_message_id: 0,
            replay_ids: &[],
            now: 10_000,
            deadline: time::Instant::now() + Duration::from_secs(5),
        })
        .await
        .unwrap_err(),
        "selector_neighbor_overflow"
    );
}

#[tokio::test]
async fn neighbor_long_context_uses_frozen_word_boundary_shortening() {
    let (_dir, pool) = test_pool().await;
    let long = "привет мир ".repeat(30);
    assert!(long.chars().count() > 200);
    insert_row(&pool, 9, None, 0, "user", &long, 10).await;
    insert_row(&pool, 10, None, 0, "user", "candidate", 20).await;
    let snapshot = vec![CanonicalRow {
        id: 10,
        author_id: 10,
        author_name: "ann".to_owned(),
        created_at: 20,
        telegram_message_id: None,
        text: "candidate".to_owned(),
    }];
    let loaded = load_candidates(&NeighborQuery {
        pool: &pool,
        chat_id: 1,
        snapshot_rows: &snapshot,
        union_ids: &[10],
        current_message_id: 0,
        replay_ids: &[],
        now: 10_000,
        deadline: time::Instant::now() + Duration::from_secs(5),
    })
    .await
    .unwrap();
    let expected = policy::shorten(&long, 200);
    assert_eq!(loaded[0].context_previous.len(), 1);
    assert_eq!(loaded[0].context_previous[0].text, expected);
    let naive: String = long.chars().take(200).collect();
    assert_ne!(expected, naive);
}

#[tokio::test]
async fn max_sixty_candidates_cyrillic_long_rows_stay_within_byte_budget() {
    let (_dir, pool) = test_pool().await;
    let long = "привет мир ".repeat(30);
    let mut snapshot = Vec::new();
    let mut union_ids = Vec::new();
    for index in 0_i64..60 {
        let candidate_id = 1_000 + index * 10;
        for offset in [-3_i64, -2, -1, 0, 1, 2] {
            insert_row(&pool, candidate_id + offset, None, 0, "user", &long, 1_000).await;
        }
        snapshot.push(CanonicalRow {
            id: candidate_id,
            author_id: 10,
            author_name: "ann".to_owned(),
            created_at: 1_000,
            telegram_message_id: None,
            text: long.clone(),
        });
        union_ids.push(candidate_id);
    }
    let loaded = load_candidates(&NeighborQuery {
        pool: &pool,
        chat_id: 1,
        snapshot_rows: &snapshot,
        union_ids: &union_ids,
        current_message_id: 0,
        replay_ids: &[],
        now: 10_000,
        deadline: time::Instant::now() + Duration::from_secs(10),
    })
    .await
    .unwrap();
    assert_eq!(loaded.len(), 60);
    let expected = policy::shorten(&long, 200);
    for candidate in &loaded {
        assert_eq!(candidate.context_previous.len(), 3);
        assert_eq!(candidate.context_following.len(), 2);
        assert!(
            candidate
                .context_previous
                .iter()
                .all(|row| row.text == expected)
        );
        assert!(
            candidate
                .context_following
                .iter()
                .all(|row| row.text == expected)
        );
    }
}
