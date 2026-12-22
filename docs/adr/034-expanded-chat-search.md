# 034: Expanded chat search with a dedicated selector index

Date: 2026-12-22
Status: Accepted (user autonomous authorization and parent decision to adopt the
measured active point-ID mapping; implementation scope is isolated explicit
`chat_search`; `memory.chat_search_selector` remains false until separate
enablement)

## Context

`chat_search` currently runs the legacy path in `src/chat_search.rs`: one
unnamed raw E5 vector query over `kind in ["chat", "media"]`, a bounded lexical
fallback, and SQLite rechecks. Proactive recall (`src/chat_recall.rs`, ADR 033)
is separate and unchanged.

The frozen experiment (`heldout-preflight-manifest-v1`,
`rerank-policy-v1`, `lexical-coverage-frozen-policy-v1`) tested three streams
(`singleton_top20`, `context_top20`, `bm25_top20`), bounded dialogue neighbors,
C01 labels, one strict selector completion, and a rendered
`{"rows":[...],"context_rows":[...]}` block. Audited full retrieval material is
11/12 evidence-anygold with zero forbidden hits on 16 partially exposed
validation cases. Adjudicated final answer accuracy is 9/12 treatment versus
3/12 baseline; sensitivity excluding the invalid author fixture is 9/11 versus
3/11. These are different metrics, not conflicting. Primary final artifact:
`answer_gate_adjudicated.json`; no private labels or evidence were read for
this design. The exposed development ablation reports complete-canonical
coverage 10/12 with contextual dense versus 7/12 without it, and 4/4 versus 1/4
on short-context cases.

An isolated feasibility probe of Qdrant `v1.20.0` and SQLite established the
active point-ID mapping design:

- Qdrant official filtering docs confirm `has_id` in query/scroll filters.
  Ten exact 5000-active-ID `has_id` queries (5 `singleton`, 5 `context`) over
  5031 seeded points returned only active points, no stale/pending/orphan
  leakage; wall latency min 2.643 ms, median 2.979 ms, max 3.531 ms; server
  latency max 2.162 ms. Request size was 103,863-103,914 bytes; worst-case
  20-digit-ID body was 108,896 bytes under the 131,072-byte (128 KiB) cap.
- SQLite WAL read transactions isolated old snapshots, atomic publication and
  forget behaved as designed, CAS fencing rejected stale generations/owners,
  and a 60,000-active-row mapping read joined with 5000 canonical rows in one
  transaction took median 4.396 ms, p95 4.903 ms, max 9.383 ms.
- Bounded orphan sweep converged (page size 500, max 4 pages/tick, max 4
  deletes/tick; 9 orphans removed in 12 ticks, 31 ms total) while preserving
  active+pending points.

Caveat: Qdrant latency was measured at 5031 points, not a large production
collection; implementation is supported, production enablement is separate.

## Decision

1. **Scope and gates.** Add the selector path only behind
   `memory.chat_search_selector: bool = false`. It runs only on explicit
   `chat_search` tool calls; automatic recall and its 2 second prompt path stay
   unchanged. Selector mode allows one selector call per reply (hard-coded, not
   configurable), counts under existing `chat.chat_search_calls_per_reply`,
   and has a 25 second local total deadline covering every step; each
   sub-operation receives the remaining budget. No global turn-deadline
   refactor. Legacy path/output stay byte-compatible when the flag is false.

