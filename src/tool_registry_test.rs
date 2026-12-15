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
        "send_chat_media",
        "transcribe_image",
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
        "send_chat_media".to_owned(),
        "transcribe_image".to_owned(),
        "chat_index".to_owned(),
        "chat_settings".to_owned(),
        "inline_access".to_owned(),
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
            "send_chat_media".to_owned(),
            "transcribe_image".to_owned(),
            "chat_index".to_owned(),
            "chat_settings".to_owned(),
            "inline_access".to_owned(),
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
        ],
    );
}

/// # Panics
///
/// Panics when an assertion fails.
#[test]
fn builtin_names_match_their_kinds_and_visibility() {
    let registry = ToolRegistry::builtin();
    let expected = [
        (ToolKind::WebSearch, "web_search", ToolVisibility::All),
        (ToolKind::Research, "research", ToolVisibility::All),
        (
            ToolKind::ResearchStatus,
            "research_status",
            ToolVisibility::All,
        ),
        (
            ToolKind::ResearchCancel,
            "research_cancel",
            ToolVisibility::All,
        ),
        (ToolKind::ReadUrl, "read_url", ToolVisibility::All),
        (
            ToolKind::ProposeFeature,
            "propose_feature",
            ToolVisibility::All,
        ),
        (
            ToolKind::FeatureStatus,
            "feature_status",
            ToolVisibility::All,
        ),
        (
            ToolKind::FeatureConfirmation,
            "feature_confirmation",
            ToolVisibility::Owner,
        ),
        (ToolKind::InspectCode, "inspect_code", ToolVisibility::All),
        (ToolKind::ReadLogs, "read_logs", ToolVisibility::Owner),
        (ToolKind::GithubIssue, "github_issue", ToolVisibility::All),
        (ToolKind::GithubSearch, "github_search", ToolVisibility::All),
        (
            ToolKind::GithubComment,
            "github_comment",
            ToolVisibility::Owner,
        ),
        (
            ToolKind::RememberSelf,
            "remember_self",
            ToolVisibility::Owner,
        ),
        (
            ToolKind::ListSelfMemory,
            "list_self_memory",
            ToolVisibility::Owner,
        ),
        (ToolKind::ChatProfile, "chat_profile", ToolVisibility::All),
        (ToolKind::UsageStats, "usage_stats", ToolVisibility::All),
        (ToolKind::FindStickers, "find_stickers", ToolVisibility::All),
        (ToolKind::SendSticker, "send_sticker", ToolVisibility::All),
        (ToolKind::ChatSearch, "chat_search", ToolVisibility::All),
        (
            ToolKind::SendChatMedia,
            "send_chat_media",
            ToolVisibility::All,
        ),
        (
            ToolKind::TranscribeImage,
            "transcribe_image",
            ToolVisibility::All,
        ),
        (ToolKind::ChatIndex, "chat_index", ToolVisibility::Owner),
        (
            ToolKind::ChatSettings,
            "chat_settings",
            ToolVisibility::Owner,
        ),
        (
            ToolKind::InlineAccess,
            "inline_access",
            ToolVisibility::Owner,
        ),
    ];
    let specs: Vec<_> = registry.visible(true).collect();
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
    assert_eq!(registry.names(false), Vec::<&'static str>::new());
    assert_eq!(registry.names(true), Vec::<&'static str>::new());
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

/// # Panics
///
/// Panics when the scheduled-turn profile leaks a mutation or owner tool.
#[test]
fn scheduled_run_profile_keeps_only_read_only_web_tools() {
    let registry = ToolRegistry::builtin();
    let mode = ToolMode {
        owner: true,
        feature_tools: true,
        scheduled_run: true,
        ..ToolMode::default()
    };
    assert_eq!(
        payload_names(registry.payload_for_mode(mode)),
        vec![
            "web_search".to_owned(),
            "research".to_owned(),
            "research_status".to_owned(),
            "research_cancel".to_owned(),
            "read_url".to_owned(),
        ],
    );
    for hidden in [
        "propose_feature",
        "feature_status",
        "feature_confirmation",
        "inspect_code",
        "github_issue",
        "github_search",
        "chat_search",
        "remember_self",
        "list_self_memory",
        "send_sticker",
        "send_chat_media",
        "chat_settings",
        "inline_access",
    ] {
        assert!(
            registry.find(hidden, mode).is_none(),
            "{hidden} must be hidden in a scheduled run"
        );
    }
    for visible in ["web_search", "research", "read_url"] {
        assert!(registry.find(visible, mode).is_some(), "{visible}");
    }
    let owner_mode = ToolMode {
        owner: true,
        ..ToolMode::default()
    };
    assert!(registry.find("feature_confirmation", owner_mode).is_some());
}
