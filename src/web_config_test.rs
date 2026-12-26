use crate::web_config::{ConfigEditor, ConfigWriteError};
use crate::web_config_meta::{EditKind, is_secret, mask};
use crate::*;
#[cfg(unix)]
use rustix::process::geteuid;
use serde_json::json;

fn no_env(_name: &str) -> Option<String> {
    None
}

fn media_env(name: &str) -> Option<String> {
    (name == "MAX_MEDIA_BYTES").then(|| "1000".to_owned())
}

fn editor(path: PathBuf) -> ConfigEditor {
    ConfigEditor::new(path, no_env, true)
}

/// Mirrors the editor's leaf walk so the test counts paths independently.
fn flatten(value: &Value, prefix: &str, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            for (name, child) in map {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten(child, &path, out);
            }
        }
        leaf @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Array(_)) => {
            out.push((prefix.to_owned(), leaf.clone()));
        }
    }
}

/// Editing one key keeps comments and unrelated keys.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn edit_preserves_comments_and_other_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "# top comment\n[chat]\n# reply comment\nreply_max_chars = 3900  # inline\ntool_rounds = 8\n",
    )
    .unwrap();
    let _echoed: Value = editor(path.clone())
        .write("chat.reply_max_chars", Some(&json!(3800_i64)), false)
        .await
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("# top comment"), "{text}");
    assert!(text.contains("# reply comment"), "{text}");
    assert!(text.contains("# inline"), "{text}");
    assert!(text.contains("reply_max_chars = 3800"), "{text}");
    assert!(text.contains("tool_rounds = 8"), "{text}");
    assert_eq!(
        Config::parse(&text).unwrap().chat.reply_max_chars,
        3800,
        "{text}"
    );
}

/// A fresh file carries only the section that was edited.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn creates_a_missing_file_with_only_the_edited_section() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let _echoed: Value = editor(path.clone())
        .write("memory.ignore_secs", Some(&json!(3600_i64)), false)
        .await
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("[memory]"), "{text}");
    assert_eq!(
        Config::parse(&text).unwrap().memory.ignore_secs,
        3600,
        "{text}"
    );
}

/// Every leaf kind round-trips through the document and the startup parser.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn writes_bools_floats_lists_and_optional_strings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let instance = editor(path.clone());
    let _enabled: Value = instance
        .write("voice.enabled", Some(&json!(false)), false)
        .await
        .unwrap();
    let _confidence: Value = instance
        .write(
            "llm.reasoning.min_confidence",
            Some(&json!(0.75_f64)),
            false,
        )
        .await
        .unwrap();
    let _statuses: Value = instance
        .write(
            "retry.llm.retry_statuses",
            Some(&json!([429_i64, 500_i64])),
            false,
        )
        .await
        .unwrap();
    let _effort: Value = instance
        .write("llm.reasoning_effort", Some(&json!("high")), false)
        .await
        .unwrap();
    let _jar: Value = instance
        .write("paths.cookies_file", Some(&json!("cookies.txt")), false)
        .await
        .unwrap();
    let _window: Value = instance
        .write("retry.llm.attempt_window_ms", Some(&json!(3000_i64)), false)
        .await
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let parsed = Config::parse(&text).unwrap();
    assert!(!parsed.voice.enabled, "{text}");
    assert!((parsed.llm.reasoning.min_confidence - 0.75).abs() < f64::EPSILON);
    assert_eq!(parsed.retry.llm.retry_statuses, vec![429, 500], "{text}");
    assert_eq!(parsed.llm.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(parsed.paths.cookies_file.as_deref(), Some("cookies.txt"));
    assert_eq!(parsed.retry.llm.attempt_window_ms, Some(3000));

    // JSON `null` is not a TOML value and must not silently unset a key;
    // clearing is the explicit `reset` flag.
    let null = instance
        .write("paths.cookies_file", Some(&Value::Null), false)
        .await;
    assert!(matches!(null, Err(ConfigWriteError::Rejected(_))));
    let null_window = instance
        .write("retry.llm.attempt_window_ms", Some(&Value::Null), false)
        .await;
    assert!(matches!(null_window, Err(ConfigWriteError::Rejected(_))));

    let _removed: Value = instance
        .write("paths.cookies_file", None, true)
        .await
        .unwrap();
    let _cleared: Value = instance
        .write("retry.llm.attempt_window_ms", None, true)
        .await
        .unwrap();
    let after = fs::read_to_string(&path).unwrap();
    assert!(!after.contains("cookies_file"), "{after}");
    assert!(!after.contains("attempt_window_ms"), "{after}");
    let reparsed = Config::parse(&after).unwrap();
    assert_eq!(reparsed.paths.cookies_file, None);
    assert_eq!(reparsed.retry.llm.attempt_window_ms, None);
}

