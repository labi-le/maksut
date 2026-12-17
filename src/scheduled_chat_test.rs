use crate::scheduled_chat::{create_task, preview_task};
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
/// Panics when the preview writes rows or omits requested fields.
#[tokio::test]
async fn preview_task_shows_fields_without_writing() {
    let (_dir, pool) = test_pool().await;
    let args = json!({
        "prompt": "  проверь новости  ",
        "cron_expr": "0 10 * * *",
    });
    let reply = preview_task(&pool, 42, &args).await;
    assert_eq!(task_count(&pool).await, 0);
    assert!(reply.contains("не создана"), "{reply}");
    assert!(reply.contains("чат: 42"), "{reply}");
    assert!(reply.contains("промпт: проверь новости"), "{reply}");
    assert!(reply.contains("cron: 0 10 * * *"), "{reply}");
    assert!(reply.contains("$0.20 в день"), "{reply}");
    assert_eq!(reply.matches("\n- ").count(), 3, "{reply}");
}

/// # Panics
///
/// Panics when explicit chat or spend cap arguments are ignored.
#[tokio::test]
async fn preview_task_uses_explicit_chat_and_cap() {
    let (_dir, pool) = test_pool().await;
    let args = json!({
        "prompt": "сводка",
        "cron_expr": "0 9 * * *",
        "chat_id": 77_i64,
        "spend_cap_usd": 0.5_f64,
    });
    let reply = preview_task(&pool, 42, &args).await;
    assert!(reply.contains("чат: 77"), "{reply}");
    assert!(reply.contains("$0.50 в день"), "{reply}");
    assert_eq!(task_count(&pool).await, 0);
}

/// # Panics
///
/// Panics when invalid arguments are accepted by preview.
#[tokio::test]
async fn preview_task_rejects_invalid_arguments() {
    let (_dir, pool) = test_pool().await;
    for (args, expected) in [
        (json!({"cron_expr": "0 10 * * *"}), "укажи prompt"),
        (
            json!({"prompt": 1_i32, "cron_expr": "0 10 * * *"}),
            "укажи prompt",
        ),
        (json!({"prompt": "x"}), "укажи cron_expr"),
        (
            json!({"prompt": "x", "cron_expr": 5_i32}),
            "укажи cron_expr",
        ),
        (
            json!({"prompt": "  ", "cron_expr": "0 10 * * *"}),
            "промпт не должен быть пустым",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * *"}),
            "cron должен содержать 5 полей",
        ),
        (
            json!({"prompt": "x", "cron_expr": "*/15 * * * *"}),
            "cron слишком частый",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "chat_id": 0_i64}),
            "chat_id обязателен",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "chat_id": "42"}),
            "chat_id обязателен",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "spend_cap_usd": "много"}),
            "лимит расходов должен быть числом",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "spend_cap_usd": -1_f64}),
            "лимит расходов должен быть неотрицательным числом",
        ),
    ] {
        let reply = preview_task(&pool, 42, &args).await;
        assert!(reply.contains(expected), "{reply}");
        assert!(!reply.contains("Предпросмотр"), "{reply}");
    }
    assert_eq!(task_count(&pool).await, 0);
}

/// # Panics
///
/// Panics when preview ignores the per-chat active task cap.
#[tokio::test]
async fn preview_task_rejects_when_active_cap_reached() {
    let (_dir, pool) = test_pool().await;
    let limit = config().scheduled.max_tasks_per_chat;
    for index in 0..limit {
        let args = json!({
            "prompt": format!("задача {index}"),
            "cron_expr": "0 10 * * *",
            "chat_id": 7_i64,
        });
        let reply = create_task(&pool, 7, 1, &args).await;
        assert!(reply.contains("Задача создана"), "{reply}");
    }
    let before = task_count(&pool).await;
    let args = json!({
        "prompt": "лишняя",
        "cron_expr": "0 10 * * *",
        "chat_id": 7_i64,
    });
    let reply = preview_task(&pool, 7, &args).await;
    assert!(
        reply.contains(&format!("в чате уже {limit} активных задач")),
        "{reply}"
    );
    assert_eq!(task_count(&pool).await, before);
}

/// # Panics
///
/// Panics when creation does not store an approved enabled task.
#[tokio::test]
async fn create_task_writes_approved_enabled_task() {
    let (_dir, pool) = test_pool().await;
    let args = json!({
        "prompt": "  проверь логи  ",
        "cron_expr": "0 10 * * *",
        "chat_id": 42_i64,
        "spend_cap_usd": 0.3_f64,
    });
    let reply = create_task(&pool, 42, 99, &args).await;
    assert!(reply.contains("Задача создана"), "{reply}");
    assert!(reply.contains("чат: 42"), "{reply}");
    assert!(reply.contains("промпт: проверь логи"), "{reply}");
    assert!(reply.contains("cron: 0 10 * * *"), "{reply}");
    assert!(reply.contains("$0.30 в день"), "{reply}");

    let row = sqlx::query(
        "SELECT id, chat_id, author_id, prompt, cron_expr, enabled, approval_status, \
                spend_cap_microdollars, next_run_at \
         FROM scheduled_tasks",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let id: i64 = row.get("id");
    let chat_id: i64 = row.get("chat_id");
    let author_id: i64 = row.get("author_id");
    let prompt: String = row.get("prompt");
    let cron_expr: String = row.get("cron_expr");
    let enabled: i64 = row.get("enabled");
    let approval_status: String = row.get("approval_status");
    let spend_cap: i64 = row.get("spend_cap_microdollars");
    let next_run_at: Option<i64> = row.get("next_run_at");
    assert!(reply.contains(&format!("id {id}")), "{reply}");
    assert_eq!(chat_id, 42);
    assert_eq!(author_id, 99);
    assert_eq!(prompt, "проверь логи");
    assert_eq!(cron_expr, "0 10 * * *");
    assert_eq!(enabled, 1);
    assert_eq!(approval_status, "approved");
    assert_eq!(spend_cap, 300_000);
    let next_run = next_run_at.unwrap();
    assert!(reply.contains(&format_weekday_time(next_run)), "{reply}");
}

/// # Panics
///
/// Panics when invalid arguments create rows.
#[tokio::test]
async fn create_task_rejects_invalid_arguments() {
    let (_dir, pool) = test_pool().await;
    for (args, expected) in [
        (json!({"cron_expr": "0 10 * * *"}), "укажи prompt"),
        (json!({"prompt": "x"}), "укажи cron_expr"),
        (
            json!({"prompt": "x", "cron_expr": "*/15 * * * *"}),
            "cron слишком частый",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "chat_id": -1_i64}),
            "chat_id обязателен",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "spend_cap_usd": "abc"}),
            "лимит расходов должен быть числом",
        ),
        (
            json!({"prompt": "x", "cron_expr": "0 10 * * *", "spend_cap_usd": 1001_f64}),
            "лимит расходов больше $1000 в день",
        ),
    ] {
        let reply = create_task(&pool, 42, 1, &args).await;
        assert!(reply.contains(expected), "{reply}");
    }
    assert_eq!(task_count(&pool).await, 0);
}