2. **Dedicated selector collection.** Add
   `memory.selector_collection` (empty by default, deriving
   `<qdrant_collection>_chat_selector_v1_<embedding_dim>`) with named vectors
   `singleton` and `context` (same model/dimension). Payload: `kind:
   "chat_selector"`, `index_version: "chat-selector-v1"`, `policy_version:
   "window-context-v1"`, `model`, `chat_id`, `message_id` (SQLite row id),
   `telegram_message_id`, `author_id`, `created_at`, `singleton_sha256`, and
   `window_sha256`. Payload indexes: `kind`, `chat_id`, `model`,
   `index_version`, `policy_version`, `message_id`, `created_at`, `author_id`.
   Point IDs are unique monotonic allocated integers (decision 3). The legacy
   raw collection, points, cursors, truncation, and queries stay untouched.
   The selector collection uses no query/passage prefixes; no code silently
   adds `query:`/`passage:`. Query paths are read-only and never create, drop,
   repair, upsert, or delete; indexer creation is strict and must not use the
   legacy destructive dimension-mismatch recreate. The pinned Qdrant v1.20.0
   supports named vectors, `using`, `has_id`, and `params.exact`; client
   support for named-vector upsert/query, optional score threshold, inclusive
   ranges, scroll pagination with vectors if needed, and explicit ID delete is
   implementation work.

3. **Monotonic point-id allocation, never reused.** Add a persisted SQLite
   allocator (`selector_point_alloc.id INTEGER PRIMARY KEY AUTOINCREMENT` or an
   equivalent persisted sequence; monotonic across reopen/restart, deleted ids
   never reused). Every Qdrant point id is allocated and recorded in SQLite
   with `chat_id`, `message_id`, status (`pending`, `active`, `retired`),
   `singleton_sha256`, `window_sha256`, and timestamps before any Qdrant write.
   A changed/new row always receives a new id; unchanged rows keep their
   existing active id. Pending ids interrupted by crash/restart are marked
   retired, not reused; active mapping remains canonical unless dirty. Unique
   ids fence stale upserts: an old job's write can only create an old/non-active
   id, never overwrite an active point.

4. **Exact contextual window policy.** For an eligible source row, scan
   backward by `id` in the same chat for eligible rows with `id < source.id`
   and `created_at <= source.created_at`; take at most 3 nearest rows; truncate
   each context row to 200 Unicode characters; stop before a row that would
   exceed 300 cumulative context characters; reverse to chronological order.
   Join context texts with `\n`, then `\n` and source sliced to 1200 characters;
   if over 1200, drop leading context characters preserving source and nearest
   context. Singleton vector is source sliced to 1200 Unicode characters.
   Eligibility: same chat, `flags = 0`, non-empty trimmed text,
   `role in ('user','assistant')`; query adds cutoff/current/replay exclusions.
   No reply-link expansion (`chat_messages` has no reply-to column).

5. **Canonical SQLite active mapping and state.** Add additive tables:
   - `selector_point_alloc(id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id,
     message_id, status CHECK(pending|active|retired), singleton_sha256,
     window_sha256, allocated_at, retired_at)`;
   - `selector_active(chat_id, message_id, point_id, PRIMARY KEY(chat_id,
     message_id), UNIQUE(point_id))`;
   - `chat_selector_state(chat_id PRIMARY KEY, collection, model,
     policy_version, snapshot_min_id, snapshot_max_id, snapshot_ready, dirty,
     dirty_generation, published_generation, owner_token, lease_until,
     updated_at)`.
   Active mapping is the canonical selected snapshot. Query state, active
   mapping, and canonical rows in one SQLite read transaction so they are one
   snapshot; publication and forget commit atomically against that snapshot.
   SQLite read-transaction snapshot consistency does not require changing the
   global journal mode: production `open_database` keeps its existing setting
   and WAL is used only by explicit concurrency tests/probes. Selector write
   transactions use `BEGIN IMMEDIATE` so concurrent WAL writers wait for the
   write lock instead of failing a deferred read-to-write upgrade. Snapshot
   range is contiguous eligible rows `[snapshot_min_id,
   snapshot_max_id]`, newest-first under the horizon cap; rows above
   `snapshot_max_id` are an unindexed tail excluded until published. A missing
   state/collection or collection/model/index/policy mismatch returns chat-
   scoped static `context_not_ready`/`selector_index_mismatch`; query never
   repairs.

