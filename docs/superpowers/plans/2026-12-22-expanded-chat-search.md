# Expanded chat search implementation plan (active point mapping)

**Goal:** Implement the accepted ADR 034 selector path for explicit
`chat_search`: one dedicated two-vector selector collection, monotonic unique
point ids, canonical SQLite active mapping, bounded BM25/dense/C01 selection,
25 second selector-local deadline, and media compatibility. Default flag stays
false; implementation is isolated and not production enablement.

**Spec:** `docs/adr/034-expanded-chat-search.md`
**Evidence:** Audited retrieval 11/12; adjudicated final answer 9/12 vs 3/12
baseline (sensitivity 9/11 vs 3/11; `answer_gate_adjudicated.json`). Isolated
Qdrant/SQLite probe supports implementation (5000-id exact `has_id` query max
3.531 ms wall at 5031 points, body ≤103,914 bytes vs 131,072 cap; SQLite 60k
mapping read p95 4.903 ms; bounded orphan sweep converged). Larger production
collection latency remains unmeasured.

**Status:** Accepted architecture; implementation not started. No code, build,
network, schema, or production mutation is included in this plan preparation.

## Global constraints

- `memory.chat_search_selector` defaults false; selector mode only explicit
  `chat_search`; one selector call per reply hard cap; local 25 s deadline
  shared by all steps; no global turn-deadline refactor.
- Raw legacy collection/output/recall untouched; no query-path Qdrant writes or
  destructive collection recreate; strict collection creation only in indexer.
- Every point write uses a persisted monotonic point id allocated before Qdrant
  write; never reused across restart. Active mapping/state publication is one
  SQLite transaction; forget is one transaction removing active mapping,
  retiring point id, incrementing dirty generation, setting dirty.
- Queries read state+mapping+canonical rows in one SQLite read transaction;
  same active point-id set filters both dense streams via `has_id`; BM25 uses
  same canonical rows; ≤5000 active ids and 128 KiB serialized query cap,
  fail closed on overflow.
- Per-chat single-flight ownership retained through embedding, Qdrant writes,
  SQLite publication, and release; cancellation joins before release; lease is
  crash guard only. Bounded registry/state/background work; no unbounded dirty
  or orphan backlog. GC deletes explicit retired/candidate orphan ids only,
  with active+pending whitelist transactional recheck before candidate delete.
- Tests in dedicated `src/*_test.rs`; production modules under ~500 lines; use
  existing retry driver and strict `retry.selector` validation; no new
  retrieval crates.

## Implementation slices and ownership

### Slice A: Config, retry, hard caps

**Own:** `src/config_sections.rs`, `src/config_validate_extras.rs`,
`src/retry.rs`, `src/config_test.rs`, `src/retry_test.rs` (or existing retry
test file), `src/chat_tools.rs` (state/cap only).

**Interfaces:** `MemorySettings` fields `chat_search_selector` (false),
`selector_collection` (""), `chat_search_window_rows` (5000),
`chat_search_window_bytes` (1_048_576), `selector_model`
("deepseek-v4.1-flash"); `RetrySettings.selector` + `Plan::Selector`; strict
validation `attempts == 1`, empty `retry_statuses`, `retry_transport == false`;
`ToolState.chat_search_selector_calls` hard cap 1/reply.

**Tests:** defaults/TOML; invalid selector retry config rejected; hard cap
rejects second selector call; legacy budgets unchanged.

**Command:** `timeout 900 cargo-slot cargo test config_test selector` and
`timeout 900 cargo-slot cargo test retry_test selector`.

### Slice B: Qdrant client

**Own:** `src/qdrant.rs`, `src/qdrant_test.rs`.

**Interfaces:** strict collection creation with named vectors
`singleton`/`context` and required payload indexes (no destructive recreate);
named-vector upsert with both vectors; query with `using`, `has_id`, no
optional threshold, `params.exact`; inclusive `key_range` (`lte`) helper;
bounded scroll pagination with optional vectors; explicit ID delete with
`wait=true`. Raw helpers used by legacy remain unchanged.

**Tests:** named-vector request shapes; indexes; `has_id` filter; no threshold;
exact params; inclusive range; scroll pagination; explicit delete; strict
dimension mismatch no recreate; no raw mutations.

**Command:** `timeout 900 cargo-slot cargo test qdrant_test selector`.

### Slice C: Storage, mapping, indexer, GC

**Own:** `src/database.rs`, `src/chat_admin.rs`,
`src/chat_selector_index.rs`, `src/chat_selector_index_test.rs`,
`src/chat_selector_policy.rs`, `src/chat_selector_policy_test.rs`,
`src/main.rs`.

**Interfaces:** additive tables `selector_point_alloc` (AUTOINCREMENT id,
status pending/active/retired, hashes), `selector_active` (PK chat/message,
unique point id), `chat_selector_state` (snapshot bounds, ready, dirty,
dirty_generation, published_generation, owner_token, lease_until); pure window
policy/singleton input/hash helpers; `allocate_pending`, `publish_delta` CAS,
`mark_forgotten` atomic transaction, per-chat ownership registry bounded,
`dirty_reconcile` hash scan/new-id writes, explicit retired GC, bounded orphan
sweep with active+pending whitelist and transactional recheck, restart
pending→retired reconciliation.

