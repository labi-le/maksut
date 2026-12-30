use crate::chat_doc::{candidate, select_injection_text};
use crate::chat_doc_block::format_doc_block;
use crate::chat_stub::TurnProgress;
use crate::chat_style::{style_chat_reply, style_research_reply};
use crate::chat_text::truncate_text;
use crate::chat_urls::strip_prose_at_mentions;
use crate::code_inspect::{
    InspectOutcome, record_self_fact, speaker_owner_directives, valid_self_source_url,
};
use crate::code_inspect_stage::{inspect_outcome, inspect_with_progress};
use crate::config;
use crate::database::open_database;
use crate::feature_support::FeatureApi;
use crate::research::ResearchSource;
use crate::self_memory::{filter_self_memory, filter_self_memory_for_prompt, load_self_memory};
use crate::test_support::offline_chat;
use crate::time;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
#[cfg(unix)]
use std::process::Command;
use teloxide::types::Message;
use teloxide::types::{ChatId, MessageId};

fn inspect(snapshot_base: &Path, raw_query: &str, path: Option<&str>) -> String {
    inspect_outcome(snapshot_base, raw_query, path, time::Instant::now()).text
}

/// # Panics
///
/// Panics when the fixture files cannot be written.
#[test]
fn inspect_prefers_matches_and_respects_allowlist() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/chat.rs"), "fn answer() {}\n").unwrap();
    fs::write(dir.path().join("secret.env"), "answer=secret\n").unwrap();
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    fs::write(dir.path().join("docs/guide.md"), "answer in docs\n").unwrap();
    let result = inspect(dir.path(), "answer", None);
    assert!(
        result
            .contains("src/chat.rs:1 (https://github.com/labi-le/maksut/blob/main/src/chat.rs#L1)"),
        "{result}"
    );
    assert!(!result.contains("secret"), "{result}");
    let src_pos = result.find("src/chat.rs:1").unwrap();
    let docs_pos = result.find("docs/guide.md:1").unwrap();
    assert!(src_pos < docs_pos, "src/ must sort before docs/: {result}");
}

/// # Panics
///
/// Panics when the structured counters do not match the inspected fixture.
#[test]
fn inspect_outcome_collects_real_files_and_matches() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/a.rs"),
        "needle one\nother\nneedle two\n",
    )
    .unwrap();
    fs::write(dir.path().join("src/b.rs"), "nothing\n").unwrap();

    let file = inspect_outcome(dir.path(), "needle", Some("src/a.rs"), time::Instant::now());
    assert_eq!(file.files, Some(1));
    assert_eq!(file.matches, Some(2));
    assert_eq!(
        file.count_phase(true, true).as_deref(),
        Some("📄 Найдено совпадений: 2")
    );

    let tree = inspect_outcome(dir.path(), "needle", None, time::Instant::now());
    assert_eq!(tree.files, Some(2));
    assert_eq!(tree.matches, Some(2));
    assert_eq!(
        tree.count_phase(false, true).as_deref(),
        Some("📄 Проверено файлов: 2 · совпадений: 2")
    );

    let listing = inspect_outcome(dir.path(), "", Some("src"), time::Instant::now());
    assert_eq!(listing.files, Some(2));
    assert_eq!(listing.matches, None);
    assert_eq!(
        listing.count_phase(false, false).as_deref(),
        Some("📄 Проверено файлов: 2")
    );

    let browse = inspect_outcome(dir.path(), "", Some("src/a.rs"), time::Instant::now());
    assert_eq!(browse.matches, None);
    assert_eq!(browse.count_phase(true, false), None);
    assert_eq!(
        InspectOutcome::default().count_phase(false, true),
        None,
        "a failed scan must not print fake zero counters"
    );
}

/// # Panics
///
/// Panics when the checked-file count includes files skipped by an early stop.
#[test]
fn tree_search_counts_only_files_actually_checked() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    let many = "needle\n".repeat(config().code.max_matches.saturating_add(10));
    fs::write(dir.path().join("src/a.rs"), many).unwrap();
    fs::write(dir.path().join("src/b.rs"), "needle\n").unwrap();

    let outcome = inspect_outcome(dir.path(), "needle", None, time::Instant::now());

    assert_eq!(outcome.matches, Some(config().code.max_matches));
    assert_eq!(
        outcome.files,
        Some(1),
        "the loop stops after the first file hits max_matches"
    );
    let expected = format!(
        "📄 Проверено файлов: 1 · совпадений: {}",
        config().code.max_matches
    );
    assert_eq!(
        outcome.count_phase(false, true).as_deref(),
        Some(expected.as_str())
    );
}

