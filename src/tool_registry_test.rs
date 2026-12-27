use crate::test_support::*;
use crate::*;

fn probe(visibility: ToolVisibility) -> ToolSpec {
    ToolSpec {
        name: "visibility_probe",
        description: "test-only",
        parameters: empty_parameters,
        visibility,
        kind: ToolKind::WebSearch,
    }
}

fn payload_names(payload: Option<Value>) -> Vec<String> {
    payload
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|tool| {
            tool.pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// # Panics
///
/// Panics when a payload or visibility expectation drifts.
#[test]
fn builtin_visibility_matches_current_roles() {
    let registry = ToolRegistry::builtin();
    assert_default_payload_lists(&registry);
    for name in [
        "web_search",
        "research",
        "read_url",
        "propose_feature",
        "feature_status",
        "inspect_code",
        "github_issue",
        "github_search",
        "chat_profile",
        "usage_stats",
        "find_stickers",
        "send_sticker",
        "chat_search",
        "select_reply_target",
        "send_chat_media",
        "transcribe_image",
        "python",
    ] {
        assert!(
            registry.find(name, ToolMode::default()).is_some(),
            "{name} must be visible to non-owners"
        );
        assert!(
            registry
                .find(
                    name,
                    ToolMode {
                        owner: true,
                        ..ToolMode::default()
                    }
                )
                .is_some(),
            "{name} must be visible to the owner"
        );
    }
    for name in [
        "feature_confirmation",
        "read_logs",
        "github_comment",
        "remember_self",
        "chat_index",
        "chat_settings",
        "inline_access",
        "preview_scheduled_task",
        "create_scheduled_task",
        "list_scheduled_tasks",
        "update_scheduled_task",
        "delete_scheduled_task",
    ] {
        assert!(
            registry.find(name, ToolMode::default()).is_none(),
            "{name} must be hidden from non-owners"
        );
        assert!(
            registry
                .find(
                    name,
                    ToolMode {
                        owner: true,
                        ..ToolMode::default()
                    }
                )
                .is_some(),
            "{name} must be visible to the owner"
        );
    }
    assert!(
        registry
            .find(
                "unknown_tool",
                ToolMode {
                    owner: true,
                    ..ToolMode::default()
                }
            )
            .is_none()
    );
    assert!(registry.find("unknown_tool", ToolMode::default()).is_none());
}

/// Wire names the owner sees by default.
fn owner_names() -> Vec<String> {
    vec![
        "web_search".to_owned(),
        "research".to_owned(),
        "research_status".to_owned(),
        "research_cancel".to_owned(),
        "read_url".to_owned(),
        "propose_feature".to_owned(),
        "feature_status".to_owned(),
        "feature_confirmation".to_owned(),
        "inspect_code".to_owned(),
        "read_logs".to_owned(),
        "github_issue".to_owned(),
        "github_search".to_owned(),
        "github_comment".to_owned(),
        "remember_self".to_owned(),
        "list_self_memory".to_owned(),
        "chat_profile".to_owned(),
        "usage_stats".to_owned(),
        "find_stickers".to_owned(),
        "send_sticker".to_owned(),
        "chat_search".to_owned(),
        "select_reply_target".to_owned(),
        "send_chat_media".to_owned(),
        "transcribe_image".to_owned(),
        "chat_index".to_owned(),
        "chat_settings".to_owned(),
        "inline_access".to_owned(),
        "preview_scheduled_task".to_owned(),
        "create_scheduled_task".to_owned(),
        "list_scheduled_tasks".to_owned(),
        "update_scheduled_task".to_owned(),
        "delete_scheduled_task".to_owned(),
    ]
}

/// # Panics
///
/// Panics when a payload list drifts.
fn assert_default_payload_lists(registry: &ToolRegistry) {
    assert_eq!(
        payload_names(registry.payload(false)),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "research_cancel".to_owned(),
            "read_url".to_owned(),
            "propose_feature".to_owned(),
            "feature_status".to_owned(),
            "inspect_code".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "find_stickers".to_owned(),
            "send_sticker".to_owned(),
            "chat_search".to_owned(),
            "select_reply_target".to_owned(),
            "send_chat_media".to_owned(),
            "transcribe_image".to_owned(),
        ],
    );
    assert_eq!(payload_names(registry.payload(true)), owner_names());
    assert_eq!(
        payload_names(registry.payload_for(false, false)),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "research_cancel".to_owned(),
            "read_url".to_owned(),
            "propose_feature".to_owned(),
            "inspect_code".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "find_stickers".to_owned(),
            "send_sticker".to_owned(),
            "chat_search".to_owned(),
            "select_reply_target".to_owned(),
            "send_chat_media".to_owned(),
            "transcribe_image".to_owned(),
        ],
    );
    assert_eq!(
        payload_names(registry.payload_for(true, false)),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "research_cancel".to_owned(),
            "read_url".to_owned(),
            "propose_feature".to_owned(),
            "inspect_code".to_owned(),
            "read_logs".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "github_comment".to_owned(),
            "remember_self".to_owned(),
            "list_self_memory".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "find_stickers".to_owned(),
            "send_sticker".to_owned(),
            "chat_search".to_owned(),
            "select_reply_target".to_owned(),
            "send_chat_media".to_owned(),
            "transcribe_image".to_owned(),
            "chat_index".to_owned(),
            "chat_settings".to_owned(),
            "inline_access".to_owned(),
            "preview_scheduled_task".to_owned(),
            "create_scheduled_task".to_owned(),
            "list_scheduled_tasks".to_owned(),
            "update_scheduled_task".to_owned(),
            "delete_scheduled_task".to_owned(),
        ],
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn research_mode_hides_side_effect_tools() {
    let registry = ToolRegistry::builtin();
    assert_eq!(
        payload_names(registry.payload_for_mode(ToolMode {
            owner: true,
            feature_tools: true,
            research_mode: true,
            ..ToolMode::default()
        })),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "read_url".to_owned(),
            "inspect_code".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "chat_search".to_owned(),
            "transcribe_image".to_owned(),
            "list_scheduled_tasks".to_owned(),
        ],
    );
    assert_eq!(
        payload_names(registry.payload_for_mode(ToolMode {
            owner: true,
            feature_tools: true,
            research_mode: true,
            allow_sticker: true,
            ..ToolMode::default()
        })),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "read_url".to_owned(),
            "inspect_code".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "find_stickers".to_owned(),
            "send_sticker".to_owned(),
            "chat_search".to_owned(),
            "transcribe_image".to_owned(),
            "list_scheduled_tasks".to_owned(),
        ],
    );
    assert_eq!(
        payload_names(registry.payload_for_mode(ToolMode {
            owner: true,
            feature_tools: true,
            research_mode: true,
            allow_feature: true,
            ..ToolMode::default()
        })),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "read_url".to_owned(),
            "propose_feature".to_owned(),
            "inspect_code".to_owned(),
            "github_issue".to_owned(),
            "github_search".to_owned(),
            "chat_profile".to_owned(),
            "usage_stats".to_owned(),
            "chat_search".to_owned(),
            "transcribe_image".to_owned(),
            "list_scheduled_tasks".to_owned(),
        ],
    );
}