/// A reset removes the key so the built-in default applies again.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn reset_removes_the_key_from_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let instance = editor(path.clone());
    let _echoed: Value = instance
        .write("chat.tool_rounds", Some(&json!(9_i64)), false)
        .await
        .unwrap();
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("tool_rounds = 9")
    );
    let echoed = instance
        .write("chat.tool_rounds", None, true)
        .await
        .unwrap();
    assert_eq!(echoed, Value::Null);
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("tool_rounds"), "{text}");
    assert_eq!(
        Config::parse(&text).unwrap().chat.tool_rounds,
        Config::default().chat.tool_rounds
    );
}

/// The empty numeric retry lists can be edited, not only displayed: their
/// default carries no element type, so the kind override makes them `int_list`.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn writes_an_empty_numeric_retry_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let instance = editor(path.clone());
    // The list must stay empty (yt-dlp exposes no HTTP statuses), but the kind
    // is now `int_list`, so an empty array round-trips instead of failing as a
    // string list.
    let _written: Value = instance
        .write("retry.download.retry_statuses", Some(&json!([])), false)
        .await
        .unwrap();
    let parsed = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed.retry.download.retry_statuses, Vec::<u16>::new());

    // A non-empty value now reaches validation and is refused for its meaning,
    // not for its JSON type.
    let rejected = instance
        .write(
            "retry.download.retry_statuses",
            Some(&json!([429_i64])),
            false,
        )
        .await
        .unwrap_err();
    assert!(
        rejected.message().contains("not used"),
        "{}",
        rejected.message()
    );
}

/// A required `[retry.<plan>]` leaf cannot simply be deleted: the table would
/// lose a field `RetryPolicy` requires. Reset writes the default there, while
/// the optional `attempt_window_ms` is still removed.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn reset_restores_a_required_retry_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let instance = editor(path.clone());
    let _written: Value = instance
        .write("retry.llm.attempts", Some(&json!(7_i64)), false)
        .await
        .unwrap();
    let _reset: Value = instance
        .write("retry.llm.attempts", None, true)
        .await
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let parsed = Config::parse(&text).unwrap();
    assert_eq!(
        parsed.retry.llm.attempts,
        RetryPolicy::llm().attempts,
        "{text}"
    );
    assert!(text.contains("attempts"), "{text}");

    // Resetting a required leaf on a file that never had the table creates a
    // complete table instead of an invalid fragment.
    let second_dir = tempfile::tempdir().unwrap();
    let second_path = second_dir.path().join("config.toml");
    let second_editor = editor(second_path.clone());
    let _second_reset: Value = second_editor
        .write("retry.search.retry_statuses", None, true)
        .await
        .unwrap();
    let after_required = Config::parse(&fs::read_to_string(&second_path).unwrap()).unwrap();
    assert_eq!(
        after_required.retry.search.retry_statuses,
        RetryPolicy::search().retry_statuses
    );

    // The optional window is removed, and the table still parses.
    let _removed: Value = second_editor
        .write("retry.search.attempt_window_ms", None, true)
        .await
        .unwrap();
    let after_optional = Config::parse(&fs::read_to_string(&second_path).unwrap()).unwrap();
    assert_eq!(after_optional.retry.search.attempt_window_ms, None);
}

