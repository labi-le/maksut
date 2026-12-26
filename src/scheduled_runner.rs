//! Background execution of scheduled chat tasks.
//!
//! Scheduled turns run in owner context with the `ToolMode::scheduled_run`
//! profile: owner tools remain, interactive-only scheduled-task mutations are
//! excluded. Slots are claimed atomically before execution; manual runs share
//! the same executor and per-task in-flight lock but never move `next_run_at`.

use crate::scheduled_exec::execute_run_with_permit;
use crate::scheduled_queue::{claim_due, disable, due_tasks, reanchor};
use crate::scheduled_runs::{
    finish_run, insert_run, prune_runs, record_skip, recover_interrupted, spend_today,
};
use crate::scheduled_tasks::{
    RUN_ERROR, RUN_RUNNING, ScheduledTask, TRIGGER_MANUAL, TRIGGER_SCHEDULED, TaskError,
    chat_spend_cap_microdollars, next_slot, today_bounds,
};
use crate::*;
use std::sync::LazyLock;
use tokio::sync::{Mutex as TokioMutex, OwnedSemaphorePermit};

/// Global concurrency limiter shared by scheduled and manual runs.
pub(crate) static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| {
    Arc::new(Semaphore::new(
        config().scheduled.max_concurrency.clamp(1, 48),
    ))
});
/// One manual run holds this permit from queueing until completion, bounding
/// queued manual tasks together with their in-flight entries and running rows.
const MANUAL_QUEUE_LIMIT: usize = 16;
/// Admission gate for background manual runs.
static MANUAL_QUEUE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MANUAL_QUEUE_LIMIT)));
/// Failure of a manual run request, mapped by the web layer.
#[derive(Debug)]
pub(crate) enum ManualError {
    /// Task does not exist.
    NotFound,
    /// Task cannot run now.
    Rejected(String),
    /// Storage failure, already logged.
    Storage,
}

/// Maps a domain error into the manual-run error shape.
fn manual_task_error(error: TaskError) -> ManualError {
    match error {
        TaskError::NotFound => ManualError::NotFound,
        TaskError::Rejected(reason) => ManualError::Rejected(reason),
        TaskError::Storage(_) => ManualError::Storage,
    }
}

/// Starts a manual run in the background and returns its run id.
///
/// # Errors
///
/// Returns a user-facing reason when the task is missing, unapproved, blocked
/// by a disabled chat or spend cap, or already running. Paused tasks may still
/// be run manually.
pub(crate) async fn spawn_manual(
    cfg: Arc<Settings>,
    bot: Bot,
    task_id: i64,
) -> Result<i64, ManualError> {
    spawn_manual_with_slots(cfg, bot, task_id, &SLOTS).await
}

/// Starts a manual run using an explicit concurrency limiter.
///
/// # Errors
///
/// Returns the same validation or storage reasons as [`spawn_manual`].
pub(crate) async fn spawn_manual_with_slots(
    cfg: Arc<Settings>,
    bot: Bot,
    task_id: i64,
    slots: &Arc<Semaphore>,
) -> Result<i64, ManualError> {
    let task = scheduled_tasks::get(&cfg.database, task_id)
        .await
        .map_err(manual_task_error)?
        .ok_or(ManualError::NotFound)?;
    if task.approval_status != "approved" {
        return Err(ManualError::Rejected("задача не подтверждена".to_owned()));
    }
    if chat_is_disabled(&cfg.database, task.chat_id)
        .await
        .map_err(manual_task_error)?
    {
        return Err(ManualError::Rejected("чат выключен".to_owned()));
    }
    if spend_cap_exceeded(&cfg, &task, unix_now())
        .await
        .map_err(manual_task_error)?
        .is_some()
    {
        return Err(ManualError::Rejected(
            "дневной лимит расходов исчерпан".to_owned(),
        ));
    }
    if !begin_in_flight(&cfg, task.id).await {
        return Err(ManualError::Rejected("задача уже выполняется".to_owned()));
    }
    let Ok(queue_permit) = Arc::clone(&MANUAL_QUEUE).try_acquire_owned() else {
        end_in_flight(&cfg, task.id).await;
        return Err(ManualError::Rejected(
            "слишком много ручных запусков в очереди".to_owned(),
        ));
    };
    let now = unix_now();
    if let Err(error) = scheduled_tasks::touch_last_run(&cfg.database, task.id, now).await {
        end_in_flight(&cfg, task.id).await;
        return Err(manual_task_error(error));
    }
    let run_id = match insert_run(
        &cfg.database,
        task.id,
        TRIGGER_MANUAL,
        RUN_RUNNING,
        now,
        None,
    )
    .await
    {
        Ok(id) => id,
        Err(error) => {
            end_in_flight(&cfg, task.id).await;
            return Err(manual_task_error(error));
        }
    };
    let run_task_id = task.id;
    let task_for_run = task;
    let queue_slots = Arc::clone(slots);
    drop(tokio::spawn(async move {
        let Ok(permit) = queue_slots.acquire_owned().await else {
            let _finished: Result<(), TaskError> = finish_run(
                &cfg.database,
                run_id,
                RUN_ERROR,
                "cancelled",
                "",
                0,
                unix_now(),
            )
            .await;
            end_in_flight(&cfg, run_task_id).await;
            drop(queue_permit);
            return;
        };
        execute_run_with_permit(&cfg, &bot, &task_for_run, run_id, TRIGGER_MANUAL, permit).await;
        end_in_flight(&cfg, run_task_id).await;
        drop(queue_permit);
    }));
    Ok(run_id)
}