6. **O(delta) write and atomic publication.** A per-chat job owns the chat for
   its entire lifecycle through embedding, Qdrant writes, SQLite publication,
   and release. It reads the bounded horizon canonically, computes
   singleton/window hashes, and allocates pending ids only for changed/new rows
   (Δ); unchanged active rows keep their ids and are not rewritten. Embed both
   vectors for Δ rows, upsert with `wait=true`, and include both named vectors
   on every point. In one SQLite transaction, verify observed
   `dirty_generation`/ownership, set changed/new active mappings, retire old
   active ids for replaced/deleted rows, increment `published_generation`,
   update snapshot bounds, and clear dirty only when the bounded reconcile is
   complete. A query before commit sees old mapping and old points; old points
   are not GC'd until after commit. A failed CAS/Qdrant write leaves dirty and
   pending state safe for retry/restart; pending ids are never reused.
   Initial backfill and later tail advances use the same delta path; no full
   snapshot copy.

7. **Atomic forget and generation protection.** `forget_chat_message` runs its
   message update plus, in one SQLite transaction: increment
   `dirty_generation`, set `dirty = 1`, remove the forgotten row's active
   mapping immediately, and mark its point id retired. Queries for that chat
   fail closed while dirty; other chats continue. Dirty processing scans the
   bounded horizon, recomputes window hashes, and allocates/writes new ids only
   for rows whose windows actually changed; unaffected active ids remain.
   Every eligibility mutation follows this transaction rule when a state row
   exists, even while selector is disabled. Generation/CAS/owner fences prevent
   stale jobs and stale query snapshots.

8. **Query path and active `has_id` filter.** Read state+active mapping+
   canonical rows in one read transaction; capture `dirty_generation`,
   `published_generation`, snapshot bounds, and active point ids. Require
   `dirty = 0`, `snapshot_ready`, matching collection/model/index/policy.
   Build one serialized active-id set: at most 5000 ids; enforce `MAX_ACTIVE_IDS
   = 5000` and a 128 KiB (131,072-byte) serialized filter/query body cap before
   sending; fail closed with a static reason rather than trimming ids if the
   cap is exceeded. A 5000-id body is ~104 KB (worst-case 20-digit IDs
   108,896 bytes); reserve headroom and do not enable Qdrant strict-mode
   `condition_max_size` below the cap. Pass the same `has_id` set to both
   `singleton` and `context` queries, plus mandatory `kind`, `chat_id`, `model`,
   `index_version`, `policy_version` filters, no score threshold, named
   `using`, and `params.exact`; overfetch at most 40 per dense stream,
   canonical-recheck, and take first 20 valid rows per stream. BM25 uses the
   same active canonical rows (same message ids, ≤5000 rows / 1 MiB), not a
   separate corpus. Query paths remain read-only.

9. **Union, canonical recheck, and neighbors.** Concatenate
   `singleton_top20`, `context_top20`, `bm25_top20`, dedupe by row id only,
   preserve first, cap 60. Recheck every candidate against canonical SQLite
   active rows/eligibility/cutoff/current/replay; read text, author, timestamp,
   and role only from SQLite. Drop stale/foreign/flagged/forgotten/current/
   replay rows. Fetch bounded neighbors from canonical SQLite beyond the
   bounded horizon: 3 nearest preceding eligible rows (`id < candidate.id`,
   `created_at <= candidate.created_at`) and 2 nearest following (`id >
   candidate.id`, `created_at >= candidate.created_at`), chronological, same
   cutoff/current/replay/flag eligibility. Neighbor scans use small adaptive
   pages derived from remaining row/byte budgets, fetch a bounded 201-character
   context prefix so frozen word-boundary shortening matches full text, charge
   every actually fetched row/byte to the total caps, and fail closed with
   `selector_neighbor_overflow` if incomplete instead of truncating. Candidate
   text max 400 chars; context text max 200.