/// Masking is the single gate between a secret value and a response body.
///
/// # Panics
///
/// Panics when the helper keeps or drops a value unexpectedly.
#[test]
fn mask_hides_secret_values() {
    assert_eq!(mask(Value::from("s3cret"), true), Value::from("***"));
    assert_eq!(mask(Value::from("plain"), false), Value::from("plain"));
}

/// Resetting a retry leaf always yields the plan default, whether or not the
/// table was already in the file.
///
/// `retry.download.attempt_window_ms` defaults to `Some(45_000)`; deleting the
/// leaf would mean `None` inside an existing table but the plan default when
/// the table is absent, so reset writes the default explicitly.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn reset_restores_the_download_window_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let instance = editor(path.clone());
    let _set: Value = instance
        .write(
            "retry.download.attempt_window_ms",
            Some(&json!(5000_i64)),
            false,
        )
        .await
        .unwrap();
    let _reset: Value = instance
        .write("retry.download.attempt_window_ms", None, true)
        .await
        .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        Config::parse(&text)
            .unwrap()
            .retry
            .download
            .attempt_window_ms,
        Some(45_000),
        "{text}"
    );

    // An absent table must produce the same value, not `None`.
    let empty_dir = tempfile::tempdir().unwrap();
    let empty_path = empty_dir.path().join("config.toml");
    let empty_editor = editor(empty_path.clone());
    let _default: Value = empty_editor
        .write("retry.download.attempt_window_ms", None, true)
        .await
        .unwrap();
    let empty_text = fs::read_to_string(&empty_path).unwrap();
    assert_eq!(
        Config::parse(&empty_text)
            .unwrap()
            .retry
            .download
            .attempt_window_ms,
        Some(45_000),
        "{empty_text}"
    );

    // A hand-written table with only the optional leaf is completed first.
    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy_path = legacy_dir.path().join("config.toml");
    fs::write(&legacy_path, "[retry.download]\nattempt_window_ms = 5000\n").unwrap();
    let legacy_editor = editor(legacy_path.clone());
    let _cleared: Value = legacy_editor
        .write("retry.download.attempt_window_ms", None, true)
        .await
        .unwrap();
    let legacy_text = fs::read_to_string(&legacy_path).unwrap();
    assert_eq!(
        Config::parse(&legacy_text)
            .unwrap()
            .retry
            .download
            .attempt_window_ms,
        Some(45_000),
        "{legacy_text}"
    );
}

/// An empty string is a valid explicit value and turns reasoning off, so the
/// UI can clear `llm.reasoning_effort` instead of resetting it to `"auto"`.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn empty_string_clears_the_reasoning_effort() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let _cleared: Value = editor(path.clone())
        .write("llm.reasoning_effort", Some(&json!("")), false)
        .await
        .unwrap();
    let parsed = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(parsed.llm.reasoning_effort.as_deref(), Some(""));
    assert!(matches!(
        ReasoningMode::from_settings(&parsed.llm),
        ReasoningMode::Off
    ));
}

/// Unknown keys, unknown enum names, and wrong types are rejected without a
/// write.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn refuses_unknown_keys_enum_names_and_wrong_types() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = 8\n").unwrap();
    let instance = editor(path.clone());
    let unknown = instance
        .write("chat.missing", Some(&json!(1_i64)), false)
        .await;
    assert!(matches!(unknown, Err(ConfigWriteError::Rejected(_))));
    let missing = instance.write("nope.key", Some(&json!(1_i64)), false).await;
    assert!(matches!(missing, Err(ConfigWriteError::Rejected(_))));
    let wrong_type = instance
        .write("chat.tool_rounds", Some(&json!("8")), false)
        .await;
    assert!(matches!(wrong_type, Err(ConfigWriteError::Rejected(_))));
    let bad_enum = instance
        .write("router.mode", Some(&json!("wat")), false)
        .await;
    assert!(matches!(bad_enum, Err(ConfigWriteError::Rejected(_))));
    let bad_element = instance
        .write("retry.llm.retry_statuses", Some(&json!(["429"])), false)
        .await;
    assert!(matches!(bad_element, Err(ConfigWriteError::Rejected(_))));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[chat]\ntool_rounds = 8\n"
    );
}