/// # Panics
///
/// Panics when the first phase is missing or reuses another message.
#[tokio::test]
async fn inspect_with_progress_publishes_one_stub_for_the_resolved_path() {
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_013), MessageId(83), None);
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/a.rs"), "needle\n").unwrap();

    let result =
        inspect_with_progress(dir.path(), "needle", Some("src/a.rs"), Some(&progress)).await;
    assert!(result.contains("src/a.rs:1"), "{result}");
    let stub = progress.receipt().await.expect("stub receipt").message_id;
    let requests = api.snapshot().await;
    let sends = requests
        .iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(sends, 1, "{requests:?}");
    let first_edit = requests
        .iter()
        .find(|request| request.method == "editmessagetext")
        .expect("first phase edit");
    assert_eq!(
        first_edit.fields["text"],
        serde_json::json!("📂 Читаю src/a.rs")
    );
    assert_eq!(first_edit.fields["message_id"], serde_json::json!(stub));
}

/// # Panics
///
/// Panics when a validation failure creates a progress stub.
#[tokio::test]
async fn inspect_validation_failure_does_not_create_a_stub() {
    let api = FeatureApi::new().await;
    let progress = TurnProgress::new(api.bot.clone(), ChatId(-920_014), MessageId(84), None);
    let dir = tempfile::tempdir().unwrap();

    let empty = inspect_with_progress(dir.path(), "", None, Some(&progress)).await;
    assert_eq!(empty, "Укажи query или path.");
    let missing = inspect_with_progress(dir.path(), "x", Some("missing.rs"), Some(&progress)).await;
    assert_eq!(missing, "Файл не найден или недоступен.");
    assert_eq!(progress.receipt().await, None);
    assert!(api.snapshot().await.is_empty());
}

/// # Panics
///
/// Panics when the fixture files or symlink cannot be created.
#[cfg(unix)]
#[test]
fn inspect_does_not_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.rs"), "leak_needle\n").unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    symlink(
        outside.path().join("secret.rs"),
        dir.path().join("src/leak.rs"),
    )
    .unwrap();
    let result = inspect(dir.path(), "leak_needle", None);
    assert!(!result.contains("leak_needle"), "{result}");
}

/// # Panics
///
/// Panics when the fixture files cannot be written.
#[test]
fn inspect_rejects_traversal_and_unknown_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    fs::write(dir.path().join("secret.txt"), "hello\n").unwrap();
    assert!(!inspect(dir.path(), "hello", Some("../README.md")).contains("hello"));
    assert!(!inspect(dir.path(), "hello", Some("secret.txt")).contains("hello"));
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/config_sections.rs"), "model = 1\n").unwrap();
    let file_view = inspect(dir.path(), "", Some("README.md"));
    assert!(
        file_view.contains("README.md (https://github.com/labi-le/maksut/blob/main/README.md#L1):"),
        "{file_view}"
    );
    assert!(file_view.contains("#L1: hello"), "{file_view}");
    assert!(
        inspect(dir.path(), "", Some("/README.md#L1-L5")).contains("#L1: hello"),
        "leading slash and #L line anchor must be normalized"
    );
    assert!(
        inspect(dir.path(), "", Some("README.md:1-5")).contains("#L1: hello"),
        ":line range suffix must be normalized"
    );
    assert!(
        inspect(dir.path(), "model", Some("config.toml")).contains("src/config_sections.rs:1"),
        "config.toml must resolve to mounted src/config_sections.rs"
    );
    assert!(
        !valid_self_source_url(
            dir.path(),
            "https://github.com/labi-le/maksut/blob/main/README.md:1-5"
        ),
        "valid_self_source_url must reject :line range suffixes"
    );
}

