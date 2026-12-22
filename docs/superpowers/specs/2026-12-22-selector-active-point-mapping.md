# Selector active point-ID mapping alternative (decision analysis)

Date: 2026-12-22
Status: Adopted into ADR 034 (active point mapping); decision analysis retained;
implementation not started

This note compares a bounded alternative to the whole-epoch staging design in
ADR 034. The whole-epoch design is held, not selected: copying/upserting all
snapshot points on each update is unacceptable for frequent updates.

## Proposal

Keep the dedicated selector collection and its two named vectors
(`singleton`, `context`), but give every written row version a unique immutable
Qdrant point id and keep the canonical active point-id set in SQLite.

### Persistent allocation and active mapping

- Add a persisted monotonic point-id allocator (SQLite row with
  `AUTOINCREMENT`/sequence semantics, never reset or reused across restart).
  Point ids are Qdrant integer ids; every allocated id is recorded before any
  Qdrant write with `chat_id`, `message_id` (SQLite row id), status
  (`pending`, `active`, `retired`), `singleton_sha256`, `window_sha256`, and
  timestamps.
- Add `selector_active(chat_id, message_id, point_id, ...)` as the canonical
  active mapping, with a uniqueness constraint of one active row per
  `(chat_id, message_id)`. Unchanged rows keep their existing active point id;
  changed/new rows receive a new unique point id.
- Add `selector_retired(chat_id, point_id, retired_at)` (or status in the
  allocation table) for explicit GC; retired ids are never reused.
- Extend `chat_selector_state` with `published_generation`,
  `dirty_generation`, `dirty`, `snapshot_min_id`, `snapshot_max_id`,
  `snapshot_ready`, and per-chat ownership/lease fields. Publication increments
  `published_generation` and updates the active mapping in one SQLite
  transaction.

### Write path: O(delta), no full snapshot copy

1. The per-chat indexer owns the chat for the whole job (bounded in-process
   ownership registry plus SQLite crash guard; lease expiry never permits
   takeover while a local owner is live or unjoined; cancellation joins before
   release).
2. It reads a bounded horizon (≤5000 eligible rows / 1 MiB) canonically and
   computes singleton/window hashes for every candidate row. This is the same
   bounded scan as before; no full snapshot is written.
3. Only changed/new rows (Δ) receive freshly allocated unique point ids and
   both embeddings (`singleton` and `context`); both named vectors are always
   written to each new point id.
4. Upsert those Δ points with `wait=true`. Stale writes from an old job can
   only target old unique ids, never an active id.
5. In one SQLite transaction, verify the observed `dirty_generation` and
   ownership, then update `selector_active` for the Δ changed/new rows and
   removed rows, insert old active ids into the retired set, update snapshot
   bounds and `published_generation`, and clear `dirty`/pending staging state.
   A query before commit sees the old active mapping and old points (which are
   not collected until after commit); a query after commit sees the new mapping
   and already-acknowledged new points.
6. GC deletes only explicit retired point ids (bounded batches, `wait=true`)
   after publication; it never issues a broad `index_epoch <` or range delete
   that could hit active or pending ids. An in-flight query that captured the
   old mapping fails the final generation recheck (`snapshot_changed`) if
   publication occurred, including if GC removed old points mid-query.

### Query path: same active id set for both streams and BM25

- Read state, active mapping, and canonical eligible rows in one SQLite read
  transaction so the active id list, snapshot bounds, and canonical rows are a
  consistent snapshot. A publication or forget commits atomically against that
  snapshot.
- The active point-id set is at most the horizon cap (5000 ids). Serialize it
  as Qdrant `has_id` in a mandatory filter; pass the same id set to both
  `singleton` and `context` named-vector queries, plus mandatory chat/model/
  index/policy filters and no score threshold. BM25 scores the same canonical
  rows selected by the active mapping (same message ids), not a separate
  expanded corpus.
- Qdrant official filtering documentation confirms `has_id` is supported in
  point query and scroll filters (checked read-only through official docs;
  no Qdrant writes). A 5000-id JSON array is about 100 KB (worst-case 20-digit
  ids + commas), plus a 384-dimensional query vector (~5-8 KB JSON). Pin
  `MAX_ACTIVE_IDS = 5000` and a serialized filter/query byte cap of 128 KiB;
  fail closed with a static reason if a selected active set would exceed the
  cap rather than silently trimming it. Qdrant strict-mode
  `condition_max_size` is not enabled; do not enable it below the cap.
- Canonical SQLite recheck still rebuilds text/author/time and drops any stale
  or ineligible candidate. Before returning the rendered selector block,
  re-read state and fail closed if `dirty != 0`, `dirty_generation` or
  `published_generation` changed, state/collection/policy mismatched, or the
  active mapping no longer matches the captured snapshot.