/// A key shadowed by the environment is a conflict, not a silent no-op.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn refuses_a_key_that_the_environment_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[media]\nmax_bytes = 45000000\n").unwrap();
    let instance = ConfigEditor::new(path.clone(), media_env, false);
    let error = instance
        .write("media.max_bytes", Some(&json!(1_000_000_i64)), false)
        .await
        .unwrap_err();
    assert!(
        error.message().contains("MAX_MEDIA_BYTES"),
        "{}",
        error.message()
    );
    assert!(error.is_conflict());
    assert!(!error.is_internal());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[media]\nmax_bytes = 45000000\n"
    );
}

/// A candidate that startup would reject is refused and the file is unchanged.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn refuses_a_value_that_fails_startup_validation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[chat]\ntool_rounds = 8\n";
    fs::write(&path, original).unwrap();
    let error = editor(path.clone())
        .write("chat.tool_rounds", Some(&json!(0_i64)), false)
        .await
        .unwrap_err();
    assert!(
        error.message().contains("chat.tool_rounds"),
        "{}",
        error.message()
    );
    assert!(!error.is_internal());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

/// Every rewrite first keeps the previous file as `config.toml.bak`.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn keeps_a_backup_of_the_previous_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[chat]\ntool_rounds = 8\n";
    fs::write(&path, original).unwrap();
    let _echoed: Value = editor(path.clone())
        .write("chat.tool_rounds", Some(&json!(10_i64)), false)
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(path.with_file_name("config.toml.bak")).unwrap(),
        original
    );
}

/// A rewrite keeps the file's existing mode.
///
/// # Panics
///
/// Panics when a temp dir, file read, permission change, or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn keeps_the_original_file_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = 8\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let _echoed: Value = editor(path.clone())
        .write("chat.tool_rounds", Some(&json!(9_i64)), false)
        .await
        .unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

/// A missing explicit config path is an operator error, never a fresh file.
///
/// # Panics
///
/// Panics when a temp dir or assertion fails.
#[tokio::test]
async fn refuses_to_recreate_an_explicit_missing_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("custom.toml");
    let error = ConfigEditor::new(path.clone(), no_env, false)
        .write("chat.tool_rounds", Some(&json!(10_i64)), false)
        .await
        .unwrap_err();
    assert!(error.is_internal(), "{}", error.message());
    assert!(
        !path.exists(),
        "a missing explicit MAKSUT_CONFIG is an operator error, not a fresh file"
    );
}

/// A fresh config is created readable by its owner only.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn creates_a_new_config_owner_readable_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let _echoed: Value = editor(path.clone())
        .write("chat.tool_rounds", Some(&json!(10_i64)), false)
        .await
        .unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "a fresh config must never be world-readable");
}

