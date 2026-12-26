use crate::*;

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn defaults_validate() {
    Config::default().validate().unwrap();
}

/// # Panics
///
/// Panics when proactive recall defaults differ from the approved default.
#[test]
fn proactive_recall_defaults_on_and_can_be_disabled() {
    assert!(
        config().memory.proactive_recall,
        "proactive recall must default to true"
    );
    let parsed: MemorySettings = toml::from_str("proactive_recall = false").unwrap();
    assert!(
        !parsed.proactive_recall,
        "proactive_recall = false must disable the feature"
    );
    let disabled = Config::parse("[memory]\nproactive_recall = false\n").unwrap();
    assert!(
        !disabled.memory.proactive_recall,
        "config parsing must accept the opt-out key"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn log_ring_bounds_are_enforced() {
    let mut cfg = Config::default();
    cfg.log.ring_lines = 10;
    assert!(cfg.validate().unwrap_err().contains("log.ring_lines"));
    cfg.log.ring_lines = Config::default().log.ring_lines;
    cfg.log.ring_max_bytes = 4096;
    assert!(cfg.validate().unwrap_err().contains("log.ring_max_bytes"));
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn example_config_matches_defaults_and_validates() {
    let example = include_str!("../example.config.toml");
    let parsed = Config::parse(example).unwrap();
    parsed.validate().unwrap();
    let default_tree = serde_json::to_value(Config::default()).unwrap();
    for section in default_tree.as_object().unwrap().keys() {
        assert!(
            example.contains(&format!("[{section}]")) || example.contains(&format!("[{section}.")),
            "example.config.toml is missing [{section}]"
        );
    }
    assert_eq!(parsed.chat.tool_rounds, Config::default().chat.tool_rounds);
    assert_eq!(
        parsed.research.attachment_max_bytes,
        Config::default().research.attachment_max_bytes
    );
    assert_eq!(
        parsed.read_url.max_bytes,
        Config::default().read_url.max_bytes
    );
    let defaults = Config::default().retry;
    for (parsed_plan, default_plan) in [
        (&parsed.retry.llm, &defaults.llm),
        (&parsed.retry.read_url, &defaults.read_url),
        (&parsed.retry.search, &defaults.search),
        (&parsed.retry.download, &defaults.download),
        (&parsed.retry.download_fallback, &defaults.download_fallback),
        (&parsed.retry.delivery, &defaults.delivery),
        (&parsed.retry.telegram_file, &defaults.telegram_file),
    ] {
        assert_eq!(parsed_plan.attempts, default_plan.attempts);
        assert_eq!(parsed_plan.base_backoff_ms, default_plan.base_backoff_ms);
        assert_eq!(parsed_plan.max_backoff_ms, default_plan.max_backoff_ms);
        assert_eq!(parsed_plan.retry_statuses, default_plan.retry_statuses);
        assert_eq!(parsed_plan.retry_transport, default_plan.retry_transport);
        assert_eq!(
            parsed_plan.attempt_window_ms,
            default_plan.attempt_window_ms
        );
    }
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn partial_file_keeps_other_defaults() {
    let parsed = Config::parse("[chat]\ntool_rounds = 3\n").unwrap();
    assert_eq!(parsed.chat.tool_rounds, 3);
    assert_eq!(parsed.chat.max_tokens, Config::default().chat.max_tokens);
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn unknown_key_is_rejected() {
    let error = Config::parse("[chat]\nunknown_key = 1\n").unwrap_err();
    assert!(error.contains("unknown_key"), "{error}");
}

const OBSOLETE_MEMORY_KEYS: [&str; 9] = [
    "summary_max_chars",
    "keep_newest",
    "keep_fresh",
    "compact_after_secs",
    "compact_batch_messages",
    "compact_batch_chars",
    "compact_message_chars",
    "compact_passes",
    "load_limit",
];

/// # Panics
///
/// Panics when an obsolete key is silently accepted or misnamed.
#[test]
fn obsolete_memory_keys_are_rejected() {
    for key in OBSOLETE_MEMORY_KEYS {
        let error = Config::parse(&format!("[memory]\n{key} = 1\n")).unwrap_err();
        assert!(error.contains(key), "{key}: {error}");
    }
}

/// # Panics
///
/// Panics when the maintenance interval loses its key or validation.
#[test]
fn memory_maintenance_interval_is_retained_and_validated() {
    let defaults = Config::default();
    assert_eq!(defaults.memory.compact_interval_secs, 600);
    let parsed = Config::parse("[memory]\ncompact_interval_secs = 300\n").unwrap();
    assert_eq!(parsed.memory.compact_interval_secs, 300);
    parsed.validate().unwrap();

    let mut cfg = Config::default();
    cfg.memory.compact_interval_secs = 0;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("memory.compact_interval_secs"), "{error}");
    cfg.memory.compact_interval_secs = 259_201;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("memory.compact_interval_secs"), "{error}");
}

/// # Panics
///
/// Panics when a config cleaned of obsolete keys stops parsing or a removed
/// key survives in the serialized defaults.
#[test]
fn cleaned_memory_config_stays_readable_without_obsolete_keys() {
    let cleaned = "[memory]\nignore_secs = 3600\nrecent_messages = 40\n\
recent_max_chars = 8000\ncompact_interval_secs = 300\nembedding_url = \"\"\n";
    let parsed = Config::parse(cleaned).unwrap();
    parsed.validate().unwrap();
    assert_eq!(parsed.memory.compact_interval_secs, 300);

    let serialized = serde_json::to_value(Config::default()).unwrap();
    let memory = serialized["memory"].as_object().unwrap();
    for key in OBSOLETE_MEMORY_KEYS {
        assert!(
            !memory.contains_key(key),
            "serialized defaults still contain {key}"
        );
    }
    assert!(memory.contains_key("compact_interval_secs"));

    let example = include_str!("../example.config.toml");
    for key in OBSOLETE_MEMORY_KEYS {
        assert!(
            !example.contains(&format!("\n{key} =")),
            "example config still contains {key}"
        );
    }
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn zero_retry_attempts_are_rejected() {
    let mut cfg = Config::default();
    cfg.retry.llm.attempts = 0;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("retry.llm.attempts"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn router_bounds_are_validated() {
    let mut cfg = Config::default();
    cfg.router.jev_min_confidence = 1.5_f64;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("router.jev_min_confidence"), "{error}");

    let mut mode_cfg = Config::default();
    mode_cfg.router.mode = RouterMode::Jev;
    mode_cfg.router.jev_url = "file:///tmp/systemone".into();
    let mode_error = mode_cfg.validate().unwrap_err();
    assert!(mode_error.contains("router.jev_url"), "{mode_error}");

    let mut timeout_cfg = Config::default();
    timeout_cfg.router.jev_timeout_ms = 0;
    let timeout_error = timeout_cfg.validate().unwrap_err();
    assert!(
        timeout_error.contains("router.jev_timeout_ms"),
        "{timeout_error}"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn media_size_limit_resolves_sentinels_and_clamps_to_the_bot_api() {
    let mut cfg = Config::default();
    assert_eq!(cfg.media.max_bytes, 200 * 1024 * 1024);
    cfg.media.max_bytes = 500 * 1024 * 1024;
    assert_eq!(cfg.max_media_bytes(), cfg.telegram.file_limit_bytes);
    cfg.media.max_bytes = 10 * 1024 * 1024;
    assert_eq!(cfg.max_media_bytes(), 10 * 1024 * 1024);
    for unlimited in [-1, 0] {
        cfg.media.max_bytes = unlimited;
        cfg.validate().unwrap();
        assert_eq!(cfg.max_media_bytes(), cfg.telegram.file_limit_bytes);
    }
    cfg.media.max_bytes = 1024;
    cfg.validate().unwrap();
    cfg.media.max_bytes = 1023;
    assert!(cfg.validate().is_err());
    cfg.media.max_bytes = -2;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("media.max_bytes"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn media_duration_limit_resolves_sentinels() {
    let mut cfg = Config::default();
    assert_eq!(cfg.max_video_duration_secs(), Some(17 * 60));
    for unlimited in [-1, 0] {
        cfg.media.max_video_duration_secs = unlimited;
        cfg.validate().unwrap();
        assert_eq!(cfg.max_video_duration_secs(), None);
    }
    cfg.media.max_video_duration_secs = 86_400;
    cfg.validate().unwrap();
    cfg.media.max_video_duration_secs = 86_401;
    assert!(cfg.validate().is_err());
    cfg.media.max_video_duration_secs = -2;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("media.max_video_duration_secs"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn html_bounds_cannot_be_disabled() {
    let mut cfg = Config::default();
    cfg.read_url.max_html_elements = 10;
    assert!(cfg.validate().is_err());
    cfg.read_url.max_html_elements = Config::default().read_url.max_html_elements;
    cfg.read_url.max_redirects = 0;
    assert!(cfg.validate().is_err());
}

/// # Panics
///
/// Panics when an assertion fails.
#[tokio::test]
async fn explicit_missing_config_path_is_an_error() {
    let error = Config::load_explicit(Some(Path::new("/nonexistent/maksut-config.toml")))
        .await
        .unwrap_err();
    assert!(error.contains("maksut-config.toml"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn partial_retry_table_is_rejected() {
    let error = Config::parse("[retry.search]\nattempts = 3\n").unwrap_err();
    assert!(error.contains("base_backoff_ms"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn redirect_cap_cannot_widen_the_documented_bound() {
    let mut cfg = Config::default();
    cfg.read_url.max_redirects = 6;
    assert!(cfg.validate().is_err());
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn search_deadlines_stay_ordered() {
    let mut cfg = Config::default();
    cfg.search.public_soft_deadline_secs = cfg.search.public_hard_deadline_secs + 1;
    assert!(cfg.validate().is_err());
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn provider_aliases_parse() {
    assert_eq!(
        SearchProvider::from_name("ddg"),
        Some(SearchProvider::DuckDuckGo)
    );
    assert_eq!(
        SearchProvider::from_name("duckduckgo"),
        Some(SearchProvider::DuckDuckGo)
    );
    assert_eq!(SearchProvider::from_name("nope"), None);
    let parsed = Config::parse("[search]\nprovider = \"exa\"\n").unwrap();
    assert_eq!(parsed.search.provider, SearchProvider::Exa);
    drop(Config::parse("[search]\nprovider = \"nope\"\n").unwrap_err());
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn retry_backoff_grows_then_caps() {
    let policy = RetryPolicy {
        attempts: 5,
        base_backoff_ms: 100,
        max_backoff_ms: 250,
        retry_statuses: vec![503],
        retry_transport: true,
        attempt_window_ms: None,
    };
    assert_eq!(policy.delay(0), Duration::from_millis(100));
    assert_eq!(policy.delay(1), Duration::from_millis(200));
    assert_eq!(policy.delay(2), Duration::from_millis(250));
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn backoff_must_not_start_above_its_cap() {
    let mut cfg = Config::default();
    cfg.retry.read_url.base_backoff_ms = 5000;
    cfg.retry.read_url.max_backoff_ms = 100;
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("retry.read_url.max_backoff_ms"), "{error}");
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn per_attempt_timeout_must_fit_the_total() {
    let mut cfg = Config::default();
    cfg.read_url.timeout_secs = cfg.read_url.total_timeout_secs + 1;
    assert!(cfg.validate().is_err());
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn garage_bounds_are_validated() {
    let mut cfg = Config::default();
    cfg.garage.max_bytes = 21 * 1024 * 1024;
    assert!(cfg.validate().unwrap_err().contains("garage.max_bytes"));
    cfg.garage.max_bytes = Config::default().garage.max_bytes;
    cfg.garage.bucket = "Bucket/../x".into();
    assert!(cfg.validate().unwrap_err().contains("garage.bucket"));
    cfg.garage.bucket = Config::default().garage.bucket;
    cfg.garage.endpoint = "ftp://example.org".into();
    assert!(cfg.validate().unwrap_err().contains("garage.endpoint"));
    cfg.garage.endpoint = "http://garage:3900".into();
    cfg.validate().unwrap();
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn new_retry_plans_have_bounded_defaults() {
    let retry = Config::default().retry;
    assert_eq!(retry.download.attempts, 2);
    assert_eq!(retry.download.attempt_window_ms, Some(45_000));
    assert!(retry.download.retry_transport);
    assert_eq!(retry.download_fallback.attempts, 1);
    assert_eq!(retry.delivery.attempts, 2);
    assert!(retry.delivery.retry_transport);
    assert_eq!(retry.delivery.retry_statuses, vec![429]);
    assert_eq!(retry.telegram_file.attempts, 2);
    assert!(retry.telegram_file.retry_transport);
    assert_eq!(
        retry.telegram_file.retry_statuses,
        vec![408, 429, 500, 502, 503, 504]
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn subprocess_retry_plans_reject_http_statuses() {
    let mut cfg = Config::default();
    cfg.retry.download.retry_statuses = vec![503];
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("retry.download.retry_statuses"), "{error}");
    cfg.retry.download.retry_statuses.clear();
    cfg.retry.download_fallback.retry_statuses = vec![429];
    let fallback_error = cfg.validate().unwrap_err();
    assert!(
        fallback_error.contains("retry.download_fallback.retry_statuses"),
        "{fallback_error}"
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn delivery_statuses_only_accept_429() {
    let mut cfg = Config::default();
    cfg.retry.delivery.retry_statuses = vec![500];
    let error = cfg.validate().unwrap_err();
    assert!(error.contains("retry.delivery.retry_statuses"), "{error}");
    cfg.retry.delivery.retry_statuses = vec![429];
    cfg.validate().unwrap();
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn retry_attempt_window_is_validated() {
    let mut cfg = Config::default();
    cfg.retry.download.attempt_window_ms = Some(0);
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("retry.download.attempt_window_ms")
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn every_new_retry_plan_is_validated() {
    let mut cfg = Config::default();
    cfg.retry.delivery.attempts = 0;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("retry.delivery.attempts")
    );
}

/// # Panics
///
/// Panics when sandbox config defaults or validation drift.
#[test]
fn python_sandbox_defaults_and_bounds() {
    let defaults = Config::default().python_sandbox;
    assert!(!defaults.enabled);
    assert!(!defaults.public_egress);
    assert_eq!(defaults.max_code_bytes, 32 * 1024);
    assert_eq!(defaults.max_output_bytes, 32 * 1024);
    assert_eq!(defaults.user_cooldown_secs, 15);
    assert_eq!(defaults.chat_cooldown_secs, 5);
    assert_eq!(Config::default().chat.python_calls_per_reply, 32);
    let parsed = Config::parse(
        "[python_sandbox]\nenabled = true\npublic_egress = true\nsocket_path = \"/tmp/sock\"\nmax_output_bytes = 1024\n[chat]\npython_calls_per_reply = 3\n",
    )
    .unwrap();
    parsed.validate().unwrap();
    assert!(parsed.python_sandbox.enabled);
    assert!(parsed.python_sandbox.public_egress);
    assert_eq!(parsed.chat.python_calls_per_reply, 3);

    let mut code_cfg = Config::default();
    code_cfg.python_sandbox.max_code_bytes = 32 * 1024 + 1;
    assert!(
        code_cfg
            .validate()
            .unwrap_err()
            .contains("python_sandbox.max_code_bytes")
    );
    let mut output_cfg = Config::default();
    output_cfg.python_sandbox.max_output_bytes = 1024 * 1024;
    assert!(
        output_cfg
            .validate()
            .unwrap_err()
            .contains("python_sandbox.max_output_bytes")
    );
    let mut timeout_cfg = Config::default();
    timeout_cfg.python_sandbox.request_timeout_secs = 1;
    assert!(
        timeout_cfg
            .validate()
            .unwrap_err()
            .contains("python_sandbox.request_timeout_secs")
    );
    let mut path_cfg = Config::default();
    path_cfg.python_sandbox.socket_path = "   ".into();
    assert!(
        path_cfg
            .validate()
            .unwrap_err()
            .contains("python_sandbox.socket_path")
    );
    let mut cooldown_cfg = Config::default();
    cooldown_cfg.python_sandbox.user_cooldown_secs = 10_801;
    assert!(
        cooldown_cfg
            .validate()
            .unwrap_err()
            .contains("python_sandbox.user_cooldown_secs")
    );
    let mut reply_cfg = Config::default();
    reply_cfg.chat.python_calls_per_reply = 0;
    assert!(
        reply_cfg
            .validate()
            .unwrap_err()
            .contains("chat.python_calls_per_reply")
    );
}

/// # Panics
///
/// Panics when selector defaults or parsing disagree with the ADR.
#[test]
fn selector_defaults_toml_and_bounds_validate() {
    let defaults = Config::default();
    assert!(!defaults.memory.chat_search_selector);
    assert!(defaults.memory.selector_collection.is_empty());
    assert_eq!(defaults.memory.chat_search_window_rows, 5000);
    assert_eq!(defaults.memory.chat_search_window_bytes, 1_048_576);
    assert_eq!(defaults.memory.selector_model, "deepseek-v4.1-flash");
    assert_eq!(defaults.retry.selector.attempts, 1);
    assert!(defaults.retry.selector.retry_statuses.is_empty());
    assert!(!defaults.retry.selector.retry_transport);

    let parsed = Config::parse(
        "[memory]\nchat_search_selector = true\nselector_collection = \"custom_selector\"\n\
         chat_search_window_rows = 123\nchat_search_window_bytes = 4096\n\
         selector_model = \"selector-x\"\n[retry.selector]\nattempts = 1\n\
         base_backoff_ms = 1\nmax_backoff_ms = 1\nretry_statuses = []\nretry_transport = false\n",
    )
    .unwrap();
    parsed.validate().unwrap();
    assert!(parsed.memory.chat_search_selector);
    assert_eq!(parsed.memory.selector_collection, "custom_selector");
    assert_eq!(parsed.memory.chat_search_window_rows, 123);
    assert_eq!(parsed.memory.chat_search_window_bytes, 4096);
    assert_eq!(parsed.memory.selector_model, "selector-x");
    assert_eq!(parsed.retry.selector.attempts, 1);

    let example = Config::parse(include_str!("../example.config.toml")).unwrap();
    assert_eq!(example.retry.selector.attempts, 1);
    assert_eq!(example.retry.selector.base_backoff_ms, 1);
    assert_eq!(example.retry.selector.max_backoff_ms, 1);
    assert!(example.retry.selector.retry_statuses.is_empty());
    assert!(!example.retry.selector.retry_transport);
    assert_eq!(example.retry.selector.attempt_window_ms, None);
    assert_eq!(example.memory.chat_search_window_rows, 5000);
    assert_eq!(example.memory.chat_search_window_bytes, 1_048_576);
}

/// # Panics
///
/// Panics when invalid selector settings are accepted.
#[test]
fn selector_invalid_settings_are_rejected() {
    let mut cfg = Config::default();
    cfg.memory.selector_collection = "bad name".into();
    assert!(cfg.validate().unwrap_err().contains("selector_collection"));
    cfg.memory.selector_collection = "x".repeat(129);
    assert!(cfg.validate().unwrap_err().contains("selector_collection"));
    cfg.memory.selector_collection = String::new();
    cfg.memory.selector_model = "  ".into();
    assert!(cfg.validate().unwrap_err().contains("selector_model"));
    cfg.memory.selector_model = "x".repeat(101);
    assert!(cfg.validate().unwrap_err().contains("selector_model"));
    cfg.memory.selector_model = "model".into();
    cfg.memory.chat_search_window_rows = 5001;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("chat_search_window_rows")
    );
    cfg.memory.chat_search_window_rows = 5000;
    cfg.memory.chat_search_window_bytes = 1_048_577;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("chat_search_window_bytes")
    );
    cfg.memory.chat_search_window_bytes = 1_048_576;
    cfg.retry.selector.attempts = 2;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("retry.selector.attempts")
    );
    cfg.retry.selector.attempts = 1;
    cfg.retry.selector.retry_statuses = vec![500];
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("retry.selector.retry_statuses")
    );
    cfg.retry.selector.retry_statuses.clear();
    cfg.retry.selector.retry_transport = true;
    assert!(
        cfg.validate()
            .unwrap_err()
            .contains("retry.selector.retry_transport")
    );
}
