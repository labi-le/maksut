//! `/api/scheduled-tasks` endpoints for the owner web panel.
//!
//! Every handler goes through `scheduled_tasks`/`scheduled_runner`; no SQL is
//! written in the web layer.

use crate::scheduled_runner::{ManualError, spawn_manual};
use crate::scheduled_runs::{ScheduledRun, ScheduledTaskView, list, runs_for_task, view};
use crate::scheduled_tasks::{
    self, NewScheduledTask, ScheduledTask, ScheduledTaskEdit, TaskError, microdollars_to_usd,
    usd_to_microdollars,
};
use crate::web::WebState;
use crate::web_api::error;
use crate::*;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};

/// List response advertising defaults and stored tasks.
#[derive(serde::Serialize)]
struct TaskListResponse {
    /// Configured limits and defaults in panel units.
    defaults: TaskDefaults,
    /// Tasks ordered newest first.
    tasks: Vec<TaskWire>,
}

/// Effective defaults shown above the task list.
#[derive(serde::Serialize)]
struct TaskDefaults {
    /// Minimum spacing between cron slots.
    min_interval_minutes: u32,
    /// Maximum enabled tasks per chat.
    max_tasks_per_chat: usize,
    /// Maximum prompt length.
    max_prompt_chars: usize,
    /// Default per-task daily cap in USD.
    task_spend_cap_usd: f64,
    /// Chat-wide daily cap in USD.
    chat_spend_cap_usd: f64,
    /// Runs retained per task.
    history_limit: usize,
}

/// One task in the panel wire shape.
#[derive(serde::Serialize)]
struct TaskWire {
    /// Primary key.
    id: i64,
    /// Target chat.
    chat_id: i64,
    /// Creator.
    author_id: i64,
    /// Normalized instruction.
    prompt: String,
    /// Five-field cron expression.
    cron_expr: String,
    /// Whether scheduled execution is enabled.
    enabled: bool,
    /// Approval status.
    approval_status: String,
    /// Per-task daily cap in USD.
    spend_cap_usd: f64,
    /// Per-task daily cap in micro-dollars.
    spend_cap_microdollars: i64,
    /// Spend in the current display day, USD.
    spent_today_usd: f64,
    /// Spend in the current display day, micro-dollars.
    spent_today_microdollars: i64,
    /// Creation timestamp.
    created_at: i64,
    /// Approval timestamp.
    approved_at: Option<i64>,
    /// Last run start.
    last_run_at: Option<i64>,
    /// Next scheduled slot.
    next_run_at: Option<i64>,
    /// Upcoming slots for preview.
    next_runs: Vec<i64>,
    /// Newest run, when one exists.
    last_run: Option<RunWire>,
}

/// One run in the panel wire shape.
#[derive(serde::Serialize)]
struct RunWire {
    /// Primary key.
    id: i64,
    /// Owning task.
    task_id: i64,
    /// `scheduled` or `manual`.
    trigger: String,
    /// Run status.
    status: String,
    /// Static error/skip code.
    error_code: String,
    /// Bounded sanitized answer preview.
    preview: String,
    /// Cost in USD.
    cost_usd: f64,
    /// Cost in micro-dollars.
    cost_microdollars: i64,
    /// Start timestamp.
    started_at: i64,
    /// Finish timestamp.
    finished_at: Option<i64>,
}

/// Query for the task listing.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct TaskListQuery {
    /// Restrict the listing to one chat.
    chat_id: Option<i64>,
}

/// Request body for creating a task.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct TaskCreate {
    /// Target chat.
    chat_id: i64,
    /// Instruction to execute.
    prompt: String,
    /// Five-field cron expression.
    cron_expr: String,
    /// Initial enabled state.
    #[serde(default = "default_true")]
    enabled: bool,
    /// Optional daily cap in USD; defaults from `[scheduled]`.
    spend_cap_usd: Option<f64>,
}

/// Whether a newly created task is enabled unless the caller said otherwise.
const fn default_true() -> bool {
    true
}

