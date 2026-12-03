# Independent pull-request reviewer

> **When to read this:** Read before touching `~/nix/modules/pr-review`, the `review.labile.cc` vhost, or the repository's `pull_request` webhook.

Every pull request in this repository is opened by the `farm/*` bot account (`int8-ptr`). `buer` — the GitHub triage bot — refuses to review a pull request whose author is its own account, so the critique comes from a different account through a dedicated webhook service.

## Flow

GitHub posts `pull_request` events to `https://review.labile.cc/hooks/pr-review`. nginx accepts only GitHub's hook ranges and proxies to `pr-review-hook` on `127.0.0.1:6552`, a `webhook` service declared in `~/nix/modules/pr-review`. The hook verifies `X-Hub-Signature-256`, then hands the payload to a runner that:

1. Keeps only `labi-le/maksut` pull requests authored by `int8-ptr`, not drafts, for `opened`, `synchronize`, `reopened`, or `ready_for_review`.
2. Skips a head SHA already reviewed (a marker under `/drive/state/pr-review/done`), so a redelivery never posts twice.
3. Fetches the head and base into a bare mirror and creates a detached worktree, with the unified diff in `.pr.diff`.
4. Runs `maki -p --exit-on-done` with `~/nix/modules/pr-review/prompt.md` as the system prompt and read/grep/glob/list/write tools. The agent reads `AGENTS.md`, `docs/communication-guide.md`, the guides and ADRs it needs, and the Rust guideline from the checkout — the rules are never copied into a prompt. It cannot reach the network and runs no builds or tests.
5. Drops findings that cite a file absent from the diff, renders the review body, and posts one review through `POST /repos/{repo}/pulls/{n}/reviews` as the reviewer account. `REQUEST_CHANGES` on any P0/P1 finding or an explicit `request_changes` verdict, `APPROVE` otherwise; an approval with no findings carries an empty body.

The runner re-execs itself detached, because GitHub times out a delivery after ten seconds while a review takes minutes; the webhook answers immediately.

## Configuration

The service reads its secrets from the agenix file `secrets/pr-review-env.age` in the NixOS repository, declared by the module and decrypted to `/run/agenix/pr-review-env` (owner `labile`, mode 0400):

```sh
PR_REVIEW_GITHUB_TOKEN=...   # classic PAT: public_repo + write:repo_hook
PR_REVIEW_WEBHOOK_SECRET=... # the same value registered on each repository webhook
```

The webhook secret never enters the Nix store: the unit fills it into `/run/pr-review/hooks.json` at start. `services.pr-review.*` in `~/nix/hosts/configuration-server.nix` sets the port, model, repositories, author, and state directory; each reviewed repository needs its own webhook pointing at the same endpoint.

## Operations

- State lives in `/drive/state/pr-review`: the clone mirror, worktrees, per-run output (`agent.out`, `agent.err`, `review.json`, `response.json`), the reviewed-head markers, and `runner.log`.
- To review a head again, delete its marker and redeliver the hook; there is no `workflow_dispatch` any more.
- A review that fails posts nothing and exits non-zero; the webhook delivery itself already returned 200, so inspect `runner.log` and the per-run directory.
