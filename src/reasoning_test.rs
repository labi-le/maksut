use crate::jev::JevClient;
use crate::test_support::{JevStub, jev_stub};
use crate::*;
use core::sync::atomic::Ordering;

fn policy() -> ReasoningPolicy {
    ReasoningPolicy {
        default: Effort::Low,
        max: Effort::High,
    }
}

fn effort_body(choice: &str, confidence: f64) -> String {
    format!(
        r#"{{"answers":{{"effort":{{"choice":"{choice}","confidence":{confidence},"probabilities":{{"{choice}":{confidence}}}}}}}}}"#
    )
}

/// # Panics
///
/// Panics when the stub configuration is rejected by [`JevClient::new`].
fn classifier(stub: &JevStub, timeout: Duration) -> JevClient {
    JevClient::new(
        stub.url.clone(),
        "test-key".into(),
        "jev-latest".into(),
        timeout,
        16 * 1024,
    )
    .unwrap()
}

fn judge(
    mode: ReasoningMode,
    classifier: Option<JevClient>,
    slots: Option<Arc<Semaphore>>,
) -> ReasoningJudge {
    ReasoningJudge {
        mode,
        classifier,
        slots,
    }
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn tiers_parse_case_insensitively_and_strictly() {
    assert_eq!(Effort::parse(" high "), Some(Effort::High));
    assert_eq!(Effort::parse("NONE"), Some(Effort::None));
    assert_eq!(Effort::parse("xhigh"), None);
    assert_eq!(Effort::parse(""), None);
    assert_eq!(Effort::High.as_str(), "high");
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn policy_clamps_to_the_floor_and_the_ceiling() {
    let policy = policy();
    assert_eq!(policy.resolve(Some(Effort::None)), Effort::Low);
    assert_eq!(policy.resolve(Some(Effort::High)), Effort::High);
    assert_eq!(policy.resolve(None), Effort::Low);

    let capped = ReasoningPolicy {
        default: Effort::High,
        max: Effort::Medium,
    };
    assert_eq!(capped.resolve(Some(Effort::High)), Effort::Medium);
    assert_eq!(capped.resolve(None), Effort::Medium);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn reasoning_mode_maps_settings() {
    let shipped = LlmSettings::default();
    assert_eq!(
        shipped.reasoning_effort.as_deref(),
        Some("auto"),
        "the shipped default must classify each turn"
    );
    assert!(matches!(
        ReasoningMode::from_settings(&shipped),
        ReasoningMode::Auto(_)
    ));
    assert!(matches!(
        ReasoningMode::from_settings(&LlmSettings {
            reasoning_effort: Some("AUTO".into()),
            ..Default::default()
        }),
        ReasoningMode::Auto(_)
    ));

    for off in [Some("none"), Some(""), Some("  "), Some(" None "), None] {
        let settings = LlmSettings {
            reasoning_effort: off.map(str::to_owned),
            ..Default::default()
        };
        assert!(
            !ReasoningMode::from_settings(&settings).is_configured(),
            "{off:?}"
        );
    }

    assert!(matches!(
        ReasoningMode::from_settings(&LlmSettings {
            reasoning_effort: Some("high".into()),
            ..Default::default()
        }),
        ReasoningMode::Fixed(value) if value == "high"
    ));
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn top_level_effort_is_validated_at_startup() {
    for good in [
        None,
        Some(""),
        Some(" auto "),
        Some("NONE"),
        Some("low"),
        Some("Medium"),
        Some("high"),
    ] {
        let settings = LlmSettings {
            reasoning_effort: good.map(str::to_owned),
            ..Default::default()
        };
        assert!(settings.validate().is_ok(), "{good:?}");
    }
    for bad in ["meduim", "fast", "xhigh", "true"] {
        let settings = LlmSettings {
            reasoning_effort: Some(bad.into()),
            ..Default::default()
        };
        assert_eq!(
            settings.validate().unwrap_err(),
            "llm.reasoning_effort must be one of none, low, medium, high, auto",
            "{bad}"
        );
    }
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn shipped_mapping_is_valid_and_rejects_bad_tiers() {
    assert_eq!(ReasoningSettings::default().validate(), Ok(()));
    for broken in [
        ReasoningSettings {
            default: "slow".into(),
            ..Default::default()
        },
        ReasoningSettings {
            max: "max".into(),
            ..Default::default()
        },
        ReasoningSettings {
            default: "none".into(),
            ..Default::default()
        },
        ReasoningSettings {
            max: "none".into(),
            ..Default::default()
        },
        ReasoningSettings {
            min_confidence: 1.5,
            ..Default::default()
        },
        ReasoningSettings {
            url: "file:///etc/passwd".into(),
            ..Default::default()
        },
        ReasoningSettings {
            concurrency: 0,
            ..Default::default()
        },
    ] {
        assert!(broken.validate().is_err(), "{broken:?}");
    }
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn default_above_max_is_rejected() {
    let error = ReasoningSettings {
        default: "high".into(),
        max: "medium".into(),
        ..Default::default()
    }
    .validate()
    .expect_err("a default above the ceiling would be silently clamped");
    assert_eq!(
        error, "llm.reasoning.default must not exceed llm.reasoning.max",
        "the operator must learn which pair is inconsistent"
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn classifier_reads_the_effort_answer_and_sends_the_ladder() {
    let stub = jev_stub("200 OK", effort_body("high", 0.9), Duration::ZERO).await;
    let client = classifier(&stub, Duration::from_secs(2));
    assert_eq!(
        classify(&client, "объясни, почему это падает", 0.6).await,
        Some(Effort::High)
    );

    let bodies = stub.bodies.lock().unwrap();
    let body = bodies.first().expect("captured classifier body");
    assert!(body.contains("\"effort\""), "{body}");
    assert!(body.contains("\"low\"") && body.contains("\"medium\"") && body.contains("\"high\""));
    assert!(
        !body.contains("\"max\""),
        "the ladder must not offer a tier the policy never returns: {body}"
    );
    assert!(
        body.contains("\"state\":\"объясни, почему это падает\""),
        "{body}"
    );
    drop(bodies);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn classifier_rejects_unsure_and_unknown_answers() {
    let unsure = jev_stub("200 OK", effort_body("high", 0.2), Duration::ZERO).await;
    let client = classifier(&unsure, Duration::from_secs(2));
    assert_eq!(classify(&client, "привет", 0.6).await, None);

    let unknown = jev_stub("200 OK", effort_body("max", 0.99), Duration::ZERO).await;
    let unknown_client = classifier(&unknown, Duration::from_secs(2));
    assert_eq!(classify(&unknown_client, "привет", 0.6).await, None);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn classifier_failures_and_timeouts_fall_back_to_the_default() {
    let failing = jev_stub("500 Internal Server Error", "{}".into(), Duration::ZERO).await;
    let client = classifier(&failing, Duration::from_secs(2));
    assert_eq!(
        judge(ReasoningMode::Auto(policy()), Some(client), None)
            .resolve("объясни")
            .await,
        Some(Effort::Low)
    );

    let slow = jev_stub(
        "200 OK",
        effort_body("high", 0.99),
        Duration::from_millis(300),
    )
    .await;
    let slow_client = classifier(&slow, Duration::from_millis(50));
    assert_eq!(
        judge(ReasoningMode::Auto(policy()), Some(slow_client), None)
            .resolve("объясни")
            .await,
        Some(Effort::Low)
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn busy_classifier_slots_skip_the_request() {
    let stub = jev_stub("200 OK", effort_body("high", 0.9), Duration::ZERO).await;
    let client = classifier(&stub, Duration::from_secs(2));
    let slots = Arc::new(Semaphore::new(1));
    let held = Arc::clone(&slots).try_acquire_owned().unwrap();
    assert_eq!(
        judge(
            ReasoningMode::Auto(policy()),
            Some(client.clone()),
            Some(Arc::clone(&slots))
        )
        .resolve("объясни")
        .await,
        Some(Effort::Low)
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
    drop(held);
    assert_eq!(
        judge(ReasoningMode::Auto(policy()), Some(client), Some(slots))
            .resolve("объясни")
            .await,
        Some(Effort::High)
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn a_pinned_ceiling_skips_the_classifier_request() {
    let stub = jev_stub("200 OK", effort_body("high", 0.9), Duration::ZERO).await;
    let client = classifier(&stub, Duration::from_secs(2));
    let pinned = ReasoningPolicy {
        default: Effort::Low,
        max: Effort::Low,
    };
    assert_eq!(
        judge(ReasoningMode::Auto(pinned), Some(client), None)
            .resolve("объясни")
            .await,
        Some(Effort::Low)
    );
    assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn fixed_and_off_modes_do_not_classify() {
    assert_eq!(
        judge(ReasoningMode::Fixed("high".into()), None, None)
            .resolve("x")
            .await,
        None
    );
    assert_eq!(
        judge(ReasoningMode::Off, None, None).resolve("x").await,
        None
    );
    assert_eq!(
        judge(ReasoningMode::Auto(policy()), None, None)
            .resolve("x")
            .await,
        Some(Effort::Low),
        "auto without a reachable classifier keeps the turn alive on the default tier"
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[test]
fn judge_skips_turns_that_never_reach_the_model() {
    let client = JevClient::new(
        Url::parse("http://127.0.0.1:1/v1").unwrap(),
        "test-key".into(),
        "jev-latest".into(),
        Duration::from_secs(1),
        16 * 1024,
    )
    .unwrap();
    let eager = judge(ReasoningMode::Auto(policy()), Some(client), None);
    assert!(eager.wants("объясни, почему это падает", false, false, false));
    assert!(
        !eager.wants("завали ебало", false, false, false),
        "a stop-phrase never reaches the model"
    );
    assert!(
        !eager.wants("завали ебало", true, false, false),
        "a stop-phrase followup never reaches the model"
    );
    assert!(!eager.wants("объясни", false, true, false), "a vision turn");
    assert!(!eager.wants("  ", false, false, false), "a blank prompt");
    assert!(
        !eager.wants("иронично подколоть", false, false, true),
        "a sticker turn answers in one round without deliberation"
    );
    assert!(
        !judge(ReasoningMode::Auto(policy()), None, None).wants("объясни", false, false, false),
        "without a key the request would be pure cost"
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn judge_state_carries_the_replied_message() {
    let stub = jev_stub("200 OK", effort_body("high", 0.9), Duration::ZERO).await;
    let client = classifier(&stub, Duration::from_secs(2));
    let judge = judge(ReasoningMode::Auto(policy()), Some(client), None);
    let state = judge_state("почему?", Some("fn main() { panic!() }"));
    assert_eq!(judge.resolve(&state).await, Some(Effort::High));
    let bodies = stub.bodies.lock().unwrap();
    let body = bodies.first().expect("captured classifier body");
    assert!(
        body.contains(r#""state":"почему?\nконтекст ответа: fn main() { panic!() }""#),
        "{body}"
    );
    drop(bodies);
    assert_eq!(judge_state("почему?", None), "почему?");
    let long = "я".repeat(5_000);
    let bounded = judge_state(&long, Some(&long));
    assert_eq!(
        bounded.chars().filter(|ch| *ch == 'я').count(),
        4_000,
        "each part is clamped to the shared 2000-char state cap"
    );
}

/// # Panics
///
/// Panics when any assertion in the test fails.
#[tokio::test]
async fn an_attached_classifier_reaches_the_chat_config() {
    let stub = jev_stub("200 OK", effort_body("high", 0.9), Duration::ZERO).await;
    let client = classifier(&stub, Duration::from_secs(2));
    let base = Url::parse("http://127.0.0.1:1/v1").unwrap();
    let chat = ChatConfig::new(
        base.clone(),
        "key".into(),
        "deepseek-v4.1-flash".into(),
        base,
        SearchProvider::DuckDuckGo,
        None,
    )
    .with_classifier(ReasoningJudge {
        mode: ReasoningMode::Auto(policy()),
        classifier: Some(client),
        slots: Some(Arc::new(Semaphore::new(4))),
    });
    assert_eq!(chat.judge().resolve("объясни").await, Some(Effort::High));
    assert_eq!(stub.requests.load(Ordering::SeqCst), 1);
}
