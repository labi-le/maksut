use crate::*;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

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
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let failure = run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |_ctx| {
        let counter = calls_clone.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(AttemptFailure::<u32>::retry(7, "transient"))
        }
    })
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(failure.error, 7);
    assert_eq!(failure.detail, "transient");
}

#[tokio::test(start_paused = true)]
async fn at_most_once_stops_ambiguous_and_retries_safe_failures() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let failure = run::<u32, _, _, _>(&policy, Category::AtMostOnce, deadline, move |_ctx| {
        let counter = calls_clone.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(AttemptFailure::<u32>::retry(9, "sent?").ambiguous())
        }
    })
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(failure.error, 9);

    let retry_calls = Arc::new(AtomicU32::new(0));
    let retry_calls_clone = retry_calls.clone();
    let retry_deadline = time::Instant::now() + Duration::from_secs(5);
    let result = run::<u32, _, _, _>(&policy, Category::AtMostOnce, retry_deadline, move |_ctx| {
        let counter = retry_calls_clone.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            if counter.load(Ordering::SeqCst) == 1 {
                Err(AttemptFailure::<u32>::retry(9, "sent?").after(Duration::from_millis(5)))
            } else {
                Ok(10_u32)
            }
        }
    })
    .await;
    assert_eq!(result.unwrap(), 10);
    assert_eq!(retry_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn retry_after_never_sleeps_past_the_deadline() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = calls.clone();
    let deadline = time::Instant::now() + Duration::from_millis(50);
    let failure = run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |_ctx| {
        let counter = calls_clone.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(AttemptFailure::<u32>::retry(1, "transient").after(Duration::from_secs(10)))
        }
    })
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(failure.error, 1);
}

#[tokio::test(start_paused = true)]
async fn window_caps_the_attempt_deadline() {
    let policy = policy(2, Some(40));
    let deadline = time::Instant::now() + Duration::from_secs(10);
    let observed = Arc::new(Mutex::new(Duration::ZERO));
    let observed_clone = observed.clone();
    let _result: Result<u32, AttemptFailure<u32>> =
        run::<u32, _, _, _>(&policy, Category::AtLeastOnce, deadline, move |ctx| {
            let slot = observed_clone.clone();
            async move {
                let left = ctx.deadline.saturating_duration_since(time::Instant::now());
                *slot.lock().unwrap() = left;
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
        ptr::from_ref(Plan::Llm.settings(&retry)),
        &raw const retry.llm
    );
    assert_eq!(
        ptr::from_ref(Plan::Delivery.settings(&retry)),
        &raw const retry.delivery
    );
}