/// # Panics
///
/// Panics when the list schema accepts arguments or loses its object shape.
#[test]
fn list_scheduled_tasks_schema_takes_no_arguments() {
    let registry = ToolRegistry::builtin();
    let spec = registry
        .find(
            "list_scheduled_tasks",
            ToolMode {
                owner: true,
                ..ToolMode::default()
            },
        )
        .expect("list_scheduled_tasks must exist");
    let parameters = (spec.parameters)();
    assert_eq!(parameters["type"], "object");
    assert_eq!(parameters["additionalProperties"], false);
    assert!(
        parameters["properties"]
            .as_object()
            .expect("properties object")
            .is_empty()
    );
    assert!(parameters.get("required").is_none());
}

fn expected_builtin_tools() -> [(ToolKind, &'static str, ToolVisibility); 32] {
    use ToolVisibility::{All, Owner};
    [
        (ToolKind::WebSearch, "web_search", All),
        (ToolKind::Research, "research", All),
        (ToolKind::ResearchStatus, "research_status", All),
        (ToolKind::ResearchCancel, "research_cancel", All),
        (ToolKind::ReadUrl, "read_url", All),
        (ToolKind::ProposeFeature, "propose_feature", All),
        (ToolKind::FeatureStatus, "feature_status", All),
        (ToolKind::FeatureConfirmation, "feature_confirmation", Owner),
        (ToolKind::InspectCode, "inspect_code", All),
        (ToolKind::ReadLogs, "read_logs", Owner),
        (ToolKind::GithubIssue, "github_issue", All),
        (ToolKind::GithubSearch, "github_search", All),
        (ToolKind::GithubComment, "github_comment", Owner),
        (ToolKind::RememberSelf, "remember_self", Owner),
        (ToolKind::ListSelfMemory, "list_self_memory", Owner),
        (ToolKind::ChatProfile, "chat_profile", All),
        (ToolKind::UsageStats, "usage_stats", All),
        (ToolKind::FindStickers, "find_stickers", All),
        (ToolKind::SendSticker, "send_sticker", All),
        (ToolKind::ChatSearch, "chat_search", All),
        (ToolKind::SelectReplyTarget, "select_reply_target", All),
        (ToolKind::SendChatMedia, "send_chat_media", All),
        (ToolKind::TranscribeImage, "transcribe_image", All),
        (ToolKind::ChatIndex, "chat_index", Owner),
        (ToolKind::ChatSettings, "chat_settings", Owner),
        (ToolKind::InlineAccess, "inline_access", Owner),
        (ToolKind::Python, "python", All),
        (
            ToolKind::PreviewScheduledTask,
            "preview_scheduled_task",
            Owner,
        ),
        (
            ToolKind::CreateScheduledTask,
            "create_scheduled_task",
            Owner,
        ),
        (ToolKind::ListScheduledTasks, "list_scheduled_tasks", Owner),
        (
            ToolKind::UpdateScheduledTask,
            "update_scheduled_task",
            Owner,
        ),
        (
            ToolKind::DeleteScheduledTask,
            "delete_scheduled_task",
            Owner,
        ),
    ]
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn builtin_names_match_their_kinds_and_visibility() {
    let registry = ToolRegistry::builtin();
    let expected = expected_builtin_tools();
    let specs: Vec<_> = registry
        .visible_in_mode(ToolMode {
            owner: true,
            ..ToolMode::default()
        })
        .collect();
    assert_eq!(specs.len(), expected.len());
    for (spec, (kind, name, visibility)) in specs.iter().zip(expected) {
        assert_eq!(spec.kind, kind);
        assert_eq!(spec.name, name);
        assert_eq!(spec.visibility, visibility);
        for owner in [false, true] {
            assert_eq!(
                registry
                    .find(
                        spec.name,
                        ToolMode {
                            owner,
                            ..ToolMode::default()
                        }
                    )
                    .is_some(),
                visibility.allows(owner),
                "lookup and visibility predicate disagree for {}",
                spec.name,
            );
        }
    }
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn public_tool_is_visible_to_owner_and_non_owner() {
    let registry = ToolRegistry::builtin().with(probe(ToolVisibility::All));
    for owner in [false, true] {
        assert!(
            registry
                .find(
                    "visibility_probe",
                    ToolMode {
                        owner,
                        ..ToolMode::default()
                    }
                )
                .is_some()
        );
        assert!(
            payload_names(registry.payload(owner))
                .iter()
                .any(|name| name == "visibility_probe")
        );
    }
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn owner_only_probe_is_hidden_from_non_owner() {
    let registry = ToolRegistry::builtin().with(probe(ToolVisibility::Owner));
    assert!(
        registry
            .find("visibility_probe", ToolMode::default())
            .is_none()
    );
    assert!(
        !payload_names(registry.payload(false))
            .iter()
            .any(|name| name == "visibility_probe")
    );
    assert!(
        registry
            .find(
                "visibility_probe",
                ToolMode {
                    owner: true,
                    ..ToolMode::default()
                }
            )
            .is_some()
    );
    assert!(
        payload_names(registry.payload(true))
            .iter()
            .any(|name| name == "visibility_probe")
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn empty_registry_omits_tools_payload() {
    let registry = ToolRegistry::default();
    assert!(registry.payload(false).is_none());
    assert!(registry.payload(true).is_none());
    assert_eq!(
        registry.names_in_mode(ToolMode {
            owner: false,
            python: true,
            ..ToolMode::default()
        }),
        Vec::<&'static str>::new()
    );
    assert_eq!(
        registry.names_in_mode(ToolMode {
            owner: true,
            python: true,
            ..ToolMode::default()
        }),
        Vec::<&'static str>::new()
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn duplicate_tool_name_replaces_previous_spec() {
    let registry = ToolRegistry::builtin()
        .with(probe(ToolVisibility::All))
        .with(probe(ToolVisibility::Owner));
    assert_eq!(
        payload_names(registry.payload(true))
            .iter()
            .filter(|name| *name == "visibility_probe")
            .count(),
        1,
    );
    assert!(
        !payload_names(registry.payload(false))
            .iter()
            .any(|name| name == "visibility_probe")
    );
}

const OWNER_SCHEDULED_TOOL_NAMES: &[&str] = &[
    "web_search",
    "research",
    "research_status",
    "research_cancel",
    "read_url",
    "propose_feature",
    "feature_status",
    "feature_confirmation",
    "inspect_code",
    "read_logs",
    "github_issue",
    "github_search",
    "github_comment",
    "remember_self",
    "list_self_memory",
    "chat_profile",
    "usage_stats",
    "find_stickers",
    "send_sticker",
    "chat_search",
    "send_chat_media",
    "transcribe_image",
    "chat_index",
    "chat_settings",
    "inline_access",
    "python",
    "preview_scheduled_task",
    "create_scheduled_task",
    "list_scheduled_tasks",
];

const NON_OWNER_SCHEDULED_TOOL_NAMES: &[&str] = &[
    "web_search",
    "research",
    "research_status",
    "research_cancel",
    "read_url",
    "propose_feature",
    "feature_status",
    "inspect_code",
    "github_issue",
    "github_search",
    "chat_profile",
    "usage_stats",
    "find_stickers",
    "send_sticker",
    "chat_search",
    "send_chat_media",
    "transcribe_image",
    "python",
];

fn owned_names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// # Panics
///
/// Panics when scheduled turns lose existing tools or leak interactive task mutations.
#[test]
fn scheduled_run_keeps_existing_tool_access_without_task_mutations() {
    let registry = ToolRegistry::builtin();
    let owner_mode = ToolMode {
        owner: true,
        feature_tools: true,
        scheduled_run: true,
        python: true,
        ..ToolMode::default()
    };
    assert_eq!(
        payload_names(registry.payload_for_mode(owner_mode)),
        owned_names(OWNER_SCHEDULED_TOOL_NAMES),
    );
    for visible in [
        "web_search",
        "research",
        "read_url",
        "inspect_code",
        "send_sticker",
        "python",
        "preview_scheduled_task",
        "create_scheduled_task",
        "list_scheduled_tasks",
    ] {
        assert!(
            registry.find(visible, owner_mode).is_some(),
            "{visible} must be visible in an owner scheduled run"
        );
    }
    for hidden in ["update_scheduled_task", "delete_scheduled_task"] {
        assert!(
            registry.find(hidden, owner_mode).is_none(),
            "{hidden} must stay hidden in an owner scheduled run"
        );
        assert!(
            !registry.names_in_mode(owner_mode).contains(&hidden),
            "{hidden} must not be listed in an owner scheduled run"
        );
    }
    let non_owner_mode = ToolMode {
        owner: false,
        feature_tools: true,
        scheduled_run: true,
        python: true,
        ..ToolMode::default()
    };
    assert_eq!(
        payload_names(registry.payload_for_mode(non_owner_mode)),
        owned_names(NON_OWNER_SCHEDULED_TOOL_NAMES),
    );
    for hidden in [
        "feature_confirmation",
        "read_logs",
        "github_comment",
        "remember_self",
        "list_self_memory",
        "chat_index",
        "chat_settings",
        "inline_access",
        "preview_scheduled_task",
        "create_scheduled_task",
        "list_scheduled_tasks",
        "update_scheduled_task",
        "delete_scheduled_task",
    ] {
        assert!(
            registry.find(hidden, non_owner_mode).is_none(),
            "{hidden} must stay hidden from a non-owner scheduled run"
        );
    }
    for visible in [
        "web_search",
        "research",
        "read_url",
        "send_sticker",
        "python",
    ] {
        assert!(
            registry.find(visible, non_owner_mode).is_some(),
            "{visible} must be visible to a non-owner scheduled run"
        );
    }
}

/// # Panics
///
/// Panics when the disabled gate or research exclusion drifts.
#[test]
fn python_payload_is_gated_by_mode_and_hidden_in_research() {
    let registry = ToolRegistry::builtin();
    assert!(
        registry
            .find("python", ToolMode::default())
            .is_some_and(|spec| spec.visibility == ToolVisibility::All)
    );
    assert!(
        !payload_names(registry.payload(false))
            .iter()
            .any(|n| n == "python")
    );
    for owner in [false, true] {
        assert!(
            payload_names(registry.payload_for_mode(ToolMode {
                owner,
                python: true,
                ..ToolMode::default()
            }))
            .iter()
            .any(|n| n == "python")
        );
    }
    assert!(
        !payload_names(registry.payload_for_mode(ToolMode {
            owner: true,
            feature_tools: true,
            research_mode: true,
            python: true,
            ..ToolMode::default()
        }))
        .iter()
        .any(|n| n == "python")
    );
    assert!(!ToolKind::Python.allowed_in_research(true, true));
    let schema = (registry
        .find(
            "python",
            ToolMode {
                owner: true,
                python: true,
                ..ToolMode::default()
            },
        )
        .unwrap()
        .parameters)();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], serde_json::json!(["code"]));
    assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
    assert!(
        !registry
            .names_in_mode(ToolMode {
                owner: false,
                python: false,
                ..ToolMode::default()
            })
            .contains(&"python")
    );
    assert!(
        registry
            .names_in_mode(ToolMode {
                owner: false,
                python: true,
                ..ToolMode::default()
            })
            .contains(&"python")
    );
}

/// # Panics
///
/// Panics when a scheduled task schema drifts.
#[test]
fn scheduled_task_schema_requires_prompt_and_cron() {
    let registry = ToolRegistry::builtin();
    let mode = ToolMode {
        owner: true,
        ..ToolMode::default()
    };
    for name in ["preview_scheduled_task", "create_scheduled_task"] {
        let spec = registry
            .find(name, mode)
            .expect("scheduled task tool is visible to the owner");
        assert_eq!(spec.visibility, ToolVisibility::Owner);
        assert!(!spec.kind.needs_proposal());
        assert!(!spec.kind.allowed_in_research(true, true));
        let schema = (spec.parameters)();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["required"],
            serde_json::json!(["prompt", "cron_expr"])
        );
        let properties = schema["properties"]
            .as_object()
            .expect("properties is an object");
        assert_eq!(properties["prompt"]["type"], "string");
        assert_eq!(properties["cron_expr"]["type"], "string");
        assert_eq!(properties["chat_id"]["type"], "integer");
        assert_eq!(properties["spend_cap_usd"]["type"], "number");
    }
}

/// # Panics
///
/// Panics when the update/delete scheduled-task schemas or research exclusion drift.
#[test]
fn update_and_delete_scheduled_task_schemas_and_research_exclusion() {
    let registry = ToolRegistry::builtin();
    let owner = ToolMode {
        owner: true,
        ..ToolMode::default()
    };
    let update = registry
        .find("update_scheduled_task", owner)
        .expect("update_scheduled_task must exist");
    assert_eq!(update.visibility, ToolVisibility::Owner);
    assert!(!update.kind.needs_proposal());
    assert!(!update.kind.allowed_in_research(true, true));
    let schema = (update.parameters)();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], serde_json::json!(["id"]));
    let properties = schema["properties"]
        .as_object()
        .expect("properties is an object");
    assert_eq!(properties["id"]["type"], "integer");
    assert_eq!(properties["prompt"]["type"], "string");
    assert_eq!(properties["cron_expr"]["type"], "string");
    assert_eq!(properties["enabled"]["type"], "boolean");
    assert_eq!(properties["spend_cap_usd"]["type"], "number");

    let delete = registry
        .find("delete_scheduled_task", owner)
        .expect("delete_scheduled_task must exist");
    assert_eq!(delete.visibility, ToolVisibility::Owner);
    assert!(!delete.kind.needs_proposal());
    assert!(!delete.kind.allowed_in_research(true, true));
    let delete_schema = (delete.parameters)();
    assert_eq!(delete_schema["additionalProperties"], false);
    assert_eq!(delete_schema["required"], serde_json::json!(["id"]));
    let delete_properties = delete_schema["properties"]
        .as_object()
        .expect("properties is an object");
    assert_eq!(delete_properties.len(), 1);
    assert_eq!(delete_properties["id"]["type"], "integer");

    let research = ToolMode {
        owner: true,
        feature_tools: true,
        research_mode: true,
        ..ToolMode::default()
    };
    let names = payload_names(registry.payload_for_mode(research));
    assert!(
        !names.iter().any(|name| name == "update_scheduled_task"),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "delete_scheduled_task"),
        "{names:?}"
    );
    assert!(names.iter().any(|name| name == "list_scheduled_tasks"));
    for hidden in ["update_scheduled_task", "delete_scheduled_task"] {
        assert!(
            registry.find(hidden, research).is_none(),
            "{hidden} must not resolve in research mode"
        );
        assert!(
            !registry.names_in_mode(research).contains(&hidden),
            "{hidden} must not be listed in research mode"
        );
    }
}

/// # Panics
///
/// Panics when the advertised source limit ignores the configured cap.
#[test]
fn python_schema_advertises_configured_code_limit() {
    let schema = tool_registry::python_parameters_for(4096);
    let code = schema["properties"]["code"]
        .as_object()
        .expect("code schema is an object");
    assert!(
        !code.contains_key("maxLength"),
        "JSON Schema maxLength counts characters, not UTF-8 bytes"
    );
    let description = code
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(description.contains("4096 bytes"), "{description}");
    assert!(!description.contains("32 KiB"), "{description}");
}