**Tests:** monotonic allocator across reopen/delete; duplicate constraints;
WAL read transaction isolation; atomic publish/rollback; forget transaction
mapping removal/retirement/generation; CAS stale generation/owner rejection;
concurrent publish race (one wins, loser pending retired, fresh id > old);
non-monotonic `created_at` deletion beyond next 3 ids; pending restart
recovery; orphan sweep converges with page/delete caps and does not delete
active/pending; retired explicit delete only; 5000 active + retired + pending
+ other chat.

**Command:** `timeout 900 cargo-slot cargo test chat_selector_policy_test` and
`timeout 900 cargo-slot cargo test chat_selector_index_test`.

### Slice D: Bounded horizon and BM25

**Own:** `src/chat_search.rs` (bounded horizon helper only),
`src/chat_bm25.rs`, `src/chat_bm25_test.rs`, `src/chat_embeddings.rs`
(selector hook if needed), `src/main.rs`.

**Interfaces:** bounded snapshot horizon read via `chat_messages_chat_id`
(metadata/length pass then text fetch, ≤5000 rows/1 MiB, current/replay
excluded); `spawn_blocking` BM25 with cooperative deadline/cancel flag; same
active canonical rows as dense queries.

**Tests:** tokenizer/formula/N/df/avgdl/duplicates/score>0/tie; snapshot bounds;
cooperative cancellation; Rust microbenchmark p95 budget check.

**Command:** `timeout 900 cargo-slot cargo test chat_bm25_test`.

### Slice E: Selector policy, client, deadline

**Own:** `src/chat_search_selector_policy.rs`,
`src/chat_search_selector_policy_test.rs`, `src/chat_search_selector.rs`,
`src/chat_search_selector_test.rs`, `src/chat_search_selector_client.rs`,
`src/chat_search_selector_client_test.rs`,
`src/prompts/chat_search_selector.md`, `src/prompts.rs`, `src/chat_client.rs`,
`src/usage.rs`, `src/main.rs`.

**Interfaces:** frozen C01 row table/labels/strict parser/render with pinned
prompt SHA-256; 64k/4000/400/200/60/5 limits; selector-only streaming
no-redirect 1 MiB client, exact body, no tools, remaining-budget timeout;
one-attempt query embedding; local 25 s deadline; usage kind
`chat_search_selector`; candidate union/neighbors; active-id `has_id` query
builder and 128 KiB serialized cap.

**Tests:** prompt hash/overflow/parser rejection matrix/render order;
union/neighbor bounds; 5000-id query body cap/overfetch/canonical recheck;
client exact body/no redirect/1 MiB streaming cap/no retry on 500/timeout;
deadline sharing/cancellation; usage on parse failure; concurrency-1 no
deadlock; one selector call per reply.

**Command:** `timeout 900 cargo-slot cargo test chat_search_selector_policy_test`
and `timeout 900 cargo-slot cargo test chat_search_selector_test`.

### Slice F: Tool output, media, security, docs

**Own:** `src/chat_tools.rs`, `src/tool_registry.rs`, `src/chat_search.rs`,
`src/chat_embeddings_test.rs`, `src/chat_tools_test.rs`,
`src/chat_recall_test.rs`, `docs/guides/chat.md`, `CHANGELOG.md`.

**Interfaces:** route only unfiltered effective-limit-5 requests to selector
mode when enabled; output `note`/`query`/`rows`/`context_rows`/
`media_results`/optional `degraded`; media_results legacy fields and legacy
media predicate including flags=4 + chat_media binding; selector failure static
error/no fallback; media failure after selector success returns rows + empty
media_results + `degraded: "media_unavailable"`; update description/note; keep
legacy byte-compatible when disabled; selector URLs never authorize `read_url`.

**Tests:** legacy and proactive-recall tests unchanged; routing/fail-closed;
media schema and `send_chat_media`; flags=4 predicate; URL boundary; untrusted
note; static logs; query generation final recheck.

**Command:** `timeout 900 cargo-slot cargo test chat_tools_test chat_search` and
`timeout 900 cargo-slot cargo test chat_recall_test`.

## Probe/verification gate

Before enabling the flag in production, run focused verification only:

1. Targeted tests above plus `timeout 900 cargo-slot cargo clippy --all-targets`.
2. Read-only/probe verification against a throwaway `qdrant/qdrant:v1.20.0`
   container (`--pull=never`, no published ports, no mounts/volumes, no
   secrets), synthetic 384-d vectors, 5000 active + retired + pending +
   other-chat points: verify active-only `has_id` exact queries, 128 KiB body
   cap/worst-case 20-digit IDs, explicit retired delete, late-write
   invisibility, bounded orphan sweep convergence and active+pending
   preservation, and SQLite mapping/publication/forget/CAS/race behavior. No
   production DB/Qdrant/model calls; clean up container/network in `finally`.
3. Rust/Qdrant latency benchmark at production-like collection size before
   enablement; 5031-point probe is feasibility, not production latency proof.
