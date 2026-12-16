use crate::*;
use core::sync::atomic::{AtomicU32, Ordering};

static CALLS: AtomicU32 = AtomicU32::new(0);

#[retryable(plan = Llm, at_least_once)]
async fn flaky(
    ctx: AttemptCtx<'_>,
    deadline: time::Instant,
    marker: u32,
) -> Result<u32, AttemptFailure<String>> {
    let call = CALLS.fetch_add(1, Ordering::SeqCst);
    let _: AttemptCtx<'_> = ctx;
    let _: u32 = marker;
    let _: time::Instant = deadline;
    if call == 0 {
        Err(AttemptFailure::retry("boom".to_owned(), "transient"))
    } else {
        Ok(call)
    }
}

/// Retries once after a transient failure and then succeeds.
///
/// # Panics
///
/// Panics when the call fails or the attempt count differs.
#[tokio::test(start_paused = true)]
async fn retryable_retries_then_succeeds() {
    CALLS.store(0, Ordering::SeqCst);
    let result = flaky(time::Instant::now() + Duration::from_secs(5), 7).await;
    let _: u32 = result.unwrap();
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
}