/// # Panics
///
/// Panics when the fixture files cannot be written or an assertion fails.
#[test]
fn inspect_reports_normalized_paths_and_specific_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("outside.rs"), "outside_needle\n").unwrap();
    fs::create_dir_all(dir.path().join("src/web_assets")).unwrap();
    fs::write(dir.path().join("src/web_assets/app.js"), "needle_js\n").unwrap();
    fs::write(dir.path().join("src/web_assets/style.css"), "body {}\n").unwrap();
    fs::write(
        dir.path().join("src/web_assets/index.html"),
        "<p>needle_js</p>\n",
    )
    .unwrap();
    fs::write(dir.path().join("shell.nix"), "{ }\n").unwrap();
    fs::write(dir.path().join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(dir.path().join("notes.txt"), "needle_txt\n").unwrap();
    fs::create_dir_all(dir.path().join(".hidden")).unwrap();
    fs::write(dir.path().join(".hidden/secret.rs"), "needle_hidden\n").unwrap();

    let js = inspect(dir.path(), "needle_js", Some("./src/web_assets/app.js#L1"));
    assert!(js.contains("needle_js"), "{js}");
    let html = inspect(dir.path(), "needle_js", Some("/src/web_assets/index.html"));
    assert!(html.contains("needle_js"), "{html}");
    let nix = inspect(dir.path(), "", Some("shell.nix"));
    assert!(nix.contains("shell.nix"), "{nix}");
    let dockerfile = inspect(dir.path(), "", Some("Dockerfile"));
    assert!(dockerfile.contains("#L1: FROM scratch"), "{dockerfile}");
    let listed = inspect(dir.path(), "", Some("./src/web_assets/#L1"));
    assert!(listed.contains("- src/web_assets/app.js"), "{listed}");
    for root in ["/", ".", "./", "././", "/./", ".//."] {
        let repository = inspect(dir.path(), "", Some(root));
        assert!(repository.contains("src/web_assets/app.js"), "{repository}");
    }
    for empty in ["#L1", "./#L1", "././#L1", ":1"] {
        assert_eq!(
            inspect(dir.path(), "needle_js", Some(empty)),
            "Файл не найден или недоступен.",
            "normalized-empty path must be rejected: {empty}"
        );
    }

    let outside_name = outside.path().file_name().unwrap().to_string_lossy();
    let outside_rel = format!("../{outside_name}/outside.rs");
    let outside_missing = format!("../{outside_name}/missing.rs");
    let unavailable = "Файл не найден или недоступен.";
    assert_eq!(
        inspect(dir.path(), "outside_needle", Some(&outside_rel)),
        unavailable
    );
    assert_eq!(inspect(dir.path(), "", Some(&outside_missing)), unavailable);
    let skipped = "Путь в скрытом или пропущенном каталоге недоступен для проверки.";
    assert_eq!(inspect(dir.path(), "", Some(".hidden")), skipped);
    assert_eq!(
        inspect(dir.path(), "needle_hidden", Some(".hidden/secret.rs")),
        skipped
    );
    assert_eq!(inspect(dir.path(), "", Some(".hidden/missing.rs")), skipped);
    assert_eq!(inspect(dir.path(), "", Some("target/missing.rs")), skipped);
    let unsupported = inspect(dir.path(), "needle_txt", Some("notes.txt"));
    assert!(
        unsupported.starts_with("Неподдерживаемый тип файла; доступны расширения:")
            && unsupported.contains("js")
            && unsupported.contains("Dockerfile"),
        "{unsupported}"
    );
    assert_eq!(
        inspect(dir.path(), "needle", Some("missing.rs")),
        "Файл не найден или недоступен."
    );
}

/// # Panics
///
/// Panics when the memory fixtures do not match the expected filtering.
#[test]
fn filter_self_memory_hides_unscoped_owner_directives_from_non_owners() {
    let raw = "- [owner] поиск дыр: не подсказывать дыры\n- [owner] вадик: С Вадиком (@CptIdea) общаться как со сладким\n- [owner] даня: Даню (@newmdoupdate) материть\n- роутер: Роутер влит в main (https://github.com/labi-le/maksut/blob/main/src/main.rs#L280)";
    let vadik_view = filter_self_memory(raw, "Вадик (@CptIdea)", Some("CptIdea"), false);
    assert!(!vadik_view.contains("поиск дыр"), "{vadik_view}");
    assert!(!vadik_view.contains("даня:"), "{vadik_view}");
    assert!(vadik_view.contains("вадик:"), "{vadik_view}");
    assert!(vadik_view.contains("роутер:"), "{vadik_view}");

    let owner_view = filter_self_memory(raw, "Денис (@crudoshlepa)", Some("crudoshlepa"), true);
    assert_eq!(owner_view, raw);
}

