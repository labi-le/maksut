extern crate alloc;

use crate::retry::RetryPolicy;
use crate::telegram_file_retry::{
    TelegramFileFault, TeloxideFault, classify, http_status, teloxide_fault, transport,
};
use alloc::sync::Arc;
use std::io::Error;
use teloxide::types::Seconds;
use tokio::net::TcpListener;

fn policy(retry_transport: bool, retry_statuses: Vec<u16>) -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_backoff_ms: 150,
        max_backoff_ms: 300,
        retry_statuses,
        retry_transport,
        attempt_window_ms: None,
    }
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn transport_faults_follow_the_transport_knob() {
    let enabled = policy(true, Vec::new());
    let disabled = policy(false, Vec::new());
    assert_eq!(
        classify(&enabled, TeloxideFault::Network),
        TelegramFileFault::Transient
    );
    assert_eq!(
        classify(&disabled, TeloxideFault::Network),
        TelegramFileFault::Permanent
    );
    assert_eq!(transport(&enabled), TelegramFileFault::Transient);
    assert_eq!(transport(&disabled), TelegramFileFault::Permanent);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn retry_after_follows_the_429_entry() {
    let enabled = policy(false, vec![429]);
    let disabled = policy(false, vec![500]);
    assert_eq!(
        classify(&enabled, TeloxideFault::RetryAfter),
        TelegramFileFault::Transient
    );
    assert_eq!(
        classify(&disabled, TeloxideFault::RetryAfter),
        TelegramFileFault::Permanent
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn listed_statuses_make_an_unknown_api_error_transient() {
    let policy = policy(false, vec![500, 503]);
    assert_eq!(
        classify(
            &policy,
            TeloxideFault::ApiUnknown("Internal Server Error 500")
        ),
        TelegramFileFault::Transient
    );
    assert_eq!(
        classify(
            &policy,
            TeloxideFault::ApiUnknown("503 Service Unavailable")
        ),
        TelegramFileFault::Transient
    );
    assert_eq!(
        classify(&policy, TeloxideFault::ApiUnknown("Bad Request")),
        TelegramFileFault::Permanent
    );
    assert_eq!(
        classify(&policy, TeloxideFault::Other),
        TelegramFileFault::Permanent
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn http_status_follows_the_status_list() {
    let policy = policy(false, vec![408, 503]);
    assert_eq!(http_status(&policy, 503), TelegramFileFault::Transient);
    assert_eq!(http_status(&policy, 408), TelegramFileFault::Transient);
    assert_eq!(http_status(&policy, 404), TelegramFileFault::Permanent);
    assert_eq!(http_status(&policy, 500), TelegramFileFault::Permanent);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn teloxide_errors_map_to_the_same_classification() {
    let policy = policy(true, vec![429, 500]);
    let unknown = teloxide::RequestError::Api(teloxide::ApiError::Unknown(
        "Internal Server Error 500".into(),
    ));
    assert_eq!(
        teloxide_fault(&policy, &unknown),
        TelegramFileFault::Transient
    );
    let rejected = teloxide::RequestError::Api(teloxide::ApiError::Unknown("Bad Request".into()));
    assert_eq!(
        teloxide_fault(&policy, &rejected),
        TelegramFileFault::Permanent
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn teloxide_retry_after_maps_to_the_429_gate() {
    let enabled = policy(false, vec![429]);
    let disabled = policy(false, vec![]);
    let error = teloxide::RequestError::RetryAfter(Seconds::from_seconds(4));
    assert_eq!(
        teloxide_fault(&enabled, &error),
        TelegramFileFault::Transient
    );
    assert_eq!(
        teloxide_fault(&disabled, &error),
        TelegramFileFault::Permanent
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn teloxide_io_errors_stay_permanent() {
    let policy = policy(true, vec![429, 500]);
    let error = teloxide::RequestError::Io(Arc::new(Error::other("io")));
    assert_eq!(
        teloxide_fault(&policy, &error),
        TelegramFileFault::Permanent
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn teloxide_network_errors_follow_the_transport_knob() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let error = reqwest::Client::new()
        .get(format!("http://{address}/"))
        .send()
        .await
        .expect_err("the closed port must refuse the request");
    let request_error = teloxide::RequestError::from(error);
    assert_eq!(
        teloxide_fault(&policy(true, vec![]), &request_error),
        TelegramFileFault::Transient
    );
    assert_eq!(
        teloxide_fault(&policy(false, vec![]), &request_error),
        TelegramFileFault::Permanent
    );
}