/// The described tree covers every leaf of `Config::default()` exactly once,
/// with its default value and a typed kind.
///
/// # Panics
///
/// Panics when a temp dir, serialization, or assertion fails.
#[test]
fn describe_covers_every_config_leaf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sections = editor(path)
        .describe(&Config::default(), &Config::default())
        .expect("default config serializes");
    assert_eq!(sections.len(), 27, "one section per top-level key");

    let mut keys = Vec::new();
    let mut kinds = Vec::new();
    for section in &sections {
        for key in &section.keys {
            keys.push(key.key.clone());
            kinds.push(key.kind);
        }
    }
    let mut sorted = keys.clone();
    sorted.sort();
    let unique = sorted.len();
    sorted.dedup();
    assert_eq!(sorted.len(), unique, "a key is described twice");

    let expected = serde_json::to_value(Config::default()).unwrap();
    let mut leaves = Vec::new();
    flatten(&expected, "", &mut leaves);
    assert_eq!(keys.len(), leaves.len(), "the tree misses a leaf");
    for (key, default) in leaves {
        let described = sections
            .iter()
            .flat_map(|section| &section.keys)
            .find(|view| view.key == key)
            .unwrap_or_else(|| panic!("{key} is missing"));
        assert_eq!(described.default, default, "{key}");
        assert_eq!(described.value, default, "{key}");
        assert_eq!(described.active, default, "{key}");
    }
    for kind in [
        EditKind::Int,
        EditKind::Float,
        EditKind::Bool,
        EditKind::Str,
        EditKind::IntList,
        EditKind::OptionalStr,
        EditKind::OptionalInt,
    ] {
        assert!(kinds.contains(&kind), "{kind:?} never appears");
    }
    let lookup = |key: &str| {
        sections
            .iter()
            .flat_map(|section| &section.keys)
            .find(|view| view.key == key)
            .unwrap_or_else(|| panic!("{key} is missing"))
    };
    assert_eq!(
        lookup("retry.download.retry_statuses").kind,
        EditKind::IntList
    );
    assert_eq!(
        lookup("retry.download_fallback.retry_statuses").kind,
        EditKind::IntList
    );
    assert_eq!(
        lookup("retry.selector.retry_statuses").kind,
        EditKind::IntList
    );
    assert_eq!(
        lookup("retry.voice_stt.retry_statuses").kind,
        EditKind::IntList
    );
    assert_eq!(
        lookup("retry.voice_stt.attempt_window_ms").kind,
        EditKind::OptionalInt
    );
    assert_eq!(
        lookup("retry.selector.attempt_window_ms").kind,
        EditKind::OptionalInt
    );
}

/// `describe` marks environment-shadowed keys and their variable.
///
/// # Panics
///
/// Panics when a temp dir or assertion fails.
#[test]
fn describe_marks_environment_shadowed_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sections = ConfigEditor::new(path, media_env, false)
        .describe(&Config::default(), &Config::default())
        .unwrap();
    let media = sections
        .iter()
        .flat_map(|section| &section.keys)
        .find(|view| view.key == "media.max_bytes")
        .unwrap();
    assert!(media.env_shadowed);
    assert_eq!(media.env, Some("MAX_MEDIA_BYTES"));
    assert!(media.restart_required);
    let chat = sections
        .iter()
        .flat_map(|section| &section.keys)
        .find(|view| view.key == "chat.tool_rounds")
        .unwrap();
    assert!(!chat.env_shadowed);
    assert_eq!(chat.kind, EditKind::Int);
}

/// `value` reflects the file even when the running process still holds the old
/// configuration; `active` reflects what startup installed.
///
/// # Panics
///
/// Panics when a temp dir, file read, or assertion fails.
#[tokio::test]
async fn reports_the_file_value_and_the_active_value_separately() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = 9\n").unwrap();
    let instance = editor(path);
    let file = instance.current().await.unwrap();
    let sections = instance.describe(&Config::default(), &file).unwrap();
    let entry = sections
        .iter()
        .flat_map(|section| &section.keys)
        .find(|view| view.key == "chat.tool_rounds")
        .unwrap();
    assert_eq!(entry.value, json!(9_i64));
    assert_eq!(entry.active, json!(128_i64));
    assert_eq!(entry.default, json!(128_i64));
}

/// An invalid file is reported instead of showing installed values.
///
/// # Panics
///
/// Panics when a temp dir or assertion fails.
#[tokio::test]
async fn current_rejects_an_invalid_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = \"x\"\n").unwrap();
    let failure = editor(path)
        .current()
        .await
        .expect_err("invalid TOML must be reported");
    assert!(failure.message().contains("config.toml"));
}

/// A range error is shown as the file value; startup validation is separate.
///
/// # Panics
///
/// Panics when a temp dir or assertion fails.
#[tokio::test]
async fn current_shows_an_out_of_range_file_without_validating() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = 0\n").unwrap();
    let file = editor(path).current().await.unwrap();
    assert_eq!(file.chat.tool_rounds, 0);
}

