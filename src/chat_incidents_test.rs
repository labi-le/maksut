use crate::test_support::*;
use crate::*;

const KINDS: [&str; 7] = [
    "empty_reply",
    "sanitizer_stripped_all",
    "attachment_fetch_failed",
    "doc_unsupported",
    "sticker_nothing_delivered",
    "tool_rounds_exhausted",
    "llm_error",
];

/// Every failure kind round-trips with its detail and value.
///
/// # Panics
///
/// Panics when a row or aggregate is missing.
#[tokio::test]
async fn every_incident_kind_roundtrips() {
    let (_dir, pool) = test_pool().await;
    for (index, kind) in KINDS.iter().enumerate() {
        chat_incidents::record(
            &pool,
            chat_incidents::Incident {
                chat_id: -100,
                message_id: i32::try_from(index).unwrap(),
                kind,
                detail: "detail",
                value: i64::try_from(index).unwrap(),
            },
        )
        .await;
    }
    let groups = chat_incidents::summary(&pool, -100, 0).await.unwrap();
    assert_eq!(groups.len(), KINDS.len());
    for (index, kind) in KINDS.iter().enumerate() {
        let group = groups.iter().find(|group| group.kind == *kind).unwrap();
        assert_eq!(group.count, 1);
        assert_eq!(group.examples.len(), 1);
        assert_eq!(group.examples[0].message_id, i64::try_from(index).unwrap());
        assert_eq!(group.examples[0].detail, "detail");
    }
}

/// The digest keeps at most three newest examples per kind.
///
/// # Panics
///
/// Panics when aggregation or ordering differs.
#[tokio::test]
async fn summary_keeps_three_newest_examples() {
    let (_dir, pool) = test_pool().await;
    for message_id in 1_i32..=4_i32 {
        chat_incidents::record(
            &pool,
            chat_incidents::Incident {
                chat_id: -100,
                message_id,
                kind: "empty_reply",
                detail: "empty",
                value: 0,
            },
        )
        .await;
    }
    let groups = chat_incidents::summary(&pool, -100, 0).await.unwrap();
    let group = groups
        .iter()
        .find(|group| group.kind == "empty_reply")
        .unwrap();
    assert_eq!(group.count, 4);
    let ids: Vec<i64> = group
        .examples
        .iter()
        .map(|example| example.message_id)
        .collect();
    assert_eq!(ids, vec![4, 3, 2]);
}

/// Rows older than the retention window disappear; newer rows stay.
///
/// # Panics
///
/// Panics when retention deletes too much or too little.
#[tokio::test]
async fn purge_drops_only_expired_rows() {
    let (_dir, pool) = test_pool().await;
    let old = unix_now() - 31 * 86_400;
    let _inserted = sqlx::query(
        "INSERT INTO chat_incidents (chat_id, message_id, created_at, kind, detail, value) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(-100_i64)
    .bind(1_i64)
    .bind(old)
    .bind("empty_reply")
    .bind("empty")
    .bind(0_i64)
    .execute(&pool)
    .await
    .unwrap();
    chat_incidents::record(
        &pool,
        chat_incidents::Incident {
            chat_id: -100,
            message_id: 2,
            kind: "llm_error",
            detail: "timeout",
            value: 0,
        },
    )
    .await;
    chat_incidents::purge(&pool).await.unwrap();
    let groups = chat_incidents::summary(&pool, -100, 0).await.unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].kind, "llm_error");
}