/// Partial update body for one task.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct TaskEdit {
    /// Replacement prompt.
    prompt: Option<String>,
    /// Replacement cron expression.
    cron_expr: Option<String>,
    /// Replacement enabled state.
    enabled: Option<bool>,
    /// Replacement daily cap in USD.
    spend_cap_usd: Option<f64>,
}

/// Response of one manual run request.
#[derive(serde::Serialize)]
struct RunAccepted {
    /// Run row that will carry the result.
    run_id: i64,
}

/// Runs listing response.
#[derive(serde::Serialize)]
struct RunsResponse {
    /// Owning task.
    task_id: i64,
    /// Runs newest first.
    runs: Vec<RunWire>,
}

/// Converts a domain error into a response.
fn task_error_response(error: TaskError) -> Response {
    match error {
        TaskError::Rejected(reason) => error_response(StatusCode::BAD_REQUEST, reason),
        TaskError::NotFound => error_response(StatusCode::NOT_FOUND, "задача не найдена"),
        TaskError::Storage(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось выполнить операцию с задачей",
        ),
    }
}

/// Concise alias for the shared JSON error response.
fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    error(status, message)
}

/// Builds the defaults block from configuration.
fn defaults() -> TaskDefaults {
    let scheduled = &config().scheduled;
    TaskDefaults {
        min_interval_minutes: scheduled.min_interval_minutes,
        max_tasks_per_chat: scheduled.max_tasks_per_chat,
        max_prompt_chars: scheduled.max_prompt_chars,
        task_spend_cap_usd: scheduled.task_spend_cap_usd,
        chat_spend_cap_usd: scheduled.chat_spend_cap_usd,
        history_limit: scheduled.history_limit,
    }
}

/// Projects one stored run.
fn run_wire(run: ScheduledRun) -> RunWire {
    RunWire {
        id: run.id,
        task_id: run.task_id,
        trigger: run.trigger,
        status: run.status,
        error_code: run.error_code,
        preview: run.preview,
        cost_usd: microdollars_to_usd(run.cost_microdollars),
        cost_microdollars: run.cost_microdollars,
        started_at: run.started_at,
        finished_at: run.finished_at,
    }
}

/// Projects one task with its latest run and preview slots.
fn task_wire(view: ScheduledTaskView, now: i64) -> TaskWire {
    let next_runs = if view.task.enabled {
        scheduled_tasks::preview_slots(&view.task.cron_expr, now, 3)
    } else {
        Vec::new()
    };
    TaskWire {
        id: view.task.id,
        chat_id: view.task.chat_id,
        author_id: view.task.author_id,
        prompt: view.task.prompt,
        cron_expr: view.task.cron_expr,
        enabled: view.task.enabled,
        approval_status: view.task.approval_status,
        spend_cap_usd: microdollars_to_usd(view.task.spend_cap_microdollars),
        spend_cap_microdollars: view.task.spend_cap_microdollars,
        spent_today_usd: microdollars_to_usd(view.spent_today_microdollars),
        spent_today_microdollars: view.spent_today_microdollars,
        created_at: view.task.created_at,
        approved_at: view.task.approved_at,
        last_run_at: view.task.last_run_at,
        next_run_at: view.task.next_run_at,
        next_runs,
        last_run: view.last_run.map(run_wire),
    }
}

/// Projects a freshly created task without a run row.
fn task_wire_new(task: ScheduledTask, now: i64) -> TaskWire {
    task_wire(
        ScheduledTaskView {
            task,
            last_run: None,
            spent_today_microdollars: 0,
        },
        now,
    )
}

/// Lists scheduled tasks, optionally filtered by chat.
pub(crate) async fn list_tasks(
    State(state): State<WebState>,
    Query(query): Query<TaskListQuery>,
) -> Response {
    match list(&state.settings.database, query.chat_id).await {
        Ok(views) => {
            let now = unix_now();
            Json(TaskListResponse {
                defaults: defaults(),
                tasks: views.into_iter().map(|view| task_wire(view, now)).collect(),
            })
            .into_response()
        }
        Err(failure) => task_error_response(failure),
    }
}

