use crate::scheduled_chat::{create_task, delete_task, update_task};
use crate::test_support::test_pool;
use crate::*;
use serde_json::json;
use sqlx::Row as _;

/// # Panics
///
/// Panics when the row count query fails.
async fn task_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_tasks")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// # Panics
///
/// Panics when updates do not persist fields or recompute the next run.
#[tokio::test]
async fn update_task_changes_fields_and_toggles_schedule() {
    let (_dir, pool) = test_pool().await;
    let created = create_task(
        &pool,
        42,
        99,
        &json!({"prompt": "старый промпт", "cron_expr": "0 10 * * *"}),
    )
    .await;
    assert!(created.contains("Задача создана"), "{created}");
    let row = sqlx::query("SELECT id, next_run_at FROM scheduled_tasks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let id: i64 = row.get("id");
    let old_next: Option<i64> = row.get("next_run_at");
    let update = json!({
        "id": id,
        "prompt": "  новый промпт  ",
        "cron_expr": "0 12 * * *",
        "spend_cap_usd": 0.4_f64,
    });
    let reply = update_task(&pool, 42, &update).await;
    assert!(
        reply.contains(&format!("Задача обновлена (id {id})")),
        "{reply}"
    );
    assert!(reply.contains("чат: 42"), "{reply}");
    assert!(reply.contains("промпт: новый промпт"), "{reply}");
    assert!(reply.contains("cron: 0 12 * * *"), "{reply}");
    assert!(reply.contains("состояние: включена; approved"), "{reply}");
    assert!(reply.contains("$0.40 в день"), "{reply}");
    assert!(reply.contains("ближайший запуск:"), "{reply}");
    assert!(!reply.contains("ближайший запуск: нет"), "{reply}");
    let updated_row = sqlx::query(
        "SELECT prompt, cron_expr, enabled, spend_cap_microdollars, next_run_at \
         FROM scheduled_tasks WHERE id = ?",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let prompt: String = updated_row.get("prompt");
    let cron_expr: String = updated_row.get("cron_expr");
    let enabled: i64 = updated_row.get("enabled");
    let spend_cap: i64 = updated_row.get("spend_cap_microdollars");
    let next_run: Option<i64> = updated_row.get("next_run_at");
    assert_eq!(prompt, "новый промпт");
    assert_eq!(cron_expr, "0 12 * * *");
    assert_eq!(enabled, 1);
    assert_eq!(spend_cap, 400_000);
    assert!(next_run.is_some());
    assert_ne!(next_run, old_next);

    let disable = update_task(&pool, 42, &json!({"id": id, "enabled": false})).await;
    assert!(
        disable.contains("состояние: выключена; approved"),
        "{disable}"
    );
    assert!(disable.contains("ближайший запуск: нет"), "{disable}");
    assert_eq!(task_count(&pool).await, 1);
    let disabled_next: Option<i64> =
        sqlx::query_scalar("SELECT next_run_at FROM scheduled_tasks WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(disabled_next.is_none());
    let enable = update_task(&pool, 42, &json!({"id": id, "enabled": true})).await;
    assert!(enable.contains("состояние: включена; approved"), "{enable}");
    assert!(!enable.contains("ближайший запуск: нет"), "{enable}");
}

/// # Panics
///
/// Panics when chat scoping is bypassed by updates or deletes.
#[tokio::test]
async fn update_and_delete_tasks_scope_chats() {
    let (_dir, pool) = test_pool().await;
    let private = create_task(
        &pool,
        42,
        99,
        &json!({"prompt": "личная", "cron_expr": "0 10 * * *"}),
    )
    .await;
    assert!(private.contains("Задача создана"), "{private}");
    let group = create_task(
        &pool,
        -100,
        99,
        &json!({"prompt": "групповая", "cron_expr": "0 10 * * *"}),
    )
    .await;
    assert!(group.contains("Задача создана"), "{group}");
    let rows = sqlx::query("SELECT id FROM scheduled_tasks ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    let private_id: i64 = rows[0].get("id");
    let group_id: i64 = rows[1].get("id");

    let blocked = update_task(&pool, -100, &json!({"id": private_id, "prompt": "взлом"})).await;
    assert_eq!(blocked, "задача не найдена");
    let blocked_delete = delete_task(&pool, -100, &json!({"id": private_id})).await;
    assert_eq!(blocked_delete, "задача не найдена");
    let unchanged: String = sqlx::query_scalar("SELECT prompt FROM scheduled_tasks WHERE id = ?")
        .bind(private_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(unchanged, "личная");
    let group_update = update_task(&pool, -100, &json!({"id": group_id, "prompt": "новая"})).await;
    assert!(group_update.contains("Задача обновлена"), "{group_update}");
    let private_update =
        update_task(&pool, 42, &json!({"id": group_id, "prompt": "из лички"})).await;
    assert!(
        private_update.contains("Задача обновлена"),
        "{private_update}"
    );

    let deleted = delete_task(&pool, 42, &json!({"id": private_id})).await;
    assert!(
        deleted.contains(&format!("Задача удалена (id {private_id})")),
        "{deleted}"
    );
    assert!(deleted.contains("чат: 42"), "{deleted}");
    assert_eq!(
        delete_task(&pool, 42, &json!({"id": private_id})).await,
        "задача не найдена"
    );
    assert_eq!(task_count(&pool).await, 1);
    let group_delete = delete_task(&pool, 42, &json!({"id": group_id})).await;
    assert!(group_delete.contains("Задача удалена"), "{group_delete}");
    assert_eq!(task_count(&pool).await, 0);
}

/// # Panics
///
/// Panics when invalid update or delete arguments are accepted.
#[tokio::test]
async fn update_and_delete_tasks_validate_arguments() {
    let (_dir, pool) = test_pool().await;
    let created = create_task(
        &pool,
        42,
        99,
        &json!({"prompt": "личная", "cron_expr": "0 10 * * *"}),
    )
    .await;
    assert!(created.contains("Задача создана"), "{created}");
    let id: i64 = sqlx::query_scalar("SELECT id FROM scheduled_tasks")
        .fetch_one(&pool)
        .await
        .unwrap();
    for (args, expected) in [
        (json!({"prompt": "x"}), "укажи id задачи"),
        (json!({"id": 0_i64, "prompt": "x"}), "укажи id задачи"),
        (json!({"id": -1_i64, "prompt": "x"}), "укажи id задачи"),
        (json!({"id": "abc", "prompt": "x"}), "укажи id задачи"),
        (
            json!({"id": id.to_string(), "prompt": "x"}),
            "укажи id задачи",
        ),
        (json!({"id": 999_i64, "prompt": "x"}), "задача не найдена"),
        (json!({"id": id}), "укажи что изменить"),
        (
            json!({"id": id, "prompt": 5_i64}),
            "prompt должен быть строкой",
        ),
        (
            json!({"id": id, "cron_expr": 5_i64}),
            "cron_expr должен быть строкой",
        ),
        (
            json!({"id": id, "enabled": "off"}),
            "enabled должен быть true или false",
        ),
        (
            json!({"id": id, "spend_cap_usd": "много"}),
            "лимит расходов должен быть числом",
        ),
        (
            json!({"id": id, "spend_cap_usd": -1_f64}),
            "неотрицательным",
        ),
        (json!({"id": id, "spend_cap_usd": 1001_f64}), "больше $1000"),
        (
            json!({"id": id, "prompt": "  "}),
            "промпт не должен быть пустым",
        ),
        (
            json!({"id": id, "cron_expr": "*/15 * * * *"}),
            "cron слишком частый",
        ),
        (
            json!({"id": id, "prompt": "взлом", "extra": true}),
            "укажи только id, prompt, cron_expr, enabled, spend_cap_usd",
        ),
        (
            json!({"id": id, "chat_id": 7_i64}),
            "укажи только id, prompt, cron_expr, enabled, spend_cap_usd",
        ),
        (
            json!({"id": id, "enabled": false, "scope": "all"}),
            "укажи только id, prompt, cron_expr, enabled, spend_cap_usd",
        ),
    ] {
        let reply = update_task(&pool, 42, &args).await;
        assert!(reply.contains(expected), "{reply}");
    }
    assert_eq!(
        delete_task(&pool, 42, &json!({"id": 999_i64})).await,
        "задача не найдена"
    );
    assert_eq!(delete_task(&pool, 42, &json!({})).await, "укажи id задачи");
    assert_eq!(
        delete_task(&pool, 42, &json!({"id": id.to_string()})).await,
        "укажи id задачи"
    );
    assert_eq!(
        delete_task(&pool, 42, &json!({"id": id, "force": true})).await,
        "укажи только id"
    );
    assert_eq!(
        delete_task(&pool, 42, &json!({"id": id, "prompt": "x"})).await,
        "укажи только id"
    );
    assert_eq!(task_count(&pool).await, 1);
    let row = sqlx::query("SELECT prompt, chat_id, enabled FROM scheduled_tasks WHERE id = ?")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let prompt: String = row.get("prompt");
    let chat_id: i64 = row.get("chat_id");
    let enabled: i64 = row.get("enabled");
    assert_eq!(prompt, "личная");
    assert_eq!(chat_id, 42);
    assert_eq!(enabled, 1);
}