/// Process-lifetime worker started next to the chat audit scheduler.
#[expect(
    clippy::infinite_loop,
    reason = "the scheduler runs for the process lifetime"
)]
pub(crate) async fn worker(cfg: Arc<Settings>) {
    startup(&cfg).await;
    let mut prune_day = String::new();
    let dispatch_gate = Arc::new(TokioMutex::new(()));
    loop {
        let now = unix_now();
        prune_day = prune_daily(&cfg.database, now, prune_day).await;
        tick(&cfg, now, &dispatch_gate);
        time::sleep(Duration::from_secs(next_tick_secs(unix_now()))).await;
    }
}

/// Recovers interrupted runs and reanchors schedules once at startup.
async fn startup(cfg: &Settings) {
    let started_now = unix_now();
    if let Err(error) = recover_interrupted(&cfg.database, started_now).await {
        tracing::warn!(reason = %error.message(), "scheduled run recovery failed");
    }
    if let Err(error) = reanchor(&cfg.database, started_now).await {
        tracing::warn!(reason = %error.message(), "scheduled reanchor failed");
    }
}

/// Prunes old history once per display day; retries until a prune succeeds.
pub(crate) async fn prune_daily(database: &SqlitePool, now: i64, last_day: String) -> String {
    let today = time_fmt::format_day(now);
    if today == last_day {
        return last_day;
    }
    match prune_runs(database, now).await {
        Ok(()) => today,
        Err(error) => {
            tracing::warn!(reason = %error.message(), "scheduled prune failed");
            last_day
        }
    }
}

/// Starts one due-task pass in the background so a busy slot cannot block the
/// worker loop; only one pass may run at a time.
fn tick(cfg: &Arc<Settings>, now: i64, dispatch_gate: &Arc<TokioMutex<()>>) {
    if !config().scheduled.enabled {
        return;
    }
    let Some(bot) = cfg.bot.clone() else {
        return;
    };
    let Ok(guard) = Arc::clone(dispatch_gate).try_lock_owned() else {
        return;
    };
    let task_cfg = Arc::clone(cfg);
    drop(tokio::spawn(async move {
        let _guard = guard;
        if let Err(error) = run_due(&task_cfg, &bot, now).await {
            tracing::warn!(reason = %error.message(), "scheduled worker tick failed");
        }
    }));
}

/// Seconds until the next minute boundary, at least one.
pub(crate) fn next_tick_secs(now: i64) -> u64 {
    let remainder = now.rem_euclid(60);
    let wait = if remainder == 0 {
        60
    } else {
        60_i64.saturating_sub(remainder)
    };
    u64::try_from(wait).unwrap_or(60).max(1)
}

/// Dispatches every due task for one worker tick as background work.
///
/// # Errors
///
/// Returns a storage error when the due query fails.
pub(crate) async fn run_due(cfg: &Arc<Settings>, bot: &Bot, now: i64) -> Result<(), TaskError> {
    if !config().scheduled.enabled || cfg.chat.is_none() {
        return Ok(());
    }
    let due = due_tasks(&cfg.database, now).await?;
    dispatch_due(cfg, bot, due, now, &SLOTS).await;
    Ok(())
}

/// Spawns due tasks only after acquiring a concurrency slot for each one.
pub(crate) async fn dispatch_due(
    cfg: &Arc<Settings>,
    bot: &Bot,
    due: Vec<ScheduledTask>,
    now: i64,
    slots: &Arc<Semaphore>,
) {
    for task in due {
        let Ok(permit) = Arc::clone(slots).acquire_owned().await else {
            break;
        };
        let task_now = unix_now().max(now);
        let task_cfg = Arc::clone(cfg);
        let task_bot = bot.clone();
        drop(tokio::spawn(async move {
            if let Err(error) = run_task(&task_cfg, &task_bot, task, task_now, permit).await {
                tracing::warn!(reason = %error.message(), "scheduled task run failed");
            }
        }));
    }
}