/// Creates an owner-approved scheduled task.
pub(crate) async fn create_task(
    State(state): State<WebState>,
    Json(body): Json<TaskCreate>,
) -> Response {
    let spend_cap = match body.spend_cap_usd {
        Some(usd) => match usd_to_microdollars(usd) {
            Ok(micros) => micros,
            Err(reason) => return error_response(StatusCode::BAD_REQUEST, reason),
        },
        None => scheduled_tasks::default_spend_cap_microdollars(),
    };
    let author_id = i64::try_from(state.settings.owner_id.0).unwrap_or(1);
    let input = NewScheduledTask {
        chat_id: body.chat_id,
        author_id,
        prompt: body.prompt,
        cron_expr: body.cron_expr,
        enabled: body.enabled,
        spend_cap_microdollars: spend_cap,
    };
    match scheduled_tasks::create(&state.settings.database, input).await {
        Ok(task) => {
            let now = unix_now();
            (StatusCode::CREATED, Json(task_wire_new(task, now))).into_response()
        }
        Err(failure) => task_error_response(failure),
    }
}

/// Updates one task's prompt, cron, enabled state, or spend cap.
pub(crate) async fn update_task(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Json(body): Json<TaskEdit>,
) -> Response {
    let spend_cap_microdollars = match body.spend_cap_usd {
        Some(usd) => match usd_to_microdollars(usd) {
            Ok(micros) => Some(micros),
            Err(reason) => return error_response(StatusCode::BAD_REQUEST, reason),
        },
        None => None,
    };
    let edit = ScheduledTaskEdit {
        prompt: body.prompt,
        cron_expr: body.cron_expr,
        enabled: body.enabled,
        spend_cap_microdollars,
    };
    match scheduled_tasks::update(&state.settings.database, id, edit).await {
        Ok(_) => {
            let now = unix_now();
            match view(&state.settings.database, id).await {
                Ok(Some(updated)) => Json(task_wire(updated, now)).into_response(),
                Ok(None) => error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "не удалось прочитать задачу",
                ),
                Err(failure) => task_error_response(failure),
            }
        }
        Err(failure) => task_error_response(failure),
    }
}

/// Deletes one task while keeping its run rows until retention pruning.
pub(crate) async fn delete_task(State(state): State<WebState>, Path(id): Path<i64>) -> Response {
    match scheduled_tasks::delete(&state.settings.database, id).await {
        Ok(true) => Json(serde_json::json!({ "task_id": id, "deleted": true })).into_response(),
        Ok(false) => error_response(StatusCode::NOT_FOUND, "задача не найдена"),
        Err(failure) => task_error_response(failure),
    }
}

/// Starts one manual run asynchronously.
pub(crate) async fn run_task(State(state): State<WebState>, Path(id): Path<i64>) -> Response {
    let Some(bot) = state.settings.bot.clone() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "бот не запущен: ручной запуск недоступен",
        );
    };
    match spawn_manual(Arc::clone(&state.settings), bot, id).await {
        Ok(run_id) => (StatusCode::ACCEPTED, Json(RunAccepted { run_id })).into_response(),
        Err(ManualError::NotFound) => error_response(StatusCode::NOT_FOUND, "задача не найдена"),
        Err(ManualError::Rejected(reason)) => error_response(StatusCode::CONFLICT, reason),
        Err(ManualError::Storage) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "не удалось запустить задачу",
        ),
    }
}

/// Lists recent runs of one task.
pub(crate) async fn list_runs(State(state): State<WebState>, Path(id): Path<i64>) -> Response {
    match scheduled_tasks::get(&state.settings.database, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "задача не найдена"),
        Err(failure) => return task_error_response(failure),
    }
    let limit = i64::try_from(config().scheduled.history_limit).unwrap_or(50);
    match runs_for_task(&state.settings.database, id, limit).await {
        Ok(runs) => Json(RunsResponse {
            task_id: id,
            runs: runs.into_iter().map(run_wire).collect(),
        })
        .into_response(),
        Err(failure) => task_error_response(failure),
    }
}