/// Web defaults validate, and each malformed public URL or bound is refused.
///
/// # Panics
///
/// Panics when a validation result differs from the expected one.
#[test]
fn web_section_defaults_and_validation() {
    let default = Config::default();
    assert!(!default.web.enabled);
    assert_eq!(default.web.listen, "0.0.0.0:8090");
    assert_eq!(default.web.auth_max_age_secs, 86_400);
    default.validate().unwrap();

    let mut bad_listen = default.clone();
    bad_listen.web.listen = "not-a-socket".into();
    assert!(bad_listen.validate().is_err());

    let mut plain = default.clone();
    plain.web.public_url = Some("http://example.org/app".into());
    assert!(plain.validate().is_err());

    let mut queried = default.clone();
    queried.web.public_url = Some("https://example.org/app?q=1".into());
    assert!(queried.validate().is_err());

    let mut prefixed = default.clone();
    prefixed.web.public_url = Some("https://example.org/app".into());
    assert!(
        prefixed.validate().is_err(),
        "the router serves every route at the root"
    );

    let mut secure = default.clone();
    secure.web.public_url = Some("https://example.org".into());
    secure.validate().unwrap();
    secure.web.public_url = Some("https://example.org/".into());
    secure.validate().unwrap();

    let mut stale = default.clone();
    stale.web.auth_max_age_secs = 59;
    assert!(stale.validate().is_err());

    let mut huge = default;
    huge.web.max_body_bytes = 3 * 1024 * 1024 + 1;
    assert!(huge.validate().is_err());
}

/// The example template documents the same web defaults as the code.
///
/// # Panics
///
/// Panics when the embedded template does not parse or a default differs.
#[test]
fn example_template_carries_the_web_defaults() {
    let parsed = Config::parse(include_str!("../example.config.toml")).unwrap();
    assert!(!parsed.web.enabled);
    assert_eq!(parsed.web.listen, Config::default().web.listen);
    assert_eq!(parsed.web.public_url, None);
}

/// A preview follows startup validation for both good and bad candidates.
///
/// # Panics
///
/// Panics when a candidate is accepted or rejected unexpectedly.
#[test]
fn preview_rejects_a_candidate_that_startup_would_reject() {
    let chat_error = Config::preview("[chat]\nreply_max_chars = 0\n").unwrap_err();
    assert!(chat_error.contains("reply_max_chars"), "{chat_error}");
    let web_error = Config::preview("[web]\nlisten = \"nope\"\n").unwrap_err();
    assert!(web_error.contains("web.listen"), "{web_error}");
    let loaded = Config::preview("[chat]\nreply_max_chars = 3900\n").unwrap();
    assert_eq!(loaded.chat.reply_max_chars, 3900);
}

/// Credential-looking paths are the only ones masked, and ordinary model
/// names are not.
///
/// # Panics
///
/// Panics when the classifier disagrees.
#[test]
fn secret_names_are_detected_by_word() {
    assert!(is_secret("garage.access_key"));
    assert!(is_secret("llm.api_token"));
    assert!(is_secret("web.secret"));
    assert!(is_secret("some.password"));
    assert!(!is_secret("llm.model"));
    assert!(!is_secret("paths.database_url"));
    assert!(!is_secret("chat.keyboard"));
}

/// A write failure surfaces as an internal error, not a user error.
///
/// # Panics
///
/// Panics when a temp dir, permission change, or assertion fails; returns early
/// when the test runs as root.
#[cfg(unix)]
#[tokio::test]
async fn classifies_a_write_failure_as_internal() {
    use std::os::unix::fs::PermissionsExt as _;
    // root ignores the directory mode, so the failure cannot be provoked.
    if geteuid().is_root() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "[chat]\ntool_rounds = 8\n").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let result = editor(path.clone())
        .write("chat.tool_rounds", Some(&json!(9_i64)), false)
        .await;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let error = result.unwrap_err();
    assert!(error.is_internal(), "{}", error.message());
}