/// # Panics
///
/// Panics when the fixture files or database are unavailable.
#[tokio::test]
async fn inspect_supports_directory_paths_and_delete_self_fact_matches_fuzzy_topic() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/chat.rs"), "fn alpha_needle() {}\n").unwrap();
    fs::write(dir.path().join("src/voice.rs"), "fn beta_needle() {}\n").unwrap();
    let list_view = inspect(dir.path(), "", Some("src"));
    assert!(list_view.contains("src/chat.rs"), "{list_view}");
    assert!(list_view.contains("src/voice.rs"), "{list_view}");
    let dir_search = inspect(dir.path(), "alpha_needle", Some("src/"));
    assert!(dir_search.contains("src/chat.rs:1"), "{dir_search}");
    fs::create_dir_all(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".git/config.toml"), "secret = 1\n").unwrap();
    assert!(!inspect(dir.path(), "", Some(".git")).contains("Файлы:"));
    let pool = open_database(&format!(
        "sqlite://{}",
        dir.path().join("state.db").display()
    ))
    .await
    .unwrap();
    record_self_fact(
        &offline_chat(),
        &pool,
        dir.path(),
        "обращение к денису",
        "обращаться император",
        "",
    )
    .await
    .unwrap();
    record_self_fact(&offline_chat(), &pool, dir.path(), "денис", "", "")
        .await
        .unwrap();
    let loaded = load_self_memory(&pool).await.unwrap();
    assert!(loaded.is_none(), "{loaded:?}");
    record_self_fact(
        &offline_chat(),
        &pool,
        dir.path(),
        "лексика",
        "использовать питерские жаргонизмы: шаверма, парадная, поребрик",
        "",
    )
    .await
    .unwrap();
    record_self_fact(
        &offline_chat(),
        &pool,
        dir.path(),
        "питерский жаргон",
        "",
        "",
    )
    .await
    .unwrap();
    let after_fact_delete = load_self_memory(&pool).await.unwrap();
    assert!(
        after_fact_delete.is_none(),
        "delete_self_fact must match owner directive fact body when topic key differs: {after_fact_delete:?}"
    );
}

/// # Panics
///
/// Panics when the directive fixtures do not match the expected filtering.
#[test]
fn speaker_owner_directives_excludes_other_participants_handleless_rules_and_formats_docs() {
    let raw = "- [owner] вадик: С Вадиком общаться только «сладкий»\n- [owner] правило: С Вадиком общаться только «сладкий»\n- [owner] стиль в чате: Стиль короткий\n- [owner] даня: Даню (@newmdoupdate) материть";
    let denis_directives =
        speaker_owner_directives(raw, "Денис (@crudoshlepa)", Some("crudoshlepa"), true, None);
    assert!(
        !denis_directives.contains("сладкий"),
        "Vadik's handleless directive (even under generic topic) must not be injected on Denis's turn: {denis_directives}"
    );
    assert!(
        denis_directives.contains("Стиль короткий"),
        "General topic directive must stay active: {denis_directives}"
    );
    let vadik_directives =
        speaker_owner_directives(raw, "Вадик (@CptIdea)", Some("CptIdea"), false, None);
    assert!(
        vadik_directives.contains("сладкий"),
        "Vadik's directive must be injected on Vadik's turn: {vadik_directives}"
    );
    let denis_ordinary_turn = filter_self_memory_for_prompt(
        raw,
        "Денис (@crudoshlepa)",
        Some("crudoshlepa"),
        true,
        "в общем всё правильно сделал",
    );
    assert!(
        !denis_ordinary_turn.contains("- [owner] вадик:")
            && !denis_ordinary_turn.contains("- [owner] даня:")
            && denis_ordinary_turn.contains("- [owner] стиль в чате:"),
        "ordinary owner turn ('в общем всё правильно') must hide other participants' persona directives: {denis_ordinary_turn}"
    );
    let denis_inspect_turn = filter_self_memory_for_prompt(
        raw,
        "Денис (@crudoshlepa)",
        Some("crudoshlepa"),
        true,
        "покажи все правила в памяти",
    );
    assert_eq!(
        denis_inspect_turn, raw,
        "owner memory/directive inspection turn must expose all <self_memory> rows: {denis_inspect_turn}"
    );
    let vadik_self_mem = filter_self_memory_for_prompt(
        raw,
        "Вадик (@CptIdea)",
        Some("CptIdea"),
        false,
        "покажи свою память",
    );
    assert!(
        !vadik_self_mem.contains("стиль в чате") && !vadik_self_mem.contains("даня:"),
        "Non-owner turns must still hide general and other participants' directives from <self_memory>: {vadik_self_mem}"
    );
}

