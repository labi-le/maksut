# 035: Bounded author metadata membership for proactive recall

Date: 2026-12-23
Status: Accepted (explicit owner approval 2026-12-23; Option B backfill approved)

## Context

ADR 033 bounds proactive recall author metadata to the newest 2048 current-chat
rows plus one probe row. In the main chat `-1002045081420` the table has 17,422
rows by the incident point, with 10,994 canonical eligible user rows. The probe
therefore always trips and every turn logs `metadata_truncated`, disabling
author filters even though the newest window contains only 11 distinct authors.

Adding a fixed larger row window or scanning all eligible rows with `GROUP BY`
would weaken the reviewed examined-row bound. Reusing selector tables is not an
option either: `chat_selector_state` and `selector_active` exist only when
`memory.chat_search_selector` is enabled and ready, cap active ids at 5000,
apply a bounded horizon and exclude blank text. They cannot prove complete
author coverage for a chat. The canonical source of truth stays
`chat_messages`.

The current schema has no author lookup and no `UNIQUE(chat_id, message_id)`
constraint. `message_id` is nullable and duplicate non-null ids occur in the
live database. A proposal that assumes one row per Telegram `message_id`, or
that pushes `message_id <> current` into an indexed query, can silently skip an
unbounded number of duplicate rows. Any new lookup must fail closed when the
per-author probe cannot disambiguate current-message exclusion.

## Decision

This ADR supersedes ADR 033 decisions 7 and 11 and the author-metadata limits
for author lookup only. Dense/date retrieval, Qdrant filters, canonical row
rechecks and the 2 second retrieval deadline remain as in ADR 033.

1. Add a derived membership table that stores identities, never names:

   ```sql
   CREATE TABLE IF NOT EXISTS chat_authors (
     chat_id INTEGER NOT NULL,
     author_id INTEGER NOT NULL,
     PRIMARY KEY (chat_id, author_id)
   ) WITHOUT ROWID;
   ```

   `chat_messages` remains the only source for author names and eligibility.
   No `author_name`, latest row id or message id is cached in `chat_authors`.

2. Add one partial index over canonical eligible user rows:

   ```sql
   CREATE INDEX IF NOT EXISTS chat_messages_recall_authors
   ON chat_messages(chat_id, author_id, id)
   WHERE role = 'user' AND author_id > 0 AND flags = 0;
   ```

   Eligibility is exactly `role = 'user' AND author_id > 0 AND flags = 0`.
   `compacted_at`, text length and text content are not filters because the
   current recall metadata does not filter them. Lookup and trigger predicates
   repeat all three terms exactly so SQLite can use the partial index;
   backfill evaluates the same exact predicate per row while scanning the
   `(chat_id, id)` keyset through `chat_messages_chat_id`.

3. Maintain membership transactionally with narrow triggers on `chat_messages`:

   - `AFTER INSERT`: add `(chat_id, author_id)` with conflict-ignoring insert
     only when the new row is eligible.
   - `AFTER DELETE`: remove the old pair only when no eligible row remains for
     that `(chat_id, author_id)`.
   - `AFTER UPDATE OF flags, role, author_id, chat_id`: recompute the old and
     new pairs only when one of those eligibility or key columns changes.
     Scope the trigger to those columns so compaction updates of
     `compacted_at` and author-name-only changes do not run it. Use
     conflict-ignoring inserts and never make a trigger abort a canonical
     write.

   The trigger contract covers forget (`flags = flags | FLAG_FORGOTTEN`),
   inverse flag changes, role or id moves and deletes, even though production
   never deletes raw rows today.

4. Backfill existing databases once with bounded Option B maintenance
   keyset scans from `chat_messages` matching the exact eligibility predicate,
   with reconciled per-chat completion state and a global completion marker in
   `memory_meta`. Create triggers before migration inserts or otherwise include
   `migrate_chat_turns` rows in the backfill. Overlong names stay members;
   the lookup rejects them fail-closed. A partial or failed backfill retries
   safely and never leaves a chat claiming complete metadata.

5. Replace the author metadata scan with one bounded SQL statement. Read at
   most 2049 rows from `chat_authors` for the current chat, ordered by
   `(author_id)`. A 2049th row is an identity overflow and returns the
   incomplete lookup. For each selected membership row, fetch at most the
   newest two eligible canonical `chat_messages` rows through the partial
   index in the same statement, using correlated `ORDER BY id DESC LIMIT 1`
   and `ORDER BY id DESC LIMIT 1 OFFSET 1` subqueries. Do not use `GROUP BY`,
   `ROW_NUMBER()` or a per-author SQLx round trip over chat history.

