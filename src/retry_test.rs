use crate::*;

fn policy(attempts: u32, window: Option<u64>) -> RetryPolicy {
    RetryPolicy {
        attempts,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        retry_statuses: vec![],
        retry_transport: false,
        attempt_window_ms: window,
    }
}

#[tokio::test(start_paused = true)]
async fn run_stops_after_the_attempt_budget() {
    let policy = policy(2, None);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let failure =
        retry::run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |_ctx| {
            let calls = calls_clone.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(7, "transient"))
            }
        })
        .await
        .unwrap_err();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(failure.error, 7);
    assert_eq!(failure.detail, "transient");
}

#[tokio::test(start_paused = true)]
async fn retry_sets_restart_and_keep_state_does_not() {
    let policy = policy(2, None);
    let restarts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let restarts_clone = restarts.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let _ = retry::run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |ctx| {
        let restarts = restarts_clone.clone();
        async move {
            restarts.lock().unwrap().push(ctx.restart);
            if ctx.attempt == 0 {
                Err(AttemptFailure::<u32>::retry(1, "transient"))
            } else {
                Ok(2u32)
            }
        }
    })
    .await;
    assert_eq!(*restarts.lock().unwrap(), vec![false, true]);

    let restarts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let restarts_clone = restarts.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let _ = retry::run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |ctx| {
        let restarts = restarts_clone.clone();
        async move {
            restarts.lock().unwrap().push(ctx.restart);
            if ctx.attempt == 0 {
                Err(AttemptFailure::<u32>::keep_state(1, "timeout"))
            } else {
                Ok(2u32)
            }
        }
    })
    .await;
    assert_eq!(*restarts.lock().unwrap(), vec![false, false]);
}

#[tokio::test(start_paused = true)]
async fn at_most_once_stops_ambiguous_and_retries_safe_failures() {
    let policy = policy(2, None);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let failure =
        retry::run::<u32, _, _, _>(&policy, Category::AtMostOnce, deadline, move |_ctx| {
            let calls = calls_clone.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(9, "sent?").ambiguous())
            }
        })
        .await
        .unwrap_err();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(failure.error, 9);

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let result = retry::run::<u32, _, _, _>(&policy, Category::AtMostOnce, deadline, move |_ctx| {
        let calls = calls_clone.clone();
        async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if calls.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                Err(AttemptFailure::<u32>::retry(9, "sent?").after(Duration::from_millis(5)))
            } else {
                Ok(10u32)
            }
        }
    })
    .await;
    assert_eq!(result.unwrap(), 10);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn retry_after_never_sleeps_past_the_deadline() {
    let policy = policy(2, None);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_millis(50);
    let failure =
        retry::run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |_ctx| {
            let calls = calls_clone.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(1, "transient").after(Duration::from_secs(10)))
            }
        })
        .await
        .unwrap_err();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(failure.error, 1);
}

#[tokio::test(start_paused = true)]
async fn window_caps_the_attempt_deadline() {
    let policy = policy(2, Some(40));
    let deadline = time::Instant::now() + Duration::from_secs(10);
    let observed = std::sync::Arc::new(std::sync::Mutex::new(Duration::ZERO));
    let observed_clone = observed.clone();
    let _ = retry::run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |ctx| {
        let observed = observed_clone.clone();
        async move {
            let left = ctx.deadline.saturating_duration_since(time::Instant::now());
            *observed.lock().unwrap() = left;
            Err(AttemptFailure::<u32>::retry(1, "transient"))
        }
    })
    .await;
    assert!(*observed.lock().unwrap() <= Duration::from_millis(40));
}

#[test]
fn plan_variants_map_to_their_settings() {
    let retry = RetrySettings::default();
    assert_eq!(
        Plan::Llm.settings(&retry) as *const _,
        &retry.llm as *const _
    );
    assert_eq!(
        Plan::Delivery.settings(&retry) as *const _,
        &retry.delivery as *const _
    );
}
