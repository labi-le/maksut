# Independent pull-request reviewer

> **When to read this:** Read before touching `~/nix/modules/pr-review`, the `review.labile.cc` vhost, or the repository's `pull_request` webhook.

Every pull request in this repository is opened by the `farm/*` bot account (`int8-ptr`). `buer` — the GitHub triage bot — refuses to review a pull request whose author is its own account, so the critique comes from a different account through a dedicated webhook service.

## Flow

GitHub posts `pull_request` events to `https://review.labile.cc/hooks/pr-review`. nginx accepts only GitHub's hook ranges and proxies to `pr-review-hook` on `127.0.0.1:6552`, a `webhook` service declared in `~/nix/modules/pr-review`. The hook verifies `X-Hub-Signature-256`, then hands the payload to a runner that:

1. Keeps only the configured repositories and the `int8-ptr` author, not drafts, for `opened`, `synchronize`, `reopened`, or `ready_for_review`.
2. Asks the reviews API whether this head SHA already carries a review by the token's account, so a redelivery never posts twice.
3. Fetches the head and base into a bare clone cache and creates a detached worktree under `/run/pr-review`, with the unified diff in `.pr.diff`.
4. Runs `maki -p --exit-on-done --output-format stream-json` with `~/nix/modules/pr-review/prompt.md` as the system prompt and read/grep/glob/list/write tools. The agent reads `AGENTS.md`, `docs/communication-guide.md`, the guides and ADRs it needs, and the Rust guideline from the checkout — the rules are never copied into a prompt. It writes findings to a path under `/run/pr-review` and runs no builds or tests.
5. Drops findings that cite a file absent from the diff, renders each remaining finding that carries a line as an inline comment on the new side of the diff (snapped to the nearest line of that file present in a hunk), and posts one review through `POST /repos/{repo}/pulls/{n}/reviews` as the reviewer account. Findings without a line, or whose nearest line is still not in the diff, stay in the review body under a `#### severity — file:line` heading. `REQUEST_CHANGES` on any P0/P1 finding or an explicit `request_changes` verdict, `APPROVE` otherwise; an approval with no findings carries an empty body.
6. Removes the worktree and every intermediate file; only the bare clone cache under the state directory survives.

The runner re-execs itself detached, because GitHub times out a delivery after ten seconds while a review takes minutes; the webhook answers immediately.

## Configuration

The service reads its secrets from the agenix file `secrets/pr-review-env.age` in the NixOS repository, declared by the module and decrypted to `/run/agenix/pr-review-env` (owner `labile`, mode 0400):

```sh
PR_REVIEW_GITHUB_TOKEN=...   # classic PAT: public_repo + write:repo_hook
PR_REVIEW_WEBHOOK_SECRET=... # the same value registered on each repository webhook
```

The webhook secret never enters the Nix store: the unit fills it into `/run/pr-review/hooks.json` at start. `services.pr-review.*` in `~/nix/hosts/configuration-server.nix` sets the port, model, repositories, author, and state directory; each reviewed repository needs its own webhook pointing at the same endpoint.

## Operations

- Nothing is written to disk except the bare clone cache in `/drive/state/pr-review/repos` and the lock under `/run/pr-review`. The runner's own lines, the agent's stream-json events, and the final result all go to journald: `journalctl -u pr-review-hook -f`, or `journalctl -o cat -u pr-review-hook -f | jq -c` for the agent stream. Worktrees, diffs, findings, the rendered body and the API response live under `/run/pr-review` and are removed when the run ends.
- Progress is visible in the agent's stream: tool calls and assistant text appear in journald while the review runs.
- A head already reviewed is skipped by the reviews API; to re-review the same head, delete the existing review (or push a new commit). There is no `workflow_dispatch` any more.
- A review that fails posts nothing and exits non-zero; the webhook delivery itself already returned 200, so inspect journald.
