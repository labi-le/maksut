# 2026-12-04 — вебхук и maki вместо CI-ревьюера

## Context

[ADR 021](./021-pr-review-bot.md) put the reviewer in GitHub Actions: a Python
script fetched the pull request and its diff through the REST API and asked the
LiteLLM gateway for one strict-JSON review, with every rule document copied into
the prompt.

Two ceilings made that design unusable. GitHub refuses the pull-request diff
media type above 20 000 lines, so the review of a large mechanical change failed
before the model was called (`HTTP 406` on PR #140). And the gateway's successor
model rejects the reviewer prompt itself at roughly 26 000 characters, while the
rule documents alone are about 300 000, so the full-rules prompt could not be
sent at all.

## Decision

- The GitHub Actions workflow, `tools/pr_review.py`, its tests, and the
  `REVIEWER_*` secrets are removed. The repository webhook on `pull_request`
  posts to `https://review.labile.cc/hooks/pr-review`.
- The receiver is a NixOS service declared in `~/nix/modules/pr-review`: the
  `webhook` server verifies `X-Hub-Signature-256` and runs a detached runner for
  `labi-le/maksut` pull requests authored by `int8-ptr`, skipping drafts and
  already-reviewed heads.
- The runner fetches the head and base into a bare mirror, creates a worktree,
  and runs `maki -p --exit-on-done` with read/grep/glob/list/write tools. The
  agent reads `AGENTS.md`, `docs/communication-guide.md`, the guides, ADRs, and
  the Rust guideline from the checkout; the rules are no longer copied into a
  prompt, so neither the diff-size cap nor the prompt-length cap applies.
- Findings are validated against the diff (a finding whose file is absent is
  dropped), rendered into one body-only review, and posted by the runner through
  the REST API. The runner holds the reviewer PAT; the agent never receives it.
  `REQUEST_CHANGES` on a P0/P1 finding or an explicit verdict, `APPROVE`
  otherwise.
- A reviewed-head marker under `/drive/state/pr-review/done` makes a redelivery
  idempotent.

## Consequences

- Reviews run on `server`, not on Actions minutes, and the service must stay
  reachable at `review.labile.cc`; the runner's secrets live in
  `/home/labile/projects/maksut/.secrets/pr-review.env`.
- The agent's sandbox is the next step: it must be isolated the way `buer`
  isolates omp, because the pull-request content is untrusted input.
- Reviews remain body-only; inline comments are still not posted.
