use crate::retry::run_with_extension;
use crate::*;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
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

/// # Panics
///
/// When the attempt budget is not honoured.
#[tokio::test(start_paused = true)]
async fn run_stops_after_the_attempt_budget() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = Arc::clone(&calls);
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let extension = AtomicU64::new(0);
    let failure = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        move |_ctx| {
            let counter = Arc::clone(&calls_clone);
            async move {
                let _: u32 = counter.fetch_add(1, Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(7, "transient"))
            }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(failure.error, 7);
    assert_eq!(failure.detail, "transient");
}

/// # Panics
///
/// When ambiguous failures are retried or safe failures are not.
#[tokio::test(start_paused = true)]
async fn at_most_once_stops_ambiguous_and_retries_safe_failures() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = Arc::clone(&calls);
    let deadline = time::Instant::now() + Duration::from_secs(5);
    let extension = AtomicU64::new(0);
    let failure = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtMostOnce,
        deadline,
        &extension,
        move |_ctx| {
            let counter = Arc::clone(&calls_clone);
            async move {
                let _: u32 = counter.fetch_add(1, Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(9, "sent?").ambiguous())
            }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(failure.error, 9);

    let retry_calls = Arc::new(AtomicU32::new(0));
    let retry_calls_clone = Arc::clone(&retry_calls);
    let retry_deadline = time::Instant::now() + Duration::from_secs(5);
    let retry_extension = AtomicU64::new(0);
    let result = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtMostOnce,
        retry_deadline,
        &retry_extension,
        move |_ctx| {
            let counter = Arc::clone(&retry_calls_clone);
            async move {
                let _: u32 = counter.fetch_add(1, Ordering::SeqCst);
                if counter.load(Ordering::SeqCst) == 1 {
                    Err(AttemptFailure::<u32>::retry(9, "sent?").after(Duration::from_millis(5)))
                } else {
                    Ok(10_u32)
                }
            }
        },
    )
    .await;
    assert_eq!(result.unwrap(), 10);
    assert_eq!(retry_calls.load(Ordering::SeqCst), 2);
}

/// # Panics
///
/// When the retry-after delay sleeps past the deadline or retries anyway.
#[tokio::test(start_paused = true)]
async fn retry_after_never_sleeps_past_the_deadline() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = Arc::clone(&calls);
    let deadline = time::Instant::now() + Duration::from_millis(50);
    let extension = AtomicU64::new(0);
    let failure = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        move |_ctx| {
            let counter = Arc::clone(&calls_clone);
            async move {
                let _: u32 = counter.fetch_add(1, Ordering::SeqCst);
                Err(AttemptFailure::<u32>::retry(1, "transient").after(Duration::from_secs(10)))
            }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(failure.error, 1);
}

/// # Panics
///
/// When the plan window fails to cap the per-attempt deadline.
#[tokio::test(start_paused = true)]
async fn window_caps_the_attempt_deadline() {
    let policy = policy(2, Some(40));
    let deadline = time::Instant::now() + Duration::from_secs(10);
    let observed = Arc::new(Mutex::new(Duration::ZERO));
    let observed_clone = Arc::clone(&observed);
    let extension = AtomicU64::new(0);
    let _result: Result<u32, AttemptFailure<u32>> = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        move |ctx| {
            let slot = Arc::clone(&observed_clone);
            async move {
                let left = ctx.deadline.saturating_duration_since(time::Instant::now());
                *slot.lock().unwrap() = left;
                Err(AttemptFailure::<u32>::retry(1, "transient"))
            }
        },
    )
    .await;
    assert!(*observed.lock().unwrap() <= Duration::from_millis(40));
}

/// # Panics
///
/// When best-effort time is charged to the retry budget across attempts.
#[tokio::test(start_paused = true)]
async fn deadline_extension_applies_to_following_attempts() {
    let policy = policy(2, None);
    let calls = Arc::new(AtomicU32::new(0));
    let calls_clone = Arc::clone(&calls);
    let deadline = time::Instant::now() + Duration::from_secs(1);
    let extension = AtomicU64::new(0);

    let result = run_with_extension::<u32, _, _, _>(
        &policy,
        Category::AtLeastOnce,
        deadline,
        &extension,
        move |ctx| {
            let counter = Arc::clone(&calls_clone);
            async move {
                let call = counter.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    ctx.extend_deadline(Duration::from_secs(5));
                    time::sleep(Duration::from_secs(2)).await;
                    Err(AttemptFailure::<u32>::retry(1, "transient"))
                } else {
                    Ok(call)
                }
            }
        },
    )
    .await;

    assert_eq!(result.unwrap(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// # Panics
///
/// When a plan variant resolves to another settings group.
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
    assert_eq!(
        ptr::from_ref(Plan::Selector.settings(&retry)),
        &raw const retry.selector
    );
    assert_eq!(
        ptr::from_ref(Plan::VoiceStt.settings(&retry)),
        &raw const retry.voice_stt
    );
}

/// # Panics
///
/// When the selector policy differs from strict single-shot settings.
#[test]
fn selector_policy_is_strict_single_shot() {
    let policy = RetryPolicy::selector();
    assert_eq!(policy.attempts, 1);
    assert!(policy.retry_statuses.is_empty());
    assert!(!policy.retry_transport);
    assert_eq!(policy.base_backoff_ms, 1);
    assert_eq!(policy.max_backoff_ms, 1);
    assert_eq!(policy.attempt_window_ms, None);
}

/// # Panics
///
/// When the voice STT policy differs from strict single-shot settings.
#[test]
fn voice_stt_policy_is_strict_single_shot() {
    let policy = RetryPolicy::voice_stt();
    assert_eq!(policy.attempts, 1);
    assert_eq!(policy.retry_statuses, Vec::<u16>::new());
    assert!(!policy.retry_transport);
    assert_eq!(policy.base_backoff_ms, 1);
    assert_eq!(policy.max_backoff_ms, 1);
    assert_eq!(policy.attempt_window_ms, None);
}