10. **Frozen C01 policy.** Port the frozen pure policy into a dedicated Rust
    module. Unique row table: `message_id`, `author`, `author_id`,
    `created_at`, `date`, `text`; assistant author_id 0; candidate text wins
    if row is both candidate/context. C01 labels in candidate order; row ids
    provenance only. Candidate entries carry `candidate_id`, `message_id`,
    `context_previous`, `context_following`. Copy frozen system prompt verbatim
    and pin SHA-256. Reject serialized input over 64,000 chars; never omit rows.
    Strict parser: exact key `selected_ids`, string labels matching
    `^C(?:0[1-9]|[1-5][0-9]|60)$`, subset, unique, max 5; reject numeric ids,
    context ids, duplicate keys, extra keys, malformed JSON/non-array. Empty
    selection valid. Fail closed, no repair/retry. Render selected canonical
    rows in selected order first, then unique context rows in selected-
    candidate previous/following order, skipping canonical/duplicate ids;
    context rows carry `for_message_id`. Compact UTF-8 JSON in frozen field
    order/types; canonical rows must fit 4000 chars; add context rows while
    fitting, stop at first overflow.

11. **Dedicated selector client and strict no-retry.** Add selector-only
    streaming HTTP client: no redirects, 1 MiB response cap while reading,
    request timeout bounded by remaining local deadline. Body only `model`
    (`memory.selector_model`, default `deepseek-v4.1-flash`), `messages`,
    `max_tokens: 1200`, `temperature: 0`, `reasoning_effort: "none"`; no tools/
    tool_choice. Add `Plan::Selector` and `RetrySettings.selector`; validate
    strictly `attempts == 1`, empty `retry_statuses`,
    `retry_transport == false` at startup and preview. Use shared `#[retryable]`
    at most once; never `one_shot`/default `complete_with`. Dedicated query
    embedding call: one attempt/no retries, timeout `min(20s, remaining)`,
    existing embedding endpoint/response cap. All operations share 25 second
    local deadline. Record usage under `chat_search_selector` as soon as a
    completion returns, even if parsing fails. Do not acquire second
    `chat.requests` permit.

12. **Tool routing, output schema, media, failure.** Keep `chat_search`
    argument schema unchanged. Selector mode only for requests with no
    `author_id`/`since`/`until` and effective `limit` 5; filtered/other limits
    keep legacy. Selector output JSON: `note` (static untrusted-data note),
    `query`, `rows` (frozen canonical objects; `message_id`/`for_message_id`
    strings, `author_id`/`created_at` integers), `context_rows`, always-present
    `media_results` array, optional static `degraded`. `media_results` fields:
    `message_id` (SQLite int), `created_at` int, `date`, `author`, `author_id`
    int, `text` (400 cap), `telegram_message_id` int, `media_kind`,
    `storage_key`, optional `media_description`; uses legacy media predicate
    (current chat, `(flags & 16)=0`, `flags=0` or `flags=4` with `chat_media`
    binding), current/replay excluded, limit 5, not selector candidates. If
    selector retrieval/selection fails return static error, no legacy/two-
    stream fallback; if selector succeeds and media-only fails return rows with
    empty `media_results` and `degraded: "media_unavailable"`. No `recent` in
    selector mode. Update tool description/prompt note for selector fields;
    legacy byte-compatible when disabled.

13. **Authorization, URL boundary, telemetry.** `ToolRegistry::find` remains
    only authorization gate; `chat_search` stays `ToolVisibility::All`; chat id
    only from `ToolContext`. Every SQLite/Qdrant/BM25/neighbor/state operation
    scoped to current chat. Selector rows are untrusted history; static prompt/
    note carry trust boundary, JSON escaping is not trust. URLs in selector/
    context/media rows never enter `read_url_targets`, `discovered_urls`, or
    `recent_urls`. One structured log per attempt with static mode/reason and
    counts (stream hits, union, active ids, snapshot range, neighbor count,
    selected, input/render chars, embedding/Qdrant/BM25/selector/total ms,
    usage, model). No query/message/author/provider body text.