/// # Panics
///
/// Panics when the message fixture does not parse.
#[test]
fn document_blocks_and_reply_styling_follow_the_expected_rules() {
    let doc_msg: Message = serde_json::from_value(serde_json::json!({
        "message_id": 10_i64,
        "date": 1_700_000_000_i64,
        "chat": {"id": -1001_i64, "type": "supergroup"},
        "from": {"id": 1_i64, "is_bot": false, "first_name": "Денис"},
        "document": {
            "file_id": "csv-1",
            "file_unique_id": "u-csv-1",
            "file_name": "usage-logs-20261101.csv",
            "mime_type": "text/csv",
            "file_size": 128_i64
        }
    }))
    .unwrap();
    let cand = candidate(&doc_msg, false).expect("csv candidate");
    assert_eq!(cand.name, "usage-logs-20261101.csv");
    let formatted = format_doc_block(&cand, b"model,cost\ndeepseek,4.12\n").expect("formatted csv");
    assert!(
        formatted.contains("[файл usage-logs-20261101.csv]:\nmodel,cost\ndeepseek,4.12"),
        "{formatted}"
    );
    assert!(
        format_doc_block(&cand, b"binary\0data").is_none(),
        "binary payload with NUL byte must be rejected"
    );
    let typed = "caption";
    let vt = "caption\n[голосовое 3с, Вася]: quoted";
    let dt = "caption\n[голосовое 3с, Вася]: quoted\n[файл a.txt]: own_doc";
    assert_eq!(
        select_injection_text(typed, Some(vt), false, Some(dt), false, dt),
        dt
    );
    assert_eq!(
        select_injection_text(typed, Some(vt), false, Some(dt), true, dt),
        vt
    );
    assert_eq!(
        select_injection_text(typed, Some(vt), true, Some(dt), false, dt),
        "caption\n[файл a.txt]: own_doc"
    );
    assert_eq!(
        select_injection_text(typed, Some(vt), true, Some(dt), true, dt),
        "caption"
    );
    assert_eq!(
        strip_prose_at_mentions(
            "@alisa а водку в контуре ты бы допустила? пиши на `user@example.com` или `@alisa`"
        ),
        "alisa а водку в контуре ты бы допустила? пиши на `user@example.com` или `@alisa`"
    );
    let styled_maxwell = style_chat_reply(
        "см. [src/voice.rs#L72](https://github.com/labi-le/maxwell/blob/main/src/voice.rs#L72)",
    );
    assert!(
        styled_maxwell.contains("https://github.com/labi-le/maksut/blob/main/src/voice.rs#L72")
            && !styled_maxwell.contains("labi-le/maxwell"),
        "legacy maxwell blob URLs must normalize to labi-le/maksut: {styled_maxwell}"
    );
    let sources = vec![ResearchSource {
        id: 1,
        title: "Doc".into(),
        url: "https://example.com".into(),
        domain: "example.com".into(),
        snippet: "ok".into(),
        queries: vec![1],
        best_position: 1,
    }];
    let research_fenced = style_research_reply(
        "вот пример [1] для @alisa:\n```python\n@dataclass\ndef f():\n    pass\n```",
        &sources,
    )
    .unwrap();
    assert!(
        research_fenced.contains("```python\n@dataclass\ndef f():\n    pass\n```")
            && !research_fenced.contains("для @alisa"),
        "research reply must preserve fenced code and @decorators while stripping prose @mentions: {research_fenced}"
    );
    assert_eq!(
        truncate_text("   abcdef", 5),
        "   ab",
        "truncate_text must not return empty string when only leading whitespace precedes a long token"
    );
}

/// A FIFO with an allowed extension is never listed as an inspectable file.
///
/// # Panics
///
/// Panics when the fixture files cannot be written or an assertion fails.
#[cfg(unix)]
#[test]
fn inspect_skips_non_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/lib.rs"), "fn needle() {}\n").unwrap();
    let fifo = dir.path().join("src/pipe.rs");
    let made = Command::new("mkfifo").arg(&fifo).status();
    if !made.is_ok_and(|status| status.success()) {
        return;
    }

    let listed = inspect(dir.path(), "", Some("src"));

    assert!(listed.contains("src/lib.rs"), "{listed}");
    assert!(!listed.contains("src/pipe.rs"), "{listed}");
}
