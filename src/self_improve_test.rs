use crate::feature_support::FeatureApi;
use crate::improve_audit::{ChatAuditTask, goal_limit, queue_chat_audit, queued_fingerprint};
use crate::improve_store::read_json;
use crate::test_support::*;
use crate::*;
use serde_json::json;
extern crate alloc;
use alloc::collections::BTreeMap;

/// # Panics
///
/// Panics if the update JSON does not match the `Message` type.
fn message(chat_id: i64, chat_type: &str, from: u64, text: &str) -> Message {
    serde_json::from_value(serde_json::json!({
        "message_id": 77,
        "date": 1_700_000_000,
        "chat": {"id": chat_id, "type": chat_type},
        "from": {"id": from, "is_bot": false, "first_name": "Owner"},
        "text": text
    }))
    .unwrap()
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    /// # Panics
    ///
    /// Panics if an entry path is not under `root`.
    fn walk(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                let _directory: Option<Vec<u8>> = out.insert(format!("{relative}/"), Vec::new());
                walk(root, &path, out);
            } else {
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                let _file: Option<Vec<u8>> = out.insert(relative, bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// # Panics
///
/// Panics if the callback JSON does not match the `CallbackQuery` type.
fn callback(owner: u64, data: &str) -> CallbackQuery {
    serde_json::from_value(serde_json::json!({
        "id": format!("callback-{owner}-{data}"),
        "from": {"id": owner, "is_bot": false, "first_name": "Owner"},
        "chat_instance": "chat-instance",
        "data": data
    }))
    .unwrap()
}

async fn callback_answers(api: &FeatureApi) -> Vec<String> {
    api.snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "answercallbackquery")
        .filter_map(|request| {
            request
                .fields
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn only_owner_in_private_chat_can_queue_improvement() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, "/improve сделай лучше"),
            &cfg,
            "/improve сделай лучше"
        )
        .await
    );
    let inbox = cfg.self_improve_dir.join("inbox");
    let files: Vec<_> = fs::read_dir(&inbox)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 1);
    let value: Value = serde_json::from_slice(&fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(value["requested_by"], cfg.owner_id.0);
    assert_eq!(value["goal"], "сделай лучше");
    assert_eq!(value["id"], "propose-1");
    assert_eq!(value["username"], "");

    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(10, "private", 2, "/improve злое"),
            &cfg,
            "/improve злое"
        )
        .await
    );
    assert_eq!(
        fs::read_dir(&inbox).unwrap().count(),
        1,
        "non-owner is ignored"
    );
    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(-100, "group", cfg.owner_id.0, "/improve злое"),
            &cfg,
            "/improve злое"
        )
        .await
    );
    assert_eq!(
        fs::read_dir(&inbox).unwrap().count(),
        1,
        "groups are ignored"
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn improve_commands_apply_owner_decisions_without_goals() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    for (name, id) in [("plan-1.json", "plan-1"), ("plan-2.json", "plan-2")] {
        write_outbox(
            &cfg.self_improve_dir,
            name,
            json!({
                "id": id, "status": "proposed", "chat_id": 10_i64, "requested_by": cfg.owner_id.0,
                "goal": "x", "created_at": 1_i64,
            }),
        );
    }
    for text in [
        "/improve approve plan-1",
        "/improve reject plan-2",
        "/improve approve ../x",
        "/improve approve the deploy flow",
        "/improve status plan-1",
    ] {
        assert!(
            self_improve::handle_improve(
                &api.bot,
                &message(10, "private", cfg.owner_id.0, text),
                &cfg,
                text
            )
            .await
        );
    }
    assert!(
        cfg.self_improve_dir
            .join("approvals")
            .join("plan-1.json")
            .exists()
    );
    assert!(
        cfg.self_improve_dir
            .join("rejections")
            .join("plan-2.json")
            .exists()
    );
    assert!(
        !cfg.self_improve_dir
            .join("rejections")
            .join("plan-1.json")
            .exists()
    );
    assert!(
        !cfg.self_improve_dir.join("inbox").exists(),
        "commands must not become goals"
    );
    let replies = api
        .snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "sendmessage")
        .filter_map(|request| {
            request
                .fields
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    assert!(
        replies.iter().any(|reply| reply.contains("plan-1")),
        "{replies:?}"
    );
    assert!(
        replies.iter().any(|reply| reply.contains("Не нашёл")),
        "{replies:?}"
    );
    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, "/improve off"),
            &cfg,
            "/improve off"
        )
        .await
    );
    assert!(cfg.self_improve_dir.join("off").exists());
    assert!(
        !cfg.self_improve_dir.join("inbox").exists(),
        "off must not create a goal"
    );
}
#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn improved_goal_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    let text = format!("/improve {}", "x".repeat(2001));
    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, &text),
            &cfg,
            &text
        )
        .await
    );
    assert!(
        !cfg.self_improve_dir.join("inbox").exists()
            || fs::read_dir(cfg.self_improve_dir.join("inbox"))
                .unwrap()
                .count()
                == 0
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn queue_feature_creates_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let id = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: cfg.owner_id,
        proposer: "Owner",
        username: Some("owner_tag"),
        message_id: 77,
        goal: "давай ебанем такую-то фичу",
        refines: None,
    })
    .unwrap();
    let files: Vec<_> = fs::read_dir(cfg.self_improve_dir.join("inbox"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 1);
    let value: Value = serde_json::from_slice(&fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(value["id"], id);
    assert_eq!(id, "propose-owner_tag");
    assert_eq!(value["username"], "owner_tag");
    assert_eq!(value["stage"], "plan");
    assert_eq!(value["requested_by"], cfg.owner_id.0);
    assert_eq!(value["chat_id"], 10_i64);
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn repeat_proposals_from_one_author_get_a_numeric_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let mut ids = Vec::new();
    for goal in ["первая", "вторая", "третья"] {
        ids.push(
            self_improve::queue_feature_refined(self_improve::RefineProposal {
                dir: &cfg.self_improve_dir,
                owner: cfg.owner_id,
                source_chat_id: 10,
                proposed_by: cfg.owner_id,
                proposer: "Owner",
                username: Some("owner_tag"),
                message_id: 77,
                goal,
                refines: None,
            })
            .unwrap(),
        );
    }
    assert_eq!(
        ids,
        [
            "propose-owner_tag",
            "propose-owner_tag-2",
            "propose-owner_tag-3"
        ]
    );
    let files = fs::read_dir(cfg.self_improve_dir.join("inbox"))
        .unwrap()
        .filter_map(Result::ok)
        .count();
    assert_eq!(files, 3, "every proposal keeps its own file");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn proposer_without_a_username_uses_the_numeric_id() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let id = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: UserId(2),
        proposer: "tester",
        username: None,
        message_id: 77,
        goal: "добавь кнопку",
        refines: None,
    })
    .unwrap();
    assert_eq!(id, "propose-2");
    let value: Value = serde_json::from_slice(
        &fs::read(
            cfg.self_improve_dir
                .join("inbox")
                .join(format!("{id}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(value["username"], "");
    assert_eq!(value["proposed_by"], 2_i64);
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn anyone_can_propose_a_feature_but_only_the_owner_decides() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let _queued = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: UserId(2),
        proposer: "tester",
        username: Some("tester_tag"),
        message_id: 77,
        goal: "давай ебанем фичу: добавь кнопку",
        refines: None,
    })
    .unwrap();
    let files: Vec<_> = fs::read_dir(cfg.self_improve_dir.join("inbox"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 1);
    let value: Value = serde_json::from_slice(&fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(value["requested_by"], cfg.owner_id.0);
    assert_eq!(value["proposed_by"], 2_i64);
    assert_eq!(value["chat_id"], cfg.owner_id.0);
    assert_eq!(value["source_chat_id"], 10_i64);

    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "chat_id": cfg.owner_id.0,
            "requested_by": cfg.owner_id.0, "proposed_by": 2_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    assert!(self_improve::handle_callback(&api.bot, &callback(2, "approve:plan-1"), &cfg).await);
    assert!(
        !cfg.self_improve_dir
            .join("approvals")
            .join("plan-1.json")
            .exists(),
        "non-owner must not approve"
    );
    assert_eq!(callback_answers(&api).await, vec!["только владелец решает"]);
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "approve:plan-1"), &cfg)
            .await
    );
    assert!(
        cfg.self_improve_dir
            .join("approvals")
            .join("plan-1.json")
            .exists(),
        "owner approves"
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn owner_inline_buttons_approve_only_the_matching_task() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    for id in ["plan-1", "plan-2"] {
        write_outbox(
            &cfg.self_improve_dir,
            &format!("{id}.json"),
            json!({
                "id": id, "status": "proposed", "chat_id": 10_i64, "goal": "x", "created_at": 1_i64,
            }),
        );
    }
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "approve:plan-1"), &cfg)
            .await
    );
    assert!(
        cfg.self_improve_dir
            .join("approvals")
            .join("plan-1.json")
            .exists()
    );
    assert!(
        !cfg.self_improve_dir
            .join("approvals")
            .join("plan-2.json")
            .exists()
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn approve_asks_the_model_for_the_issue_title() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let llm = mock_server(vec![
        r#"{"choices":[{"message":{"role":"assistant","content":"\"кнопка отмены\"\n"}}]}"#.into(),
    ])
    .await;
    cfg.chat = Some(ChatConfig::new(
        llm.url.clone(),
        "key".into(),
        "model".into(),
        llm.url.clone(),
        SearchProvider::DuckDuckGo,
        None,
    ));
    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        "propose-bob.json",
        json!({
            "id": "propose-bob", "status": "proposed", "chat_id": 10_i64,
            "requested_by": cfg.owner_id.0, "username": "bob",
            "goal": "сделай кнопку отмены в меню заявок", "created_at": 1_i64,
        }),
    );
    assert!(
        self_improve::handle_callback(
            &api.bot,
            &callback(cfg.owner_id.0, "approve:propose-bob"),
            &cfg,
        )
        .await
    );
    let marker: Value = serde_json::from_slice(
        &fs::read(
            cfg.self_improve_dir
                .join("approvals")
                .join("propose-bob.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(marker["title"], "кнопка отмены");
    assert_eq!(marker["id"], "propose-bob");
    let req_body = body_of(&llm.requests.lock().unwrap()[0]);
    assert_eq!(req_body["reasoning_effort"], "none");
    llm.task.abort();
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn inline_trash_rejects_the_proposed_task() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-2.json",
        json!({
            "id": "plan-2", "status": "proposed", "chat_id": 10_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "reject:plan-2"), &cfg)
            .await
    );
    assert!(
        cfg.self_improve_dir
            .join("rejections")
            .join("plan-2.json")
            .exists()
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn double_callback_writes_one_marker_and_answers_already_decided() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-3.json",
        json!({
            "id": "plan-3", "status": "proposed", "chat_id": 10_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "approve:plan-3"), &cfg)
            .await
    );
    let marker = cfg.self_improve_dir.join("approvals").join("plan-3.json");
    let first = fs::read(&marker).unwrap();
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "reject:plan-3"), &cfg)
            .await
    );
    assert_eq!(fs::read(&marker).unwrap(), first, "the first decision wins");
    assert!(
        !cfg.self_improve_dir
            .join("rejections")
            .join("plan-3.json")
            .exists()
    );
    let answers = callback_answers(&api).await;
    assert_eq!(
        answers.last().map(String::as_str),
        Some("решение уже принято"),
        "{answers:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn non_owner_callback_and_expired_task_write_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-4.json",
        json!({
            "id": "plan-4", "status": "planned", "chat_id": 10_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    assert!(self_improve::handle_callback(&api.bot, &callback(2, "approve:plan-4"), &cfg).await);
    assert!(
        self_improve::handle_callback(&api.bot, &callback(cfg.owner_id.0, "approve:missing"), &cfg)
            .await
    );
    assert!(
        !cfg.self_improve_dir
            .join("approvals")
            .join("plan-4.json")
            .exists()
    );
    assert!(
        !cfg.self_improve_dir
            .join("approvals")
            .join("missing.json")
            .exists()
    );
    let answers = callback_answers(&api).await;
    assert_eq!(answers[0], "только владелец решает");
    assert_eq!(answers[1], "задача уже неактуальна");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_returns_only_whitelisted_fields_and_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "plan-1.json",
        json!({
            "id": "plan-1",
            "status": "proposed",
            "requested_by": 1_i64,
            "goal": "г".repeat(3000),
            "summary": "с".repeat(700),
            "spec": "SECRET SPEC",
            "review": "SECRET REVIEW",
            "worktree": "/home/owner/worktree",
            "branch": "secret-branch",
            "base": "deadbeef",
            "log": "/home/owner/log",
            "diff_stat": "1 file changed",
            "tests": "SECRET TESTS",
            "files": (0_i64..30_i64).map(|index| format!("src/{index}.rs")).collect::<Vec<_>>(),
            "issue_url": "https://evil.example/issue",
            "created_at": 1_i64,
        }),
    );
    let value = self_improve::status_snapshot(root, UserId(1), Some("plan-1"));
    let text = value.to_string();
    assert!(text.chars().count() <= 6000, "{}", text.chars().count());
    for secret in [
        "SECRET SPEC",
        "SECRET REVIEW",
        "worktree",
        "secret-branch",
        "deadbeef",
        "diff_stat",
        "SECRET TESTS",
        "evil.example",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    let task = &value["tasks"][0];
    assert!(task["goal"].as_str().unwrap().chars().count() <= 2000);
    assert!(task["summary"].as_str().unwrap().chars().count() <= 500);
    assert!(task["files"].as_array().unwrap().len() <= 20);
    assert!(task["issue_url"].is_null());
    assert_eq!(task["status"], "proposed");
    assert_eq!(task["decision"], "issue");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_filters_owner_and_validates_ids() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "foreign.json",
        json!({
            "id": "foreign", "status": "planned", "requested_by": 2_i64, "chat_id": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    assert_eq!(
        self_improve::status_snapshot(root, UserId(1), Some("foreign"))["error"],
        "не найдено"
    );
    assert_eq!(
        self_improve::status_snapshot(root, UserId(2), Some("foreign"))["tasks"][0]["id"],
        "foreign"
    );

    write_outbox(
        root,
        "mine.json",
        json!({
            "id": "mine", "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    let long = "a".repeat(81);
    for id in ["../x", "/etc/passwd", long.as_str()] {
        let value = self_improve::status_snapshot(root, UserId(1), Some(id));
        assert_eq!(value["error"], "не найдено", "{id}");
        assert_eq!(value["tasks"], json!([]));
    }
    assert_eq!(
        self_improve::status_snapshot(root, UserId(1), Some("mine"))["tasks"][0]["id"],
        "mine"
    );
}

#[cfg(unix)]
#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn status_overview_active_carries_already_decided() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let overview = self_improve::status_overview(root, UserId(1));
    let active = overview["active"].as_array().unwrap();
    assert_eq!(active[0]["already_decided"], "approve");
}

#[cfg(unix)]
#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn priority_orders_queue_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "low.json",
        json!({
            "id": "low", "status": "planned", "requested_by": 1_i64,
            "goal": "low", "created_at": 2_i64, "priority": 0_i64,
        }),
    );
    write_outbox(
        root,
        "high.json",
        json!({
            "id": "high", "status": "planned", "requested_by": 1_i64,
            "goal": "high", "created_at": 1_i64, "priority": 10_i64,
        }),
    );
    let snapshot = self_improve::status_snapshot(root, UserId(1), None);
    let tasks = snapshot["tasks"].as_array().unwrap();
    assert_eq!(tasks[0]["id"], "high");
    assert_eq!(tasks[0]["priority"], 10_i64);
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_overview_reports_failed_and_active_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (id, status, created) in [
        ("deployed", "deployed", 1_i64),
        ("failed", "failed", 2_i64),
        ("rejected", "rejected", 3_i64),
        ("active", "proposed", 4_i64),
    ] {
        write_outbox(
            root,
            &format!("{id}.json"),
            json!({
                "id": id, "status": status, "requested_by": 1_i64,
                "goal": format!("goal {id}"), "created_at": created,
            }),
        );
    }
    let overview = self_improve::status_overview(root, UserId(1));
    assert_eq!(overview["total"], 4_i64);
    assert_eq!(overview["counts"]["deployed"], 1_i64);
    assert_eq!(overview["counts"]["failed"], 1_i64);
    assert_eq!(overview["counts"]["rejected"], 1_i64);
    assert_eq!(overview["counts"]["proposed"], 1_i64);
    let active = overview["active"].as_array().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["id"], "active");
    assert_eq!(active[0]["status"], "proposed");

    write_inbox(
        root,
        "queued.json",
        json!({
            "id": "queued", "requested_by": 1_i64, "goal": "queued goal", "created_at": 5_i64,
        }),
    );
    write_outbox(
        root,
        "legacy-rejected.json",
        json!({
            "id": "legacy-rejected", "status": "rejected", "goal": "old rejected",
            "chat_id": 0_i64, "source_chat_id": 0_i64, "proposed_by": 0_i64, "created_at": 6_i64,
        }),
    );
    let overview_after = self_improve::status_overview(root, UserId(1));
    let active_after = overview_after["active"].as_array().unwrap();
    assert!(
        active_after
            .iter()
            .any(|task| task["id"] == "queued" && task["status"] == "queued")
    );
    assert_eq!(overview_after["counts"]["queued"], 1_i64);
    assert_eq!(overview_after["counts"]["rejected"], 2_i64);
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_for_non_owner_shows_only_own_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "owner.json",
        json!({
            "id": "owner", "status": "deployed", "requested_by": 1_i64,
            "proposed_by": 1_i64, "goal": "owner goal", "created_at": 1_i64,
        }),
    );
    write_outbox(
        root,
        "mine.json",
        json!({
            "id": "mine", "status": "proposed", "requested_by": 1_i64,
            "proposed_by": 2_i64, "goal": "my goal", "created_at": 2_i64,
        }),
    );
    let mine = self_improve::status_snapshot_for(root, UserId(1), UserId(2), None);
    assert_eq!(mine["scope"], "your_requests");
    let tasks = mine["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], "mine");
    assert!(!mine.to_string().contains("owner goal"));

    let owner = self_improve::status_snapshot_for(root, UserId(1), UserId(1), None);
    assert_eq!(owner["tasks"].as_array().unwrap().len(), 2);

    let foreign = self_improve::status_snapshot_for(root, UserId(1), UserId(2), Some("owner"));
    assert_eq!(foreign["error"], "не найдено");
    let own = self_improve::status_snapshot_for(root, UserId(1), UserId(2), Some("mine"));
    assert_eq!(own["tasks"][0]["id"], "mine");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_for_non_owner_without_requests_reports_no_owner_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "owner.json",
        json!({
            "id": "owner", "status": "deployed", "requested_by": 1_i64,
            "proposed_by": 1_i64, "goal": "owner goal", "created_at": 1_i64,
        }),
    );
    let value = self_improve::status_snapshot_for(root, UserId(1), UserId(2), None);
    assert_eq!(value["scope"], "your_requests");
    assert_eq!(value["tasks"], json!([]));
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("очередь владельца недоступна")
    );
    assert!(!value.to_string().contains("owner goal"));
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_covers_queued_planned_proposed_failed_deployed_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let table = [
        ("proposed", json!("issue")),
        ("issue_created", Value::Null),
        ("planned", Value::Null),
        ("deployed", Value::Null),
        ("failed", Value::Null),
        ("rejected", Value::Null),
    ];
    for (index, (status, decision)) in table.into_iter().enumerate() {
        write_outbox(
            root,
            &format!("{status}.json"),
            json!({
                "id": status, "status": status, "requested_by": 1_i64, "goal": "x", "created_at": i64::try_from(index).unwrap_or(i64::MAX) + 1,
            }),
        );
        let value = self_improve::status_snapshot(root, UserId(1), Some(status));
        let task = &value["tasks"][0];
        assert_eq!(task["status"], status);
        assert_eq!(task["decision"], decision, "{status}");
        assert!(task["already_decided"].is_null());
    }
    write_inbox(
        root,
        "queued.json",
        json!({
            "id": "queued", "requested_by": 1_i64, "goal": "x", "created_at": 100_i64,
        }),
    );
    let value = self_improve::status_snapshot(root, UserId(1), Some("queued"));
    let queued = &value["tasks"][0];
    assert_eq!(queued["status"], "queued");
    assert!(queued["decision"].is_null());
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_snapshot_and_confirmation_do_not_mutate_queue() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "planned", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    write_inbox(
        root,
        "plan-2.json",
        json!({
            "id": "plan-2", "requested_by": 1_i64, "goal": "y", "created_at": 2_i64,
        }),
    );
    fs::create_dir_all(root.join("rejections")).unwrap();
    fs::write(root.join("rejections").join("old.json"), b"reject").unwrap();
    let before = tree(root);
    drop(self_improve::status_snapshot(root, UserId(1), None));
    drop(self_improve::status_snapshot(
        root,
        UserId(1),
        Some("plan-1"),
    ));
    drop(self_improve::pending_confirmation(root, UserId(1)));
    assert_eq!(tree(root), before);
}

#[cfg(unix)]
#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn issue_gate_confirmation_clears_after_approval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    let value = self_improve::pending_confirmation(root, UserId(1));
    assert!(value["tasks"][0]["already_decided"].is_null());
    assert_eq!(value["tasks"][0]["decision"], "issue");
    assert_eq!(
        self_improve::newest_pending_decision(&value).map(|pending| pending.gate),
        Some(self_improve::DecisionGate::Issue),
    );

    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let decided_value = self_improve::pending_confirmation(root, UserId(1));
    assert_eq!(decided_value["tasks"][0]["already_decided"], "approve");
    assert!(self_improve::newest_pending_decision(&decided_value).is_none());
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn confirmation_reports_existing_marker_as_already_decided() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    fs::create_dir_all(root.join("approvals")).unwrap();
    fs::write(root.join("approvals").join("plan-1.json"), b"{}").unwrap();
    let value = self_improve::pending_confirmation(root, UserId(1));
    assert_eq!(value["tasks"][0]["already_decided"], "approve");
    assert_eq!(value["tasks"][0]["decision"], "issue");
    assert!(
        self_improve::newest_pending_decision(&value).is_none(),
        "decided tasks get no buttons"
    );

    fs::create_dir_all(root.join("rejections")).unwrap();
    fs::write(root.join("rejections").join("plan-1.json"), b"reject").unwrap();
    let rejected_value = self_improve::pending_confirmation(root, UserId(1));
    assert_eq!(rejected_value["tasks"][0]["already_decided"], "reject");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn propose_feature_refines_links_parent_without_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": cfg.owner_id.0,
            "goal": "сделай кнопку", "spec": "старая спека", "review": "старое ревью", "created_at": 1_i64,
        }),
    );
    let id = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: cfg.owner_id,
        proposer: "Owner",
        username: Some("owner_tag"),
        message_id: 77,
        goal: "добавь кнопку отмены",
        refines: Some("plan-1"),
    })
    .unwrap();
    let value: Value = serde_json::from_slice(
        &fs::read(
            cfg.self_improve_dir
                .join("inbox")
                .join(format!("{id}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(value["parent"], "plan-1");
    assert_eq!(value["feedback"], "добавь кнопку отмены");
    assert_eq!(value["previous_spec"], "старая спека");
    assert_eq!(value["previous_review"], "старое ревью");
    assert!(
        !cfg.self_improve_dir
            .join("rejections")
            .join("plan-1.json")
            .exists()
    );
    assert!(
        !cfg.self_improve_dir
            .join("approvals")
            .join("plan-1.json")
            .exists()
    );
    let overview = self_improve::status_overview(&cfg.self_improve_dir, cfg.owner_id);
    let active = overview["active"].as_array().unwrap();
    assert!(
        !active.iter().any(|task| task["id"] == "plan-1"),
        "superseded parent plan-1 must not remain active in status_overview: {overview}"
    );
    assert!(
        active.iter().any(|task| task["id"] == id),
        "refined child must be active in status_overview: {overview}"
    );
    assert!(
        !self_improve::has_pending_decision(&cfg.self_improve_dir, cfg.owner_id),
        "superseded proposed parent must not count as a pending decision while child is still in inbox"
    );
    write_outbox(
        &cfg.self_improve_dir,
        "rejected-1.json",
        json!({
            "id": "rejected-1", "status": "rejected", "requested_by": cfg.owner_id.0,
            "goal": "интегрировать mcp ленты", "created_at": 2_i64,
        }),
    );
    let recreated = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: cfg.owner_id,
        proposer: "Owner",
        username: Some("owner_tag"),
        message_id: 78,
        goal: "интегрировать mcp ленты и оплату",
        refines: Some("rejected-1"),
    })
    .unwrap();
    assert!(
        cfg.self_improve_dir
            .join("inbox")
            .join(format!("{recreated}.json"))
            .exists()
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn propose_feature_refines_rejects_non_owner_and_invalid_parent() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    write_outbox(
        &cfg.self_improve_dir,
        "plan-1.json",
        json!({
            "id": "plan-1", "status": "proposed", "requested_by": cfg.owner_id.0,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    write_outbox(
        &cfg.self_improve_dir,
        "done.json",
        json!({
            "id": "done", "status": "deployed", "requested_by": cfg.owner_id.0,
            "goal": "x", "created_at": 2_i64,
        }),
    );
    let non_owner = self_improve::queue_feature_refined(self_improve::RefineProposal {
        dir: &cfg.self_improve_dir,
        owner: cfg.owner_id,
        source_chat_id: 10,
        proposed_by: UserId(2),
        proposer: "tester",
        username: Some("tester_tag"),
        message_id: 77,
        goal: "поправь",
        refines: Some("plan-1"),
    });
    assert_eq!(
        non_owner.unwrap_err(),
        "дорабатывать план может только владелец"
    );
    for parent in ["missing", "../x", "done"] {
        let result = self_improve::queue_feature_refined(self_improve::RefineProposal {
            dir: &cfg.self_improve_dir,
            owner: cfg.owner_id,
            source_chat_id: 10,
            proposed_by: cfg.owner_id,
            proposer: "Owner",
            username: Some("owner_tag"),
            message_id: 77,
            goal: "поправь",
            refines: Some(parent),
        });
        assert!(result.is_err(), "{parent}");
    }
    assert!(!cfg.self_improve_dir.join("inbox").exists());
}

const RUNNING_PLAN: &str = "plan-1793269960-1002045081420-214534";
const OTHER_PLAN: &str = "plan-1793269900-1002045081420-214341";

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn displayed_short_ids_resolve_to_the_same_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        &format!("{RUNNING_PLAN}.json"),
        json!({
            "id": RUNNING_PLAN, "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    for token in ["214534", "#214534", "34", RUNNING_PLAN] {
        let value = self_improve::status_snapshot(root, UserId(1), Some(token));
        assert_eq!(value["tasks"][0]["id"], RUNNING_PLAN, "{token}: {value}");
        assert!(value["error"].is_null(), "{token}: {value}");
    }
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn status_command_accepts_the_displayed_short_id() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    write_outbox(
        &cfg.self_improve_dir,
        &format!("{RUNNING_PLAN}.json"),
        json!({
            "id": RUNNING_PLAN, "status": "proposed", "requested_by": cfg.owner_id.0,
            "goal": "делается", "created_at": 1_i64,
        }),
    );
    let text = "/improve status #34";
    assert!(
        self_improve::handle_improve(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, text),
            &cfg,
            text,
        )
        .await
    );
    let replies: Vec<String> = api
        .snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "sendmessage")
        .filter_map(|request| {
            request
                .fields
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains(RUNNING_PLAN), "{replies:?}");
    assert!(replies[0].contains("proposed"), "{replies:?}");
    assert!(!replies[0].contains("не найдена"), "{replies:?}");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn exact_displayed_id_wins_over_a_longer_partial_match() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let longer = "plan-1793269900-1002045081420-1214534";
    write_outbox(
        root,
        &format!("{RUNNING_PLAN}.json"),
        json!({
            "id": RUNNING_PLAN, "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    write_outbox(
        root,
        &format!("{longer}.json"),
        json!({
            "id": longer, "status": "planned", "requested_by": 1_i64, "goal": "y", "created_at": 2_i64,
        }),
    );
    let value = self_improve::status_snapshot(root, UserId(1), Some("214534"));
    assert_eq!(value["tasks"][0]["id"], RUNNING_PLAN, "{value}");
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn ambiguous_partial_id_is_reported_instead_of_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        &format!("{RUNNING_PLAN}.json"),
        json!({
            "id": RUNNING_PLAN, "status": "proposed", "requested_by": 1_i64, "goal": "x", "created_at": 1_i64,
        }),
    );
    write_outbox(
        root,
        &format!("{OTHER_PLAN}.json"),
        json!({
            "id": OTHER_PLAN, "status": "planned", "requested_by": 1_i64, "goal": "y", "created_at": 2_i64,
        }),
    );
    let value = self_improve::status_snapshot(root, UserId(1), Some("214"));
    assert!(value["tasks"].as_array().unwrap().is_empty(), "{value}");
    let error = value["error"].as_str().unwrap();
    assert!(error.contains("неоднозначно"), "{error}");
    assert!(
        error.contains("#214534") && error.contains("#214341"),
        "{error}"
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn partial_id_lookup_never_leaks_the_owner_queue() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (id, created) in [(RUNNING_PLAN, 1_i64), (OTHER_PLAN, 2_i64)] {
        write_outbox(
            root,
            &format!("{id}.json"),
            json!({
                "id": id, "status": "proposed", "requested_by": 1_i64,
                "proposed_by": 1_i64, "goal": "owner goal", "created_at": created,
            }),
        );
    }
    let value = self_improve::status_snapshot_for(root, UserId(1), UserId(2), Some("214"));
    assert_eq!(value["error"], "не найдено", "{value}");
    assert_eq!(value["scope"], "your_requests");
    assert!(!value.to_string().contains("owner goal"));
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn every_listed_queue_task_is_found_by_its_displayed_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        &format!("{RUNNING_PLAN}.json"),
        json!({
            "id": RUNNING_PLAN, "status": "proposed", "requested_by": 1_i64, "goal": "делается", "created_at": 2_i64,
        }),
    );
    write_inbox(
        root,
        "plan-1793269800-1002045081420-214541.json",
        json!({
            "id": "plan-1793269800-1002045081420-214541", "requested_by": 1_i64,
            "goal": "в очереди", "created_at": 1_i64,
        }),
    );
    let overview = self_improve::status_overview(root, UserId(1));
    let active = overview["active"].as_array().unwrap();
    assert_eq!(active.len(), 2, "{overview}");
    for task in active {
        let full = task["id"].as_str().unwrap();
        let shown = self_improve::short_task_id(full);
        let value = self_improve::status_snapshot(root, UserId(1), Some(shown));
        assert_eq!(value["tasks"][0]["id"], full, "{shown}: {value}");
    }
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn cancel_command_removes_every_listed_task_in_one_reply() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    let planned_a = "plan-1793269960-1002045081420-214937";
    let planned_b = "plan-1793269940-1002045081420-214786";
    let queued = "plan-1793269920-1002045081420-214534";
    let running = "plan-1793269900-1002045081420-214541";
    for (id, created) in [(planned_a, 1_i64), (planned_b, 2_i64)] {
        write_outbox(
            &cfg.self_improve_dir,
            &format!("{id}.json"),
            json!({
                "id": id, "status": "proposed", "requested_by": cfg.owner_id.0,
                "goal": "x", "created_at": created,
            }),
        );
    }
    write_outbox(
        &cfg.self_improve_dir,
        &format!("{running}.json"),
        json!({
            "id": running, "status": "issue_created", "requested_by": cfg.owner_id.0,
            "goal": "y", "created_at": 3_i64,
        }),
    );
    write_inbox(
        &cfg.self_improve_dir,
        &format!("{queued}.json"),
        json!({
            "id": queued, "requested_by": cfg.owner_id.0, "goal": "z", "created_at": 4_i64,
        }),
    );
    let text = "отмени #214937 #214786 #214534 #214541";
    assert!(
        self_improve::handle_owner_text(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, text),
            &cfg,
            text,
        )
        .await
    );
    for id in [planned_a, planned_b] {
        assert!(
            cfg.self_improve_dir
                .join("rejections")
                .join(format!("{id}.json"))
                .exists(),
            "{id}"
        );
    }
    assert!(
        !cfg.self_improve_dir
            .join("inbox")
            .join(format!("{queued}.json"))
            .exists()
    );
    assert!(
        cfg.self_improve_dir
            .join("outbox")
            .join(format!("{running}.json"))
            .exists(),
        "running task must survive"
    );
    let replies: Vec<String> = api
        .snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "sendmessage")
        .filter_map(|request| {
            request
                .fields
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("Отменил 3"), "{replies:?}");
    for shown in ["#214937", "#214786", "#214534"] {
        assert!(replies[0].contains(shown), "{shown}: {replies:?}");
    }
    assert!(
        replies[0].contains("#214541 — уже выполняется"),
        "{replies:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
async fn cancel_command_reports_unknown_ids_without_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fake_settings(dir.path(), "#!/bin/sh\n").await;
    let api = FeatureApi::new().await;
    let planned = "plan-1793269960-1002045081420-214937";
    write_outbox(
        &cfg.self_improve_dir,
        &format!("{planned}.json"),
        json!({
            "id": planned, "status": "proposed", "requested_by": cfg.owner_id.0,
            "goal": "x", "created_at": 1_i64,
        }),
    );
    let text = "отмени #111111 #214937";
    assert!(
        self_improve::handle_owner_text(
            &api.bot,
            &message(10, "private", cfg.owner_id.0, text),
            &cfg,
            text,
        )
        .await
    );
    assert!(
        cfg.self_improve_dir
            .join("rejections")
            .join(format!("{planned}.json"))
            .exists()
    );
    let replies: Vec<String> = api
        .snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "sendmessage")
        .filter_map(|request| {
            request
                .fields
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("Не нашёл: #111111"), "{replies:?}");
    assert!(replies[0].contains("Отменил 1: #214937"), "{replies:?}");

    let non_owner_text = "отмени #214937";
    assert!(
        !self_improve::handle_owner_text(
            &api.bot,
            &message(10, "private", 2, non_owner_text),
            &cfg,
            non_owner_text,
        )
        .await,
        "only the owner cancels"
    );
    let non_owner_replies = api
        .snapshot()
        .await
        .into_iter()
        .filter(|request| request.method == "sendmessage")
        .count();
    assert_eq!(non_owner_replies, 1, "a non-owner cancel sends nothing");
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn planned_notification_names_the_proposer_and_links_the_issue() {
    let value = json!({
        "id": "plan-1",
        "status": "issue_created",
        "goal": "добавь кнопку",
        "issue_url": "https://github.com/labi-le/maksut/issues/1",
        "requested_by": 1_i64,
        "proposed_by": 2_i64,
        "proposed_by_name": "bob",
    });
    let text = self_improve::notification_text(&value).unwrap();
    assert!(text.contains("предложил: bob"));
    assert!(text.contains("issue создана"));
    assert!(text.contains("https://github.com/labi-le/maksut/issues/1"));
    assert!(self_improve::notification_markup(&value).is_none());
    let multiline = json!({
        "id": "propose-crudoshlepa-29",
        "status": "issue_created",
        "goal": "первая строка заголовка\nвторая строка с длинным ТЗ\nтретья строка",
        "issue_url": "https://github.com/labi-le/maksut/issues/123",
        "requested_by": 1_i64,
        "proposed_by": 1_i64,
    });
    let compact = self_improve::notification_text(&multiline).unwrap();
    assert!(
        compact.contains("цель: первая строка заголовка…")
            && !compact.contains("вторая строка с длинным ТЗ"),
        "issue_created notification must summarize multi-line goal to first line: {compact}"
    );
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn researched_notification_includes_research_text_and_plan_buttons() {
    let value = json!({
        "id": "plan-0",
        "status": "proposed",
        "goal": "добавь голосование",
        "requested_by": 1_i64,
        "proposed_by": 2_i64,
        "proposed_by_name": "bob",
    });
    let text = self_improve::notification_text(&value).unwrap();
    assert!(text.contains("хотелка #plan-0"));
    assert!(text.contains("предложил: bob"));
    assert!(text.contains("создаём issue или в помойку?"));
    assert!(!text.contains("[обрезано]"));
    let markup = self_improve::notification_markup(&value).unwrap();
    let labels = serde_json::to_string(&markup).unwrap();
    assert!(labels.contains("В issue"));
    assert!(labels.contains("В помойку"));
    assert!(labels.contains("approve:plan-0"));
    assert!(labels.contains("reject:plan-0"));

    let oversized = json!({
        "id": "plan-emoji",
        "status": "proposed",
        "goal": "🔥".repeat(2000),
        "requested_by": 1_i64,
        "proposed_by": 2_i64,
        "proposed_by_name": "bob",
    });
    let capped = self_improve::notification_text(&oversized).unwrap();
    assert!(
        capped.encode_utf16().count() < 3900,
        "notification must fit one Telegram message in UTF-16: {}",
        capped.encode_utf16().count()
    );
    assert!(capped.contains("[обрезано]"));
    assert_eq!(split_message(&capped).len(), 1);
    assert!(self_improve::notification_markup(&oversized).is_some());
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn proposed_notification_has_deploy_buttons() {
    let value = json!({
        "id": "plan-2",
        "status": "proposed",
        "goal": "добавь кнопку",
        "requested_by": 1_i64,
    });
    let markup = self_improve::notification_markup(&value).unwrap();
    let labels = serde_json::to_string(&markup).unwrap();
    assert!(labels.contains("В issue"));
    assert!(labels.contains("В помойку"));
    assert!(labels.contains("approve:plan-2"));
    assert!(labels.contains("reject:plan-2"));
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn notification_ignores_non_terminal_states() {
    for status in ["queued", "unknown"] {
        let value = json!({"id": "plan-1", "status": status});
        assert!(self_improve::notification_text(&value).is_none());
        assert!(self_improve::notification_markup(&value).is_none());
    }
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn owner_command_collects_every_id() {
    let command = self_improve::parse_owner_command("отмени #214937 #214786 214779").unwrap();
    assert_eq!(command.action, self_improve::OwnerAction::Cancel);
    assert_eq!(command.targets, vec!["214937", "214786", "214779"]);

    let priority = self_improve::parse_owner_command("приоритет #plan-3 7").unwrap();
    assert_eq!(priority.action, self_improve::OwnerAction::PrioritySet(7));
    assert_eq!(priority.targets, vec!["plan-3"]);

    let approve = self_improve::parse_owner_command("одобри #plan-5.").unwrap();
    assert_eq!(approve.targets, vec!["plan-5"]);
    assert!(self_improve::parse_owner_command("отмени").is_none());
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn owner_command_keeps_the_typed_case_but_matches_ignoring_it() {
    use crate::improve_commands::{TaskIdMatch, lookup_in_tasks};

    let full_id = "plan-1793567438-1002045081420-214537";
    let typed = "PLAN-1793567438-1002045081420-214537";
    let command = self_improve::parse_owner_command(&format!("одобри #{typed}")).unwrap();
    assert_eq!(command.targets, vec![typed]);

    let tasks = vec![(
        0_i64,
        full_id.to_owned(),
        json!({"status": "proposed"}),
        false,
    )];
    match lookup_in_tasks(&tasks, typed, &|_| true) {
        TaskIdMatch::Found(id) => assert_eq!(id, full_id),
        TaskIdMatch::Ambiguous(ids) => panic!("ambiguous: {ids:?}"),
        TaskIdMatch::Missing => panic!("uppercase id must still select the task"),
    }
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn decision_markup_rejects_ids_that_cannot_fit() {
    let issue = |id: String| self_improve::PendingDecision {
        id,
        gate: self_improve::DecisionGate::Issue,
    };
    assert!(self_improve::decision_markup(&issue("a".repeat(80))).is_none());
    assert!(self_improve::decision_markup(&issue("bad/id".into())).is_none());
    assert!(self_improve::decision_markup(&issue("plan-1".into())).is_some());
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn short_id_extracts_tail_segment() {
    use crate::self_improve::short_task_id;

    assert_eq!(short_task_id("plan-1-2-214937"), "214937");
    assert_eq!(short_task_id("plan-1-2-999"), "plan-1-2-999");
    assert_eq!(short_task_id("42-77"), "42-77");
    assert_eq!(short_task_id("plan-1"), "plan-1");
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn parse_owner_command_handles_all_russian_and_slash_variants() {
    use crate::self_improve::OwnerAction;

    /// # Panics
    ///
    /// Panics when `parse_owner_command` returns `None`.
    fn command(text: &str) -> self_improve::OwnerCommand {
        self_improve::parse_owner_command(text).unwrap()
    }

    let addressed = command("максут одобри: #plan-7");
    assert_eq!(addressed.action, OwnerAction::Approve);
    assert_eq!(addressed.targets, vec!["plan-7"]);

    let punctured = command("Максутка, отклони #plan-8!");
    assert_eq!(punctured.action, OwnerAction::Reject);
    assert_eq!(punctured.targets, vec!["plan-8"]);

    let top = command("подними #plan-9");
    assert_eq!(top.action, OwnerAction::PriorityTop);
    let bottom = command("опусти #plan-9");
    assert_eq!(bottom.action, OwnerAction::PriorityBottom);

    let clamped = command("приоритет #plan-9 5000");
    assert_eq!(clamped.action, OwnerAction::PrioritySet(1000));
    assert_eq!(clamped.targets, vec!["plan-9"]);

    let bare = command("приоритет #plan-9");
    assert_eq!(bare.action, OwnerAction::PrioritySet(0));
    assert_eq!(bare.targets, vec!["plan-9"]);

    assert!(self_improve::parse_owner_command("/improve").is_none());
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn redact_secret_masks_tokens_and_env_secrets() {
    use crate::self_improve::redact_secret;

    let text = "ключ abc123 и запасной";
    assert_eq!(redact_secret(text, "abc123"), "ключ [redacted] и запасной");
    assert_eq!(redact_secret(text, ""), text);
    assert_eq!(redact_secret("a-b-c", "-"), "a[redacted]b[redacted]c");
}

#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn bound_result_truncates_oversized_fields_under_cap() {
    use crate::improve_views::bound_result;

    let tasks: Vec<Value> = (0_i64..30_i64)
        .map(|index| {
            json!({
                "id": format!("plan-{index}"),
                "status": "planned",
                "goal": "ц".repeat(2000),
                "summary": "с".repeat(500),
                "files": ["src/a.rs", "src/b.rs"],
                "issue_url": "https://github.com/labi-le/maksut/issues/1",
                "decision": "plan",
                "already_decided": null,
            })
        })
        .collect();
    let result = bound_result(json!({"data_note": "данные", "tasks": tasks}));
    let serialized = result.to_string();
    assert!(serialized.chars().count() <= 6000, "{serialized}");
    let kept = result["tasks"].as_array().unwrap();
    assert!(!kept.is_empty(), "at least one gate stays visible");
    for task in kept {
        assert!(task["goal"].as_str().unwrap().chars().count() <= 500);
        assert!(task["summary"].as_str().unwrap().chars().count() <= 200);
    }
}

#[cfg(unix)]
#[test]
/// # Panics
///
/// Panics when an assertion or fixture unwrap in the test body fails.
fn status_snapshot_for_hides_other_users_tasks_from_non_owner() {
    let owner = UserId(1);
    let viewer = UserId(2);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_outbox(
        root,
        "owner.json",
        json!({
            "id": "owner", "status": "planned", "requested_by": 1_i64,
            "goal": "закрытая цель владельца", "created_at": 1_i64,
        }),
    );
    let value = self_improve::status_snapshot_for(root, owner, viewer, Some("owner"));
    assert_eq!(value["tasks"], json!([]), "{value}");
    assert_eq!(value["error"], json!("не найдено"), "{value}");
    assert!(!value.to_string().contains("закрытая цель"), "{value}");
}
/// A queued chat-audit task carries the auto-issue contract and skips Telegram.
///
/// # Panics
///
/// Panics when the queue fixture or an assertion fails.
#[test]
fn chat_audit_task_is_queued_with_auto_issue_contract() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("inbox")).unwrap();
    fs::create_dir_all(dir.path().join("outbox")).unwrap();
    let artifacts = vec!["message_id=227540".to_owned()];
    let id = queue_chat_audit(&ChatAuditTask {
        dir: dir.path(),
        owner: UserId(42),
        source_chat_id: -100,
        fingerprint: "0123456789abcdef",
        severity: "p1",
        title: "chat: пустые ответы",
        symptom: "бот молчит",
        body: "## Что происходит\n\nбот молчит\n",
        artifacts: &artifacts,
        day: "2026-12-09",
    })
    .unwrap();
    assert!(id.starts_with("audit-0123456789abcdef-"), "{id}");
    assert!(id.ends_with("-20261209"), "{id}");
    let value = read_json(&dir.path().join("inbox").join(format!("{id}.json"))).unwrap();
    assert_eq!(value["id"].as_str(), Some(id.as_str()));
    assert_eq!(value["chat_id"], 0_i64);
    assert_eq!(value["source"], "chat_audit");
    assert_eq!(value["auto_issue"], true);
    assert_eq!(value["fingerprint"], "0123456789abcdef");
    assert_eq!(value["severity"], "p1");
    assert_eq!(value["artifacts"][0], "message_id=227540");
    assert!(
        value["goal"]
            .as_str()
            .unwrap()
            .starts_with("[p1] chat: пустые ответы")
    );
    assert!(queued_fingerprint(dir.path(), "0123456789abcdef"));
    assert!(!queued_fingerprint(dir.path(), "ffffffffffffffff"));

    let invalid = queue_chat_audit(&ChatAuditTask {
        dir: dir.path(),
        owner: UserId(42),
        source_chat_id: -100,
        fingerprint: "XYZ",
        severity: "p1",
        title: "chat: bad",
        symptom: "x",
        body: "x",
        artifacts: &[],
        day: "2026-12-09",
    });
    let error = invalid.unwrap_err();
    assert!(error.to_string().contains("invalid"));
}

/// `chat_id = 0` keeps audit issues out of the Telegram notifier.
///
/// # Panics
///
/// Panics when the outbox fixture does not round-trip.
#[test]
fn chat_audit_task_stays_out_of_telegram_updates() {
    let dir = tempfile::tempdir().unwrap();
    write_outbox(
        dir.path(),
        "audit-0123456789abcdef-20261204",
        json!({
            "id": "audit-0123456789abcdef-20261204",
            "chat_id": 0_i64,
            "status": "issue_created",
            "goal": "g"
        }),
    );
    write_outbox(
        dir.path(),
        "propose-bob",
        json!({
            "id": "propose-bob",
            "chat_id": 7_i64,
            "status": "proposed",
            "goal": "g"
        }),
    );
    assert_eq!(notifiable_ids(dir.path()), vec!["propose-bob".to_owned()]);
}
/// A raised `improve.goal_max_chars` cannot produce a goal the orchestrator drops.
///
/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn audit_goal_limit_never_exceeds_orchestrator() {
    assert_eq!(goal_limit(20_000), 2000);
    assert_eq!(goal_limit(100), 100);
}