6. Apply current-message exclusion in Rust after the bounded fetch:

   - if the newest row's `message_id` is absent or differs from the current
     Telegram message id, select it;
   - if the newest row matches the current id and the second row exists and
     differs, select the second;
   - if both fetched rows exist and both match the current id, fail closed:
     return incomplete with no authors and log `metadata_truncated` once;
   - if only one eligible row exists and it matches the current id, omit that
     author because no older eligible row exists.

   No lookup may assume unique `(chat_id, message_id)`, unique non-null
   `message_id`, or a constant number of skipped duplicate rows.

7. Enforce name and byte caps per selected distinct author, in this order:
   exclude current-message rows, reject and return incomplete if the selected
   name exceeds 128 bytes, add its byte length, and return incomplete when the
   cumulative total reaches 256 KiB (`>=`, preserving the current fail-closed
   boundary). With 2048 selected authors of 128 bytes each the total equals the
   cap. Current byte accounting charged every scanned eligible row, including
   repeated rows for one author; this decision charges one selected name per
   distinct author. Incomplete returns no authors and the existing one-time
   `metadata_truncated` warning; dense and date retrieval continue.

8. Write amplification is accepted with this narrow shape: an eligible user
   insert adds one partial-index entry and one membership conflict check;
   non-eligible inserts are pruned by trigger `WHEN`; forget adds one indexed
   existence check inside the existing forget transaction; compaction does not
   fire the trigger. `chat_authors` grows with distinct authors seen in a chat
   until all their eligible rows are flagged. A code rollback leaves the
   additive table, index and triggers in place; dropping them requires a
   separate migration.

## Migration cost and measurement

Creating the partial index scans `chat_messages` once and holds SQLite write
locks. The bounded Option B backfill scans `chat_messages` rows by
`(chat_id, id)` keyset once more across maintenance ticks. Neither cost is
hidden by the per-turn row bound.

Measure index creation, backfill and post-migration read latency on a
consistent read-only copy of the production database when one is safely
accessible, without mutating production: record `CREATE INDEX` time, backfill
time, row counts, database and WAL growth and post-migration read latency.

The approved rollout is **Option B, bounded maintenance backfill**: create the
table, partial index and triggers during schema setup, then backfill in bounded
chat/id keyset batches with per-chat persisted progress and completion markers.
Author filtering stays disabled (complete lookup false) for chats without a
completion marker or a completed global backfill marker; it is enabled only
after completion. New chats created after a completed global backfill are
covered by the always-installed triggers. Index creation remains a one-time
O(table) operation at schema setup and still needs a measured maintenance
window. Measuring or implementing on a copy does not mutate production. Running
the migration against production needs separate deployment approval under the
repository workflow.

## Out of scope

- Media download and TikTok failure classification.
- Qdrant collection, payload or canonical row query changes.
- Selector tables or selector indexing behavior.
- Caching author names, handles or latest message ids in `chat_authors`.
- Changing the 2 second retrieval deadline or the complete-or-disabled recall
  contract.

## Consequences

- Large chats keep automatic author filtering up to 2048 distinct canonical
  authors instead of degrading at 2048 total rows.
- Every turn reads at most 2049 membership rows and at most two indexed
  canonical rows per selected author in one SQL statement. `GROUP BY` and
  whole-history scans are not allowed.
- Duplicate current `message_id` rows fail closed to `metadata_truncated`
  instead of guessing an older name or scanning without a bound.
- `docs/guides/chat.md`, `docs/guides/security.md`, `docs/guides/layout.md`
  and the `CHANGELOG.md` Unreleased entry need updates with the implementation.
- Tests must cover trigger membership for inserts, deletes, updates, flag
  changes, role and id moves, and compaction; rename and forget fallback;
  current-message exclusion; duplicate non-null and NULL message ids;
  per-author name and byte caps; >2048 identity overflow; marker backfill
  idempotence and migration ordering; query-plan proof that the turn lookup
  uses the partial index with bounded work.

## Approval

Status: Accepted on 2026-12-23 by explicit owner decision. The approved scope is:

1. adding `chat_authors`, `chat_messages_recall_authors` and the narrow
   membership triggers;
2. Option B resumable per-chat keyset backfill with bounded rows, bytes and
   time per maintenance tick, persisted progress and completion markers;
3. per-distinct-author byte accounting and the fail-closed duplicate
   current-message rule;
4. updating the ADR 033 contract and related guides in the implementation
   change.

Production deployment remains a separate approval boundary.

## Implementation agreement (recorded before code)