### Atomic forget activation

`forget_chat_message` runs the message update plus, in one SQLite transaction:
increment `dirty_generation`, set `dirty = 1`, remove the forgotten row's
active mapping immediately, and retire its point id. Queries for that chat fail
closed while dirty. The next dirty pass scans the bounded horizon, recomputes
window hashes, and allocates/upserts new point ids only for rows whose window
actually changed; unaffected rows keep their active ids. Publication clears
dirty atomically.

### Restart and orphan handling

- Point ids are allocated persistently and never reused after restart. Pending
  ids are known in SQLite; restart resumes a pending staging attempt only when
  chat/collection/model/policy and `dirty_generation` match, otherwise marks
  pending ids retired and lets the job allocate fresh ids.
- Old in-flight writes target only old unique ids that are not in the active
  mapping; the `has_id` query filter makes them invisible. A late write after
  explicit GC can recreate a non-active point in Qdrant. Prevent an unbounded
  orphan backlog with a bounded periodic reconciliation sweep: scroll selector
  points for a chat in bounded pages, compare point ids against active and
  pending ids, and delete only returned ids that are neither active nor pending
  (explicit id delete, never a broad range filter). Cap sweep work per tick and
  keep active/pending ids protected. This sweep is a maintenance requirement,
  not a correctness dependency; query safety comes from the active `has_id`
  filter and final generation recheck.

## Comparison with whole-epoch staging

| Aspect | Whole epoch (ADR 034) | Active point-id mapping |
|---|---|---|
| Embeddings per update | Δ×2 | Δ×2 |
| Qdrant upserts per update | N (copy all unchanged + new) | Δ only |
| Qdrant read/copy per update | ~N×2 vectors via scroll | None for unchanged |
| Snapshot storage | ~2× during staging + obsolete epochs | ~1× active + retired/pending until GC |
| Full 5000-row update cost | ~N upserts, ~15-40 MB I/O, ~52 ticks at 96/tick | Δ upserts; plus bounded O(N) local hash/BM25 scan (~71 ms Python in-memory feasibility, not Rust proof) |
| Freshness | new epoch after full staging | small delta publish as soon as Δ points ack |
| Failure fencing | epoch-tagged ids + query epoch filter | unique ids + active-id `has_id` filter |
| Complexity | staged epochs, target persistence, full clone | allocator, active mapping, retired set, orphan sweep, large `has_id` filter |

The active mapping is O(delta) in Qdrant writes and avoids the 104-minute full
copy for a small update. It still pays the bounded O(N) horizon hash/BM25 scan
on updates/queries, adds persistent mapping/allocation/GC tables, and makes
every selector query carry up to 5000 point ids in `has_id`. That is a real
request-size and filter-performance cost, but it is bounded and should be
measured before approval.

## Feasibility blockers to resolve before implementation

1. **`has_id` latency at 5000 ids:** official docs confirm support; no
   production benchmark has measured query latency with a 5000-id filter plus
   exact search on growing collection sizes. Read-only benchmark/prototype is
   required. If it is too slow, reduce the horizon or consider a different
   mapping/filter representation.
2. **Request/payload byte cap:** 5000 ids fit ~100 KB; pin 128 KiB and fail
   closed on overflow. Confirm Qdrant's deployed request limits and timeouts
   under that body size.
3. **Mapping read consistency:** state, active mapping, and canonical rows must
   be read in one SQLite read transaction (or equivalent versioned mapping
   read). Separate autocommit SELECTs can mix generations.
4. **Atomic publication and forget:** publication/forget must update state,
   mapping, retired ids, and generations in one SQLite transaction; Qdrant
   writes must be acknowledged before publication. Queries fail closed while
   dirty and recheck generation before return.
5. **Orphan backlog:** explicit retired-id GC handles known retired ids; late
   writes after GC need the bounded reconciliation sweep. Its throughput must
   keep up with churn or the backlog is not bounded.
6. **Restart/pending recovery:** persisted allocation/pending status and
   single-flight ownership are required; no point id may be reused after
   restart.
7. **SQLite mapping scale:** per-chat active mapping is bounded by the horizon
   (≤5000 rows); query joins/indexes must be checked for latency with many
   chats. No unbounded per-chat in-memory map.

## Recommendation

The active point-ID mapping is practical enough to investigate and is much
more reasonable than whole-epoch staging for frequent updates. It is not yet
approved: the official `has_id` support is confirmed, but 5000-id filter cost
and request-size behavior, SQLite mapping transaction design, and orphan-sweep
bound must be validated before this replaces the held ADR 034 variant. No code,
Qdrant write, schema migration, or production change was made.
