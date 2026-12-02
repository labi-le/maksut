use crate::*;

static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[retryable(plan = Llm, at_least_once)]
async fn flaky(
    _ctx: AttemptCtx,
    deadline: time::Instant,
    marker: u32,
) -> Result<u32, AttemptFailure<String>> {
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let _ = marker;
    let _ = deadline;
    if call == 0 {
        Err(AttemptFailure::retry("boom".to_string(), "transient"))
    } else {
        Ok(call)
    }
}

#[tokio::test(start_paused = true)]
async fn retryable_retries_then_succeeds() {
    CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    let result = flaky(time::Instant::now() + Duration::from_secs(5), 7).await;
    assert!(result.is_ok());
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::SeqCst), 2);
}