1. Add `chat_authors` (`WITHOUT ROWID`, primary key `(chat_id, author_id)`),
   the partial index `chat_messages_recall_authors` with predicate
   `role = 'user' AND author_id > 0 AND flags = 0`, and narrow `AFTER INSERT`,
   `AFTER DELETE` and `AFTER UPDATE OF flags, role, author_id, chat_id`
   triggers in schema setup. `migrate_chat_turns` runs after triggers are
   installed and before the backfill, so migrated rows are covered by both
   paths; the supported invariant is membership completeness for migrated
   rows, not incidental ordering between the two covering paths.
2. Add a `chat_authors` maintenance module using `memory_meta` markers:
   per-chat key `chat_authors_backfill:chat:<chat_id>` (decimal last
   `chat_messages.id` while in progress, `done` after full scan), active chat
   key `chat_authors_backfill:active`, sweep cursor
   `chat_authors_backfill:cursor` (last completed chat id) and global
   completion marker `chat_authors_backfill:global = done`. Each batch selects
   rows by `(chat_id, id)` keyset, inserts eligible pairs with one
   conflict-ignoring batch statement in the same `BEGIN IMMEDIATE` transaction
   as its progress/completion/active marker, and is hard-bounded per tick by
   rows, estimated bytes and elapsed time including pool and lock waits.
   Connection-local SQLite busy timeout is scoped to the remaining tick and
   capped at 25 ms as a local lock-wait tightening; the outer async deadline
   still bounds return, and the connection is discarded safely on completion
   or cancellation. The async
   tick returns within this budget; a cancelled SQLite worker may finish its
   current bounded statement and connection close in the background, with the
   scoped connection discarded and locks released eventually. Completion and
   row/byte/chat counters merge only after `COMMIT` succeeds; a failed, busy
   or cancelled commit reports incomplete with no partial counters. Opening
   the database applies schema and migrations, then best-effort one bounded
   tick (deferring on failure); a background maintenance task continues ticks
   until the global marker is complete.
3. Readiness is fail-closed: a chat is complete only when its own marker is
   `done`, or when the global initial sweep is `done` and the chat has no
   marker (a chat created after the schema/triggers were installed). Any
   progress or unmarked pre-sweep chat returns an incomplete lookup and
   disables author filtering. Completion markers are written only in the same
   transaction that exhausts the chat scan; partial or failed backfill retries
   idempotently from the persisted keyset and never claims readiness.
4. Replace the per-turn metadata scan with one bounded SQL statement over at
   most 2049 `chat_authors` rows ordered by `author_id` (2049 rows is identity
   overflow), reading the newest two eligible canonical rows per author from
   `chat_messages` through `chat_messages_recall_authors` using correlated
   `ORDER BY id DESC LIMIT 1` and `LIMIT 1 OFFSET 1` probes. Apply the
   current-message rule in Rust, fail closed on duplicate current-message rows
   (newest two both matching), accept NULL/different `message_id`, reject a
   selected name over 128 bytes, add one selected name per distinct author and
   fail closed when cumulative bytes reach 256 KiB (`>=`). Overlong names stay
   in `chat_authors`; exit paths return no partial authors and the caller logs
   `metadata_truncated` once.
5. Add dedicated tests in a new `src/chat_authors_test.rs` plus updated recall
   tests for >2048 messages/few authors, trigger inserts/deletes/flag/role/id
   and chat moves plus compaction, rename/forget/current/NULL/duplicate
   message-id rules, 2048/2049 identity cap, 128-byte SQL-guard and 256 KiB
   cumulative caps, empty/new chats, legacy migration membership coverage,
   done-chat readability while global completion is pending, exact mixed-row
   byte budget, restart and idempotent resume, committed-only counters and
   failed-COMMIT/cancellation cleanup, bounded concurrent backfill/writes,
   and `EXPLAIN QUERY PLAN` proof that lookup uses the partial index and
   membership primary key without `GROUP BY`/`ROW_NUMBER` or unbounded scans.
6. Update ADR 033 decisions 7/11 and limits to record the superseding author
   lookup contract, update `docs/guides/chat.md`, `docs/guides/security.md`,
   `docs/guides/layout.md`, and add one user-visible `CHANGELOG.md` Unreleased
   entry without overwriting the existing proactive-recall entry. No permission,
   timeout, compaction, selector, Qdrant, media, or production-mutation changes.
7. Verify with the smallest relevant `cargo-slot cargo test` filters, then
   `cargo-slot cargo clippy --bin maksut` and
   `cargo-slot cargo fmt -- --check`; run mutation proof only from a temporary
   `git archive` export with an isolated build cache. Record files, checks,
   measurements (or safe-access limitation) and remaining risks in
   `/tmp/author-membership-implementation-report.md`.