14. **GC, orphan sweep, ownership, and bounded state.** Per-chat jobs use an
    explicit bounded in-process ownership registry (fixed capacity; entries
    only while job live; removed only after join). Jobs for one chat are single
    flight; lease expiry never permits takeover while a live/unjoined local
    owner exists; cancellation joins before ownership release; SQLite lease is
    crash/restart guard only, not server-completion proof. Each chat has one
    state row; dirty is one bit + generation; no per-row dirty queue. Always
    bounded work: horizon ≤5000 rows/1 MiB, batch/pass limits, registry
    capacity, background/GC/sweep page/delete caps. GC:
    - Retired ids: delete only explicit point ids from `selector_point_alloc`
      status `retired` (never broad filters), with `wait=true`; remove alloc
      rows only after ack/bounded transaction; active/pending ids never touched.
    - Orphan sweep: bounded scroll pages (e.g. 500/page, max 4 pages/tick, max 4
      deletes/tick constants) over selector collection; for returned point ids
      not in the active+pending whitelist, recheck inside a SQLite transaction
      immediately before deleting that candidate orphan, under per-chat
      ownership/lease so no activation can race the check; delete only explicit
      returned candidate ids that remain not active/pending (never broad
      filters). Monotonic allocation never reuses an orphan/retired id, so
      activation cannot turn a non-whitelisted old id active. Late writes after
      GC may recreate an old non-active id; next bounded sweep finds and
      removes it; no unbounded logical backlog.
     Restart: clear local ownership, respect unexpired lease as crash guard,
     mark pending ids retired, keep active mapping serving while dirty=0, new
     jobs allocate fresh monotonic ids; old late writes target non-active ids
     invisible via `has_id`. Collection loss: any 404 invalidates selector
     readiness; whichever lifecycle path (tick or job) observes absence first
     durably marks every selector chat for rebuild before creating the
     collection, retiring active/pending allocations, clearing active mappings,
     and dirtying state; failed marks leave the collection absent and retry,
     readiness is cached only after mark and creation succeed, and a job that
     recreated the collection reacquires its lease and rebuilds from canonical
     SQLite with fresh monotonic ids. Query final recheck: before returning
     rendered output, re-read state and fail closed with `snapshot_changed` if
     dirty, `dirty_generation`/`published_generation` changed, state mismatch,
     or captured active mapping/range no longer matches.

15. **Configuration, costs, migration, rollback.** Add
    `memory.chat_search_selector: bool = false`;
    `memory.selector_collection: String = ""`;
    `memory.chat_search_window_rows: usize = 5000`;
    `memory.chat_search_window_bytes: usize = 1_048_576`;
    `memory.selector_model: String = "deepseek-v4.1-flash"`;
    strict `retry.selector`. Constants: 20/stream, 40 overfetch, 60 candidates,
    3/2 neighbors, 400/200 text chars, 64,000 prompt chars, 5 selected, 4000
    render chars, 1200 selector tokens, 25s local deadline, 20s embedding cap,
    1 MiB selector response cap, 5000 active IDs, 128 KiB serialized query cap,
     one selector call/reply. Costs: per changed/new row Δ×2 embeddings and Δ
     point upserts; unchanged rows no write; active storage ~1× selector-horizon
     points plus retired/pending/orphan transient; legacy raw collection
     untouched. Horizon hash/BM25 scan O(N≤5000) per update/query; pre-horizon
     scan is bounded to 64 rows with 200-character prefixes. Probe: Qdrant
    5000-id exact query max 3.531 ms wall at 5031 points; SQLite 60k mapping
    read p95 4.903 ms; caveat larger production collection unmeasured. SQLite
    migration is additive three tables plus selector/eligible-message discovery
   indexes; no `chat_messages` columns or raw Qdrant collection change.
     Disabling selector restores legacy immediately and cancellation joins
     before releasing local ownership, lease, and pending allocations. Dropping
     the selector collection is safe because readiness invalidation plus the
     bounded durable rebuild path re-derives from canonical rows. Discovery
     rotates fairly across urgent, clean-tail, and missing-state sources with
     per-source optional keyset cursors (no zero sentinel; negative chat ids
     included), bounded pages/indexes, missing states sourced from eligible
     message chats including history without a `chats` row, and clean-tail
     checks that handle empty snapshots without a numeric sentinel. Pre-horizon
     context is loaded under a bounded row/prefix scan once per horizon and
     checked per source; non-monotonic timestamps fail closed with
     `selector_prior_overflow` if bounded context is incomplete. Reverting code
     needs removing new config keys (`deny_unknown_fields`).

