# 037: Interactive-only scheduled-task mutations

Date: 2026-12-27
Status: Accepted

## Context

Issue #281 asked for owner tools to update, disable/enable and delete a specific
stored scheduled task from chat, because preview/create/list alone left an
existing task also editable only through the web panel or SQLite. The
scheduled-task domain already exposed update/delete with validation,
active-task limits, next-run recomputation and run-history retention.

ADR 015 (2026-10-29) recorded an earlier model in which
`ToolMode::scheduled_run` narrowed scheduled turns to read-only web tools. By
the time #281 was accepted, main already ran scheduled turns in owner context
with the existing owner tools and optional Python; that pre-existing discrepancy
is not retroactively approved or expanded by #281. The accepted #281 scope adds
only the two scheduled-task mutation tools for explicit interactive owner
requests and keeps them out of unattended scheduled turns and research mode;
other tools retain their existing permissions. ADR 015 remains the historical
record and is not rewritten.

## Decision

- Accept `update_scheduled_task` (`UpdateScheduledTask`) and
  `delete_scheduled_task` (`DeleteScheduledTask`), both `ToolVisibility::Owner`.
- `update_scheduled_task` requires a positive integer task `id` and at least one
  of `prompt`, `cron_expr`, `enabled`, `spend_cap_usd`; `delete_scheduled_task`
  requires `id`. Unknown argument keys are rejected before mutation, `id` must
  match the integer schema, `chat_id` cannot be changed, and disabling uses
  `enabled=false` while keeping the task (deletion is separate).
- `ToolRegistry::allowed_for` excludes both tools in `research_mode` and
  `scheduled_run`; `payload_for_mode`, `find` and `names_in_mode` all respect
  it. Existing other tools keep their prior scheduled/research behavior.
- Instructions live in `OWNER_SCHEDULED_MANAGE_PROMPT`
  (`src/prompts/owner_scheduled_manage.md`), appended only in interactive owner
  chat; `OWNER_CODE_PROMPT` and `OWNER_FEATURE_PROMPT` do not advertise hidden
  tools, and scheduled runs neither offer nor mention them.
- Scope matches listing: private owner chat reaches every task; group and
  channel chats reach only tasks of the current chat and report out-of-scope
  ids as `задача не найдена`. Validation, active-task limits and persistence
  stay in `scheduled_tasks::update`/`delete`; run history is retained.
- The accepted scope requires a direct explicit owner request for one named
  task id. It adds no confirmation protocol, chat move, automatic mutation or
  policy expansion.

## Consequences

- The owner can edit, disable/enable or delete one scheduled task from
  interactive owner chat without SQLite or the web panel.
- Scheduled and post-research turns cannot call these mutating tools; direct
  calls fail as unavailable and their schemas are absent from those payloads.
- Tests cover owner gates, strict integer ids, unknown fields, group/private
  scope, disable-not-delete, malformed arguments, direct scheduled/research
  calls and non-owner dispatch.

## Approval

Accepted in #281 by explicit owner go-ahead; implementation is PR #282.