/// Claims one due slot and runs its task under the in-flight gate.
///
/// # Errors
///
/// Returns a storage error when the claim or a pre-run write fails.
async fn run_task(
    cfg: &Settings,
    bot: &Bot,
    task: ScheduledTask,
    now: i64,
    permit: OwnedSemaphorePermit,
) -> Result<(), TaskError> {
    let Some(expected) = task.next_run_at else {
        return Ok(());
    };
    let Some(next) = next_slot(&task.cron_expr, now) else {
        disable(&cfg.database, task.id).await?;
        let run_id = insert_run(
            &cfg.database,
            task.id,
            TRIGGER_SCHEDULED,
            RUN_ERROR,
            now,
            Some(now),
        )
        .await?;
        finish_run(&cfg.database, run_id, RUN_ERROR, "bad_cron", "", 0, now).await?;
        return Ok(());
    };
    if !claim_due(&cfg.database, task.id, expected, next, now).await? {
        return Ok(());
    }
    if !begin_in_flight(cfg, task.id).await {
        record_skip_quietly(&cfg.database, task.id, "overlap", now).await;
        return Ok(());
    }
    let result = run_claimed(cfg, bot, &task, now, permit).await;
    end_in_flight(cfg, task.id).await;
    result
}

/// Executes one already-claimed task after chat and spend checks.
///
/// # Errors
///
/// Returns a storage error when the chat state cannot be read.
async fn run_claimed(
    cfg: &Settings,
    bot: &Bot,
    task: &ScheduledTask,
    now: i64,
    permit: OwnedSemaphorePermit,
) -> Result<(), TaskError> {
    if chat_is_disabled(&cfg.database, task.chat_id).await? {
        record_skip_quietly(&cfg.database, task.id, "disabled", now).await;
        return Ok(());
    }
    let run_id = match insert_run(
        &cfg.database,
        task.id,
        TRIGGER_SCHEDULED,
        RUN_RUNNING,
        now,
        None,
    )
    .await
    {
        Ok(id) => id,
        Err(error) => {
            tracing::warn!(reason = %error.message(), "scheduled run insert failed");
            return Ok(());
        }
    };
    execute_run_with_permit(cfg, bot, task, run_id, TRIGGER_SCHEDULED, permit).await;
    Ok(())
}

/// Records a skip, logging storage failure without aborting the tick.
async fn record_skip_quietly(pool: &SqlitePool, task_id: i64, code: &str, now: i64) {
    if let Err(error) = record_skip(pool, task_id, TRIGGER_SCHEDULED, code, now).await {
        tracing::warn!(reason = %error.message(), "scheduled skip record failed");
    }
}

/// Whether replies are disabled in a non-private chat.
///
/// # Errors
///
/// Returns a storage error when the chat state cannot be read.
pub(crate) async fn chat_is_disabled(pool: &SqlitePool, chat_id: i64) -> Result<bool, TaskError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM chats WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled chat kind query failed");
            TaskError::Storage("не удалось прочитать чат")
        })?;
    let private = chat_id > 0
        && kind
            .as_deref()
            .is_none_or(|value| value.is_empty() || value == "private");
    if private {
        return Ok(false);
    }
    let enabled = group_enabled(pool, ChatId(chat_id))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "scheduled group state query failed");
            TaskError::Storage("не удалось прочитать настройки чата")
        })?;
    Ok(!enabled)
}

/// Returns `Some("task"|"chat")` when either daily cap is already spent.
///
/// # Errors
///
/// Returns a storage error when today's spend cannot be read.
pub(crate) async fn spend_cap_exceeded(
    cfg: &Settings,
    task: &ScheduledTask,
    now: i64,
) -> Result<Option<&'static str>, TaskError> {
    let (day_start, day_end) = today_bounds(now);
    let (task_spent, chat_spent) =
        spend_today(&cfg.database, task.id, task.chat_id, day_start, day_end).await?;
    Ok(spend_cap_scope(
        task.spend_cap_microdollars,
        task_spent,
        chat_spend_cap_microdollars(),
        chat_spent,
    ))
}

/// Returns which daily cap is exhausted; a zero cap allows no spending.
pub(crate) const fn spend_cap_scope(
    task_cap: i64,
    task_spent: i64,
    chat_cap: i64,
    chat_spent: i64,
) -> Option<&'static str> {
    if task_spent >= task_cap {
        Some("task")
    } else if chat_spent >= chat_cap {
        Some("chat")
    } else {
        None
    }
}

/// Sends one private notification to the owner, ignoring Telegram failures.
pub(crate) async fn notify_owner(bot: &Bot, cfg: &Settings, text: String) {
    let Ok(chat_id) = i64::try_from(cfg.owner_id.0) else {
        return;
    };
    if chat_id == 0 {
        return;
    }
    let _sent: bool = rich_message::send_quiet_message(bot, ChatId(chat_id), text).await;
}

/// Acquires the per-task in-flight gate.
async fn begin_in_flight(cfg: &Settings, task_id: i64) -> bool {
    let mut set = cfg.scheduled_in_flight.lock().await;
    if set.contains(&task_id) {
        false
    } else {
        let _: bool = set.insert(task_id);
        true
    }
}

/// Releases the per-task in-flight gate.
async fn end_in_flight(cfg: &Settings, task_id: i64) {
    let mut set = cfg.scheduled_in_flight.lock().await;
    let _: bool = set.remove(&task_id);
}