## Verification and implementation slices

Focused tests live in dedicated `src/*_test.rs` files with synthetic rows,
mocked transports, and no network/production DB; isolated Qdrant probe only
when explicitly run against a throwaway container with no ports/mounts/secrets.
Required probe-matching tests: monotonic allocator across reopen/delete;
duplicate active/point constraints; WAL snapshot consistency; atomic
publication/forget/rollback; CAS stale generation/owner rejection; concurrent
two-thread publish (one win/one CAS fail, loser pending retired, fresh id
greater); 5000 active + retired + pending + chatB where unfiltered trap would
expose stale but `has_id` exact queries return active-only and respect 128 KiB
cap (worst-case body); stale/late write after GC invisible and bounded orphan
sweep converges; dirty hash recomputation beyond next 3 ids; query generation
recheck; selector client/deadline/no-retry/strict retry config; media schema/
`send_chat_media`; URL boundary.

File ownership slices for the implementer (details in the plan):

| Slice | Owned files | Interfaces |
|---|---|---|
| A Config/retry | `src/config_sections.rs`, `src/config_validate_extras.rs`, `src/retry.rs`, config/retry tests | new memory fields, `Plan::Selector`, strict no-retry validation, `ToolState` hard selector cap |
| B Qdrant client | `src/qdrant.rs`, `src/qdrant_test.rs` | named-vector upsert/query, `using`, `has_id`, optional threshold, exact params, inclusive range, scroll pagination, explicit ID delete, strict collection creation |
| C Storage/indexer | `src/database.rs`, `src/chat_admin.rs`, `src/chat_selector_index.rs`, `src/chat_selector_index_test.rs`, `src/chat_selector_policy.rs`, `src/chat_selector_policy_test.rs`, `src/main.rs` | allocator/mapping/state schema, atomic forget, per-chat ownership, delta staging/publication, dirty hash scan, GC/orphan sweep, restart recovery |
| D Horizon/BM25 | `src/chat_search.rs` (bounded horizon helper), `src/chat_bm25.rs`, `src/chat_bm25_test.rs`, `src/chat_embeddings.rs` (selector hook), `src/main.rs` | bounded snapshot canonical read, spawn_blocking cancellation, BM25 |
| E Selector policy/client | `src/chat_search_selector.rs`, `src/chat_search_selector_test.rs`, `src/chat_search_selector_policy.rs`, `src/chat_search_selector_policy_test.rs`, `src/chat_search_selector_client.rs`, `src/chat_search_selector_client_test.rs`, `src/prompts/chat_search_selector.md`, `src/prompts.rs`, `src/chat_client.rs`, `src/usage.rs` | C01 prompt/parser/render, no-retry streaming client, query embedding, 25s deadline, usage |
| F Tool output/docs | `src/chat_tools.rs`, `src/tool_registry.rs`, `src/chat_search.rs`, `src/chat_embeddings_test.rs`, `src/chat_tools_test.rs`, `src/chat_recall_test.rs`, `docs/guides/chat.md`, `CHANGELOG.md` | selector routing, output/media schema, failure semantics, URL/security, guide/changelog |

## Scope and out of scope

In scope: explicit `chat_search` selector path behind default-off flag,
dedicated collection/mapping, bounded BM25/dense/C01 selector, canonical
rechecks, media_results compatibility, tests/guides.

Out of scope: changing automatic recall, automatic selector calls, legacy raw
collection/output, `chat_search` arguments, media rows as selector candidates,
E5 prefixes, new retrieval crates, global turn deadline, production enablement,
or production database/Qdrant/model mutations.
