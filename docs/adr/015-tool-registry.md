# 2026-10-29 — Реестр function tools с видимостью

## Context

Tool schemas were assembled inline in `complete_with`, and the owner check was
duplicated in every sticker dispatch arm. `ALLOWED_TOOLS` only gated whether
any tools were sent; it was not the actual authorization boundary. Adding a
public tool required editing a schema list, the prompt, and the dispatcher, so
the lists could drift.

## Decision

- `src/tool_registry.rs` is the single source of truth for a tool's name,
  description, JSON schema, visibility, and `ToolKind`.
- `ToolVisibility::All` means the tool is safe for every chat participant.
  `ToolVisibility::Owner` means owner-only. `ToolVisibility::allows` is the
  visibility predicate; `ToolRegistry::allowed_for` combines it with the
  `scheduled_run` profile flag, which narrows tools to read-only web tools.
  `visible_in_mode`, `find`, `names_in_mode`, `names_gated`, and
  `payload_for_mode` all start from `allowed_for` (directly or through
  `visible_in_mode`), then apply their own per-turn filters: `python` gates the
  optional Python sandbox, `names_in_mode`/`names_gated` apply only that
  Python gate, and `payload_for_mode` additionally filters by `feature_tools`,
  `research_mode`, `allow_sticker`, and `allow_feature`.
- `ToolRegistry::find(name, mode: ToolMode)` is the single authorization point
  for a tool call. An unknown name and a hidden tool both return `None`, and the
  dispatcher replies `"Инструмент недоступен."`. Dispatch matches on the
  exhaustive `ToolKind`, so a new kind cannot compile without an explicit
  handler.
- `complete_with` sends `tools` and `tool_choice` only when the registry has at
  least one visible tool. A provider rejection still falls back to a request
  without tools; tool calls returned anyway pass through `find` like any other.
- Non-owners receive `All` tools unless the turn profile is narrower;
  `ToolMode::scheduled_run` allows only `web_search`, `research`,
  `research_status`, `research_cancel`, and `read_url`. The `python` tool stays
  unadvertised unless `python_sandbox.enabled` is on; research mode also hides
  it because `allowed_in_research` returns `false`. The non-owner system line is
  generated from `ToolRegistry::names_in_mode(mode)` with the Python sandbox
  gate applied. Instructions for owner-only tools (`feature_confirmation`,
  `remember_self`) stay in owner-only prompt blocks so the base prompt never
  tells non-owners to call hidden tools.
- Visibility remains binary (`ToolVisibility::All` vs `Owner`, with `owner`
  derived from `OWNER_ID`); `ToolMode` carries the owner bit and per-turn
  profile flags. `allowed_for` is the base authorization predicate for
  visibility and `scheduled_run`, while the remaining per-turn flags gate tool
  names and payloads in `names_in_mode`, `names_gated`, and `payload_for_mode`.

## Current registry

| name | visibility | kind |
|---|---|---|
| `web_search` | `All` | `WebSearch` |
| `research` | `All` | `Research` |
| `research_status` | `All` | `ResearchStatus` |
| `research_cancel` | `All` | `ResearchCancel` |
| `read_url` | `All` | `ReadUrl` |
| `propose_feature` | `All` | `ProposeFeature` |
| `feature_status` | `All` | `FeatureStatus` |
| `feature_confirmation` | `Owner` | `FeatureConfirmation` |
| `inspect_code` | `All` | `InspectCode` |
| `chat_profile` | `All` | `ChatProfile` |
| `remember_self` | `Owner` | `RememberSelf` |
| `usage_stats` | `All` | `UsageStats` |
| `find_stickers` | `All` | `FindStickers` |
| `send_sticker` | `All` | `SendSticker` |
## Consequences

- A new `All` tool appears in the provider request and in the non-owner system
  line without editing a list of names. A new behavior still needs a `ToolKind`
  variant and a dispatch branch; reusing an existing kind needs only a registry
  entry.
- The security boundary is unchanged: there is no generic MCP bridge, shell,
  filesystem access, or arbitrary local/SSH access. `read_url` is a narrow
  public-web reader with SSRF checks; a registry entry alone does not grant
  filesystem or internal-scheme access.
- `ToolRegistry` is cloned with `ChatConfig`; four small records are cheap.
- Tests use `ToolRegistry::with` to inject a probe tool and assert that an
  `All` probe appears in the actual JSON sent to the provider for both the
  owner and a non-owner.
- `docs/communication-guide.md` stays untouched; it is a read-only operating
  specification. Tool usage instructions belong in each tool description.
