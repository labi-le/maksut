use crate::chat_selector_discovery as discovery;
use crate::test_support::*;
use crate::*;
use sqlx::sqlite::SqliteQueryResult;

async fn query_plan(pool: &SqlitePool, sql: &str, binds: &[i64]) -> Vec<String> {
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let mut query = sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(explain));
    for bind in binds {
        query = query.bind(*bind);
    }
    query
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(_, _, _, detail)| detail)
        .collect()
}

fn assert_bounded_clean_plan(details: &[String], with_cursor: bool) {
    if with_cursor {
        assert!(
            details.iter().any(|detail| detail.contains(
                "SEARCH chat_selector_state USING COVERING INDEX chat_selector_state_clean"
            )),
            "{details:?}"
        );
    } else {
        assert!(
            details.iter().any(|detail| {
                detail.contains(
                    "SCAN chat_selector_state USING COVERING INDEX chat_selector_state_clean",
                )
            }),
            "{details:?}"
        );
    }
    assert!(
        details.iter().all(|detail| {
            !detail.contains("TEMP B-TREE")
                && !detail.contains("chat_selector_state_discovery")
                && !detail.contains("SCAN chat_selector_state USING TABLE")
        }),
        "{details:?}"
    );
}

fn assert_bounded_missing_plan(details: &[String]) {
    let message_lines: Vec<&String> = details
        .iter()
        .filter(|detail| detail.contains("chat_messages"))
        .collect();
    assert!(
        message_lines.iter().any(|detail| detail
            .contains("SEARCH chat_messages USING INDEX chat_messages_selector_eligible")),
        "{details:?}"
    );
    assert!(
        message_lines.iter().all(|detail| {
            detail.contains("SEARCH chat_messages USING INDEX chat_messages_selector_eligible")
        }),
        "{details:?}"
    );
    assert!(
        details.iter().all(|detail| !detail.contains("TEMP B-TREE")),
        "{details:?}"
    );
}

#[tokio::test]
async fn discovery_queries_seek_bounded_pages_without_analyze_on_large_sets() {
    let (_dir, pool) = test_pool().await;
    let _: SqliteQueryResult = sqlx::query(
        "WITH RECURSIVE n(x) AS (SELECT -30000 UNION ALL SELECT x + 1 FROM n WHERE x < -10001) \
         INSERT INTO chat_selector_state \
         (chat_id, collection, model, policy_version, snapshot_min_id, snapshot_max_id, \
          snapshot_ready, dirty, updated_at) \
         SELECT x, 'c', 'm', 'p', NULL, 0, 1, 0, 1 FROM n",
    )
    .execute(&pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 20000) \
         INSERT INTO chat_messages \
         (chat_id, author_id, author_name, role, text, message_id, flags, created_at) \
         SELECT -4242, 1, 'ann', 'user', 'history', NULL, 0, 1 FROM n",
    )
    .execute(&pool)
    .await
    .unwrap();
    let _: SqliteQueryResult = sqlx::query(
        "INSERT INTO chat_messages \
         (chat_id, author_id, author_name, role, text, message_id, flags, created_at) \
         VALUES (555, 1, 'ann', 'user', 'one', NULL, 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let clean_start_plan = query_plan(&pool, discovery::CLEAN_PAGE_START_SQL, &[68]).await;
    assert_bounded_clean_plan(&clean_start_plan, false);
    let clean_cursor_plan = query_plan(&pool, discovery::CLEAN_PAGE_CURSOR_SQL, &[0, 68]).await;
    assert_bounded_clean_plan(&clean_cursor_plan, true);
    let missing_start_plan = query_plan(&pool, discovery::MISSING_PAGE_START_SQL, &[68]).await;
    assert_bounded_missing_plan(&missing_start_plan);
    let missing_cursor_plan =
        query_plan(&pool, discovery::MISSING_PAGE_CURSOR_SQL, &[-4242, 68]).await;
    assert_bounded_missing_plan(&missing_cursor_plan);

    let clean_start: Vec<(i64, Option<i64>)> = sqlx::query_as(discovery::CLEAN_PAGE_START_SQL)
        .bind(68_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(clean_start.len(), 68);
    assert_eq!(clean_start.first().map(|row| row.0), Some(-30_000));
    assert_eq!(clean_start.last().map(|row| row.0), Some(-29_933));
    let clean_cursor: Vec<(i64, Option<i64>)> = sqlx::query_as(discovery::CLEAN_PAGE_CURSOR_SQL)
        .bind(-20_000_i64)
        .bind(68_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(clean_cursor.len(), 68);
    assert_eq!(clean_cursor.first().map(|row| row.0), Some(-19_999));
    assert_eq!(clean_cursor.last().map(|row| row.0), Some(-19_932));

    let missing_start: Vec<(i64, i64)> = sqlx::query_as(discovery::MISSING_PAGE_START_SQL)
        .bind(68_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(missing_start, vec![(-4242, 0), (555, 0)]);
    let missing_cursor: Vec<(i64, i64)> = sqlx::query_as(discovery::MISSING_PAGE_CURSOR_SQL)
        .bind(-4242_i64)
        .bind(68_i64)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(missing_cursor, vec![(555, 0)]);
}
