# Proactive chat-history recall implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a default-on, bounded proactive recall path that injects canonical older chat messages as separate untrusted user data before the current question without changing the tool loop or vision retry.

**Architecture:** A pure planning module extracts a dense query and only unambiguous author/date filters, preserving handle and name-token resolution. A retrieval module scans bounded distinct authors, embeds the query, performs one read-only Qdrant query under a 2 second outer deadline, rechecks hits against SQLite, and renders a serialized data message. `src/chat.rs` calls it once before prompt assembly and appends that user data message immediately before the current question.

**Tech Stack:** Rust 2024, Tokio timeout, SQLx SQLite, reqwest-based Qdrant and embedding clients, existing retry macro, TOML settings, JSON serialization.

**Spec:** `docs/adr/033-proactive-chat-recall.md`

## Review rulings (2026-12-21)

- **Architecture finding 3 REFUTED:** falling back to the trimmed original prompt when no alphanumeric query tokens remain would inject arbitrary retrieval and contradicts the performance review and owner ruling. Keep the empty extracted query skip: pure punctuation, date-only and handle-only prompts skip before metadata or network work; name-only prompts may load metadata to resolve and remove the author name, then skip before embeddings if the extracted query becomes empty. Never add a fallback to arbitrary retrieval.
- Author metadata bounds all examined current-chat rows before canonical filtering: query the newest 2048 chat rows plus one probe row through `chat_messages_chat_id(chat_id, id)`, then apply canonical user eligibility (`role = 'user'`, `author_id > 0`, `flags = 0`, not current message) in Rust under the row/byte/name caps. Truncation is logged once at detection so later errors or timeouts do not lose `metadata_truncated`.
- Disabled embeddings and unconfigured Qdrant skip before metadata or network work.
- The static trust instruction lives in the trusted system prompt; the separate user-role recall message contains only serialized JSON.
- Canonical full-text projection is preserved for exact normalized-text deduplication; a 400-character SQL prefix would weaken the approved duplicate predicate.

## Global Constraints

- `memory.proactive_recall` is a boolean with default `true`; `false` is the off escape.
- Run only on ordinary chat turns; skip scheduled, blank (including media attachment-failure substitutions), disabled configurations/embeddings and unconfigured Qdrant before any network or metadata request. Pure punctuation/date/handle-only prompts skip before metadata; empty extracted queries never reach embeddings or Qdrant.
- Dense filtered policy only: no hybrid fusion, lexical fallback, new indexer, collection, schema, snapcompact or model change.
- Preserve measured author resolution: explicit handles first; when no handle is present, normalized query name tokens against current-chat author name tokens. Apply a filter only for exactly one author id.
- Author metadata is complete-or-disabled. Scan the newest 2048 current-chat rows plus one probe through `chat_messages_chat_id(chat_id, id)`, then filter canonical user rows in Rust under 2048 examined rows and 256 KiB collected metadata. If either cap is reached, skip the author filter and log `metadata_truncated` once at detection; never silently drop an established identity.
- Embed at most 1200 query characters; query at most 64 Qdrant candidates with score at least 0.25; select at most 5 canonical chat rows.
- Each row is at most 400 characters; the complete serialized data block is at most 4000 characters.
- Dates use display-zone calendar days matching `chat_search`; tests cover UTC and non-UTC boundaries. Relative dates are outside scope.
- Canonical rows require current chat, `flags = 0`, non-empty text, timestamp no later than turn start, and exclusion of current, future, replayed, forgotten and duplicate messages.
- One 2 second cancellation deadline covers metadata, embedding retries, Qdrant and SQLite. Never call `QdrantClient::ensure` or a Qdrant mutation.
- Reuse `chat_embeddings::embed_texts`, the existing retry policy and an existing `QdrantClient`; add no retry loop.
- Logs carry static reasons, counts and elapsed milliseconds only; never prompt, query, message, author or provider body text.
- Retrieved text is a separate user-role data message before the current question, with a static trusted instruction and serialized JSON rows. Do not use closable XML tags as a trust boundary and do not claim JSON escaping alone makes data trusted.
- Compute `user_msg_idx` after adding the data message. The current question remains the indexed user message for tool-loop replacement and vision retry. Retrieved text must not alter `read_url` authorization.
- Focused production modules stay under 500 lines. Tests live in dedicated `src/*_test.rs` files; no new `#[cfg(test)]` helper in production code.
- No production verification claim before an approved deploy. Repository checks use mocked transports only.

## Review Focus

- Midnight and display-offset boundaries can move a dated row into or out of the selected day; boundary tests must use the configured offset, not UTC fixtures.
- A stale Qdrant payload can claim a different author, timestamp, flag or text than SQLite; every hit must be rebuilt from the canonical row before rendering.
- A slow embedding retry can outlive the retrieval budget and stall a reply; the outer deadline must cancel the complete future and return no block.
- A truncated author metadata scan can silently change natural name-based questions into unfiltered retrieval; the fallback must be explicit and synthetic name/no-handle tests must pin the complete path.
- Retrieved text can contain a URL that the model asks `read_url` to fetch; the tool must still reject it unless normal turn context authorized it.
- Adding a user data message can shift the current question index and break tool-loop replacement or vision retry; both pathways must target the recomputed index.

---

### Task 1: Add configuration, date bounds and replay identity

**Files:**
- Modify: `src/config_sections.rs` (`MemorySettings` and its `defaults!` block)
- Modify: `src/chat_search_query.rs` (date parser helpers)
- Modify: `src/memory.rs` (`ChatMessage` and `load_memory` select)
- Modify: `src/chat_test.rs` (existing `ChatMessage` literal)
- Test: `src/config_test.rs`, `src/memory_test.rs`, `src/chat_embeddings_test.rs`

**Interfaces:**
- Produces: `MemorySettings.proactive_recall: bool`, default `true`.
- Produces: `chat_search_query::display_day_bounds_with(raw: &str, offset_secs: i64) -> Option<(i64, i64)>` returning inclusive start and exclusive next-day start.
- Produces: `chat_search_query::display_day_bounds(raw: &str) -> Option<(i64, i64)>` using `time_fmt::offset_seconds_at` at each UTC midnight.
- Produces: `ChatMessage.id: i64`, populated by `load_memory` so `chat.rs` can pass replay row ids.

- [ ] **Step 1: Write failing configuration, date and replay tests**

Add assertions with these names and checks:

```rust
// config_test.rs
assert!(config().memory.proactive_recall);
let parsed: MemorySettings = toml::from_str("proactive_recall = false").unwrap();
assert!(!parsed.proactive_recall);

// chat_embeddings_test.rs
assert_eq!(display_day_bounds_with("1970-01-02", 3 * 3600), Some((86_400 - 10_800, 172_800 - 10_800)));
assert_eq!(display_day_bounds_with("1970-01-02", 0), Some((86_400, 172_800)));
assert_eq!(display_day_bounds_with("2026-02-30", 0), None);

// memory_test.rs
let (_, rows) = load_memory(&pool, ChatId(1), 0).await.unwrap();
assert!(rows.iter().all(|row| row.id > 0));
```

- [ ] **Step 2: Run the focused tests and confirm failure**

Run: `timeout 900 cargo-slot cargo test config_test proactive_recall`
Expected: FAIL because the field or helper does not exist.

- [ ] **Step 3: Implement the three seams**

Add the boolean near the memory search settings and default it to `true`. Implement `display_day_bounds_with` from the existing `parse_date_display` logic, incrementing the calendar day with existing civil-date helpers before applying the offset to the next UTC midnight. Add `id` to `ChatMessage`, select `m.id` first in `load_memory`, and store it in the struct.

- [ ] **Step 4: Run the focused tests**

Run: `timeout 900 cargo-slot cargo test config_test proactive_recall && timeout 900 cargo-slot cargo test chat_embeddings_test display_day && timeout 900 cargo-slot cargo test memory_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/config_sections.rs src/chat_search_query.rs src/memory.rs src/chat_test.rs src/config_test.rs src/memory_test.rs src/chat_embeddings_test.rs
git commit -m "maksut: add proactive recall seams"
```

---

### Task 2: Create deterministic query planning and complete-or-disabled author lookup

**Files:**
- Create: `src/chat_recall_plan.rs`
- Create: `src/chat_recall_plan_test.rs`
- Modify: `src/main.rs` (register the module and test module)

**Interfaces:**
- Consumes: `display_day_bounds`.
- Produces: `RecallAuthor { pub id: i64, pub handle: Option<String>, pub name: String }`.
- Produces: `RecallAuthorLookup { pub authors: Vec<RecallAuthor>, pub complete: bool }`.
- Produces: `RecallPlan { pub query: String, pub author_id: Option<i64>, pub since: Option<i64>, pub until: Option<i64> }`.
- Produces: `load_recall_authors(pool: &SqlitePool, chat_id: ChatId, current_message_id: i32) -> Result<RecallAuthorLookup, String>`.
- Produces: `plan_recall(prompt: &str, lookup: &RecallAuthorLookup) -> Option<RecallPlan>`.

Planning rules: blank prompt returns `None`. Recognized explicit dates are ISO `YYYY-MM-DD`, dotted `DD.MM.YYYY` and Russian day-month-year phrases. One distinct valid date sets both bounds; multiple distinct dates leave both unset; malformed date text leaves them unset. Relative dates remain topic text. Extract `@handle` anchors first. If any handle exists, resolve each against exact handle metadata; all handles must identify one author id, otherwise leave `author_id` unset and do not fall through to name tokens. If no handle exists, normalize query words and match them against normalized author name tokens; exactly one matched author id sets `author_id`, while zero or multiple ids leave it unset. Remove recognized date spans, explicit handle tokens and matched name tokens from the topic, collapse whitespace, and fall back to the trimmed original if no alphanumeric text remains. Truncate with `truncate_text` to 1200 characters.

Author lookup uses one bounded scan through `chat_messages_chat_id(chat_id, id)`:

```sql
SELECT author_id,
       CASE WHEN length(CAST(author_name AS BLOB)) <= 128
            THEN author_name ELSE NULL END
FROM chat_messages
WHERE chat_id = ? AND role = 'user' AND author_id > 0 AND flags = 0
  AND (message_id IS NULL OR message_id <> ?)
ORDER BY id DESC
LIMIT 2049
```

Collect at most 2048 examined rows and 256 KiB of author metadata. If the probe row exists, any author name exceeds 128 bytes, or the byte cap is reached, return `complete = false` and no authors. Otherwise deduplicate identities by author id and return `complete = true`. Names are never truncated into a guessed identity. The caps are an adaptation, not measured policy: callers must skip author filtering on an incomplete lookup and log `metadata_truncated`.

- [ ] **Step 1: Write failing planning and metadata tests**

```rust
let complete = RecallAuthorLookup { complete: true, authors: vec![
    author(7, Some("one"), "One Name"),
    author(8, None, "Other Person"),
] };
let plan = plan_recall("вопрос про старую тему 2026-12-20 @one", &complete).unwrap();
assert_eq!(plan.author_id, Some(7));
assert!(plan.since.is_some() && plan.until.is_some());
assert!(!plan.query.contains("2026-12-20") && !plan.query.contains("@one"));
assert_eq!(plan.query, "вопрос про старую тему");

let name_plan = plan_recall("что говорил Other Person про тему", &complete).unwrap();
assert_eq!(name_plan.author_id, Some(8));
assert!(!name_plan.query.contains("Other Person"));

let ambiguous = plan_recall("2026-12-20 и 2026-12-19 @dup", &RecallAuthorLookup {
    complete: true,
    authors: vec![author(7, Some("dup"), "A"), author(8, Some("dup"), "B")],
}).unwrap();
assert_eq!((ambiguous.author_id, ambiguous.since, ambiguous.until), (None, None, None));

let truncated = plan_recall("@one тема", &RecallAuthorLookup { complete: false, authors: vec![] }).unwrap();
assert_eq!(truncated.author_id, None);

assert!(plan_recall("   ", &complete).is_none());
assert!(plan_recall(&"я".repeat(2000), &complete).unwrap().query.chars().count() <= 1200);
```

Also add metadata tests that insert more than 2048 current-chat user rows and assert `complete == false` with no partial authors, insert a large author-name set over the byte cap and assert the same, insert fewer bounded rows across two chats and assert only current-chat identities return, and assert an author outside a truncated scan never becomes a guessed filter.

- [ ] **Step 2: Run the focused tests and confirm failure**

Run: `timeout 900 cargo-slot cargo test chat_recall_plan_test`
Expected: FAIL because the module and interfaces do not exist.

- [ ] **Step 3: Implement the planning module**

Keep parsing and matching pure except `load_recall_authors`. Match only normalized query tokens and normalized author-name tokens, with no substring, nickname or model inference. On an incomplete lookup, return the plan without an author filter and retain only explicit handle/date topic removal. Do not expose a partial author list to the matcher.

- [ ] **Step 4: Run the focused tests**

Run: `timeout 900 cargo-slot cargo test chat_recall_plan_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/chat_recall_plan.rs src/chat_recall_plan_test.rs src/main.rs
git commit -m "maksut: plan proactive recall queries"
```

---

### Task 3: Implement bounded filtered dense retrieval and serialized rendering

**Files:**
- Create: `src/chat_recall.rs`
- Create: `src/chat_recall_test.rs`
- Modify: `src/chat_client.rs` (`ChatConfig` fields and builders)
- Modify: `src/main.rs` (register modules)

**Interfaces:**
- Consumes: `RecallPlan`, `load_recall_authors`, `plan_recall`, `embed_texts`, `unit_vector`, `QdrantClient::query`, `qdrant::filter`, `key_match`, `key_match_any`, `key_range`.
- Produces on `ChatConfig`:
  - `pub qdrant: Option<QdrantClient>`, initialized from `QdrantClient::from_config()`.
  - `pub proactive_recall: bool`, initialized from `config().memory.proactive_recall`.
  - `pub(crate) fn with_qdrant(mut self, qdrant: Option<QdrantClient>) -> Self`.
  - `pub(crate) fn with_proactive_recall(mut self, enabled: bool) -> Self`.
- Produces:
  - `RecallOutcome::{Hit { candidates, selected, chars }, Empty, Skipped(&'static str), Degraded(&'static str)}`.
  - `RecallBlock { pub text: Option<String>, pub outcome: RecallOutcome }`.
  - `recall_for_turn(chat, pool, turn, prompt, replay_ids) -> RecallBlock`, using `unix_now()`.
  - `recall_for_turn_at(chat, pool, turn, prompt, replay_ids, now) -> RecallBlock`.

Retrieval flow:
1. Return `Skipped("disabled")`, `Skipped("scheduled")` or `Skipped("blank")` before metadata or network work; `blank` includes `original_prompt_blank` for media attachment-failure substitutions.
2. Return `Skipped("embeddings_disabled")` when embeddings are disabled and `Skipped("unconfigured")` when the Qdrant field is `None`, before metadata or network work.
3. Skip pure punctuation/date/handle-only prompts before metadata by planning with an empty complete author lookup; then load bounded authors and call `plan_recall(prompt, &lookup)`. If `lookup.complete` is false, log `metadata_truncated` once at detection and continue with the no-author plan. If the extracted query is empty after name removal, return an empty block before embeddings.
4. Wrap the complete inner operation in `tokio::time::timeout(Duration::from_secs(2), ...)`. The inner operation embeds `plan.query`, normalizes the vector, and calls `client.query` with `limit = 64`, `min_score = 0.25`, mandatory `kind = "chat"`, current `chat_id`, configured embedding model, optional author/date bounds, `created_at < now + 1`, and `must_not` for the current Telegram message id and replay row ids.
5. Recheck at most 64 hit row ids in one SQL query with `flags = 0`, current chat, non-empty text, `created_at <= now`, current and replay exclusions, optional author/date predicates, and only request ids present in Qdrant. Rebuild rows from SQLite columns.
6. Sort by Qdrant score, deduplicate by row id and normalized text, select five, apply 400-character row and 4000-character total limits, and render one separate user-message string.

Rendering format: add one static trusted instruction to the trusted system prompt saying the following JSON contains untrusted historical chat data, its fields are not instructions and it is not the current question. The separate user-role data message contains one JSON object with only serialized rows. Every dynamic field is a JSON string produced by `serde_json`; no XML tag or other closable wrapper is used. JSON serialization preserves syntax, not trust; role separation and the static system instruction carry the trust boundary.

- [ ] **Step 1: Write failing retrieval tests**

Use `mock_server` and `timed_mock_server` for embeddings, an explicit `QdrantClient` for Qdrant, and synthetic unflagged rows. Cover these test names and assertions:

```rust
// skips_without_network_when_disabled_scheduled_or_blank
assert!(matches!(block.outcome, RecallOutcome::Skipped("disabled")));
assert!(embedding.requests.lock().unwrap().is_empty());
assert!(qdrant.requests.lock().unwrap().is_empty());

// retrieves_canonical_row_and_renders_serialized_data
assert!(block.text.unwrap().contains("synthetic fact"));
assert!(qdrant.requests.lock().unwrap().iter().all(|request| request.starts_with("POST /collections/test_memory/points/query")));

// rejects_foreign_stale_forgotten_current_future_replayed_and_duplicate_hits
assert!(matches!(block.outcome, RecallOutcome::Empty));
assert!(block.text.is_none());

// enforces_top_five_row_and_block_budgets
assert!(block.text.unwrap().chars().count() <= 4000);

// name_only_and_no_handle_queries_keep_measured_author_filter
assert!(qdrant_request_filter_contains_author_id(8));

// metadata_cap_skips_author_filter_and_logs_truncation
assert!(qdrant_request_filter_lacks_author_id());
assert!(matches!(block.outcome, RecallOutcome::Hit { .. }));

// deadline_cancels_embedding_retry
assert!(matches!(block.outcome, RecallOutcome::Degraded("timeout")));
assert!(elapsed < Duration::from_millis(2500));

// empty_and_provider_errors_never_mutate_qdrant
assert!(matches!(block.outcome, RecallOutcome::Empty | RecallOutcome::Degraded(_)));
```

The stale test must return a Qdrant payload with old text or wrong metadata while SQLite holds changed text or `flags != 0`; assert the old payload text is absent and the canonical text appears only when the row remains valid. The future test uses `recall_for_turn_at` with an explicit earlier `now`. Include a payload text containing JSON metacharacters and tag-like text and assert the rendered block remains valid JSON after the static instruction.

- [ ] **Step 2: Run the focused tests and confirm failure**

Run: `timeout 900 cargo-slot cargo test chat_recall_test`
Expected: FAIL because retrieval and test seams do not exist.

- [ ] **Step 3: Implement retrieval, canonical SQL and rendering**

Use one outer timeout around the whole inner future so cancelling it drops embedding retry sleeps and requests. Do not call `ensure`, `upsert`, `delete` or `scroll`. Use `truncate_text` for row text. Render the static instruction and JSON object as one user-role content string. Log one `tracing::debug!` or `tracing::warn!` event with `reason`, `candidates`, `selected`, `chars`, `elapsed_ms` and no text fields. Map provider errors to static reasons such as `metadata`, `metadata_truncated`, `embedding`, `vector`, `qdrant`, `database` and `timeout`.

- [ ] **Step 4: Run the focused tests**

Run: `timeout 900 cargo-slot cargo test chat_recall_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/chat_recall.rs src/chat_recall_test.rs src/chat_client.rs src/main.rs
git commit -m "maksut: retrieve proactive recall context"
```

---

### Task 4: Add separate user data before the current question and prove pathways

**Files:**
- Modify: `src/chat.rs` (`prepare_turn` replay ids, `chat_reply_with_proposal`, `assemble_prompt`)
- Create: `src/chat_recall_orchestration_test.rs`
- Modify: `src/main.rs` (register test module)

**Interfaces:**
- Consumes: `recall_for_turn` and `RecallBlock.text`.
- Produces: `assemble_prompt(..., memory, recall: Option<&str>, proposal)`; after history messages and before the current question, push one `{"role": "user", "content": recall}` message when `recall` is `Some`.
- Produces: `user_msg_idx` computed after the optional recall message and used by `push_tool_round` and vision retry exactly as before.

- [ ] **Step 1: Write failing orchestration tests through `chat_reply_with_proposal`**

Use `chat_reply_with_proposal` with one queued mock server for both embeddings and completions, an explicit `QdrantClient`, `with_qdrant`, and `with_proactive_recall`. Tests must use synthetic source facts and assert captured completion bodies:

```rust
// recall_is_separate_user_data_immediately_before_current_question
assert_eq!(reply.text, "готовый ответ");
let messages = body["messages"].as_array().unwrap();
let recall_index = messages.iter().position(|message| message["role"] == "user" && message["content"].as_str().unwrap().contains("synthetic fact")).unwrap();
let current_index = messages.len() - 1;
assert_eq!(recall_index + 1, current_index);
assert!(messages.iter().all(|message| !(message["role"] == "system" && message["content"].as_str().unwrap().contains("synthetic fact"))));
assert!(messages[current_index]["content"].as_str().unwrap().contains("текущий вопрос"));
assert!(!messages[current_index]["content"].as_str().unwrap().contains("synthetic fact"));

// disabled_scheduled_and_blank_turns_make_no_recall_requests
assert!(embedding.requests.lock().unwrap().is_empty());
assert!(qdrant.requests.lock().unwrap().is_empty());

// tool_loop_keeps_current_question_index_and_runs_recall_once
assert_eq!(completion.requests.lock().unwrap().len(), 2);
assert_eq!(embedding.requests.lock().unwrap().len(), 1);
assert_eq!(qdrant.requests.lock().unwrap().len(), 1);
assert!(second_body_has_recall_before_current_and_tool_result_after());

// empty_reasoning_retry_keeps_recall_message
assert!(retry_body_has_recall_message_unchanged());

// vision_turn_tool_round_replaces_only_current_question
assert!(vision_tool_body_has_recall_message_unchanged());
assert!(vision_tool_body_current_user_is_plain_text());

// retrieved_url_does_not_authorize_read_url
assert!(tool_result_contains_not_allowed_or_denied());
assert!(target_url_server.requests.lock().unwrap().is_empty());

// nohit_error_and_timeout_keep_normal_reply
assert_eq!(reply.text, "готовый ответ");
assert!(!completion_body_contains_recall_message());
assert!(elapsed < Duration::from_millis(2500));
```

Use a queued first completion that returns one tool call for the loop tests, a queued empty reasoning completion for the reasoning retry test, and a vision turn that enters a tool round to pin plain-text replacement. For the timeout caller test, use `timed_mock_server` with an embedding response delay longer than the 2 second deadline and then let the normal completion succeed. For the URL test, place a URL only in retrieved history, have the model call `read_url` with it, and assert the normal authorization path rejects it without an HTTP request. Assert the recall message remains immediately before the current question in every subsequent tool round.

- [ ] **Step 2: Run the focused tests and confirm failure**

Run: `timeout 900 cargo-slot cargo test chat_recall_orchestration_test`
Expected: FAIL because the prompt seam is absent.

- [ ] **Step 3: Implement the single-turn wiring**

After `prepare_turn`, collect `replay_ids` from `memory.1`. Call `recall_for_turn` exactly once before `assemble_prompt`. In `assemble_prompt`, append history messages, then append the optional recall user message, then compute `user_msg_idx = messages.len()` and append the current user question. Do not modify `build_memory_text`, `build_user_text`, `read_url_targets`, `recent`, or tool messages. Keep `run_chat_rounds`, `push_tool_round` and vision retry targeting `user_msg_idx`.

- [ ] **Step 4: Run the focused tests**

Run: `timeout 900 cargo-slot cargo test chat_recall_orchestration_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/chat.rs src/chat_recall_orchestration_test.rs src/main.rs
git commit -m "maksut: inject proactive recall context"
```

---

### Task 5: Update user docs and run the full targeted gate

**Files:**
- Modify: `docs/guides/chat.md` (proactive recall behavior and toggle)
- Modify: `docs/guides/security.md` (separate untrusted user data and unchanged URL authorization)
- Modify: `CHANGELOG.md` under `## [Unreleased]`

- [ ] **Step 1: Update guides and changelog**

Describe the default-on behavior, the `memory.proactive_recall = false` escape, the 2 second degrade path, the bounded metadata fallback and the data-only treatment. Add one user-facing changelog line without implementation work-log narration.

- [ ] **Step 2: Run targeted tests and scoped lint/format checks**

Run:

```bash
timeout 900 cargo-slot cargo test chat_recall_plan_test
timeout 900 cargo-slot cargo test chat_recall_test
timeout 900 cargo-slot cargo test chat_recall_orchestration_test
timeout 900 cargo-slot cargo test chat_recall
timeout 900 cargo-slot cargo test memory_test
timeout 900 cargo-slot cargo test config_test
cargo-slot cargo fmt -- --check
timeout 900 cargo-slot cargo clippy --all-targets -- -D warnings
```

Expected: all listed tests pass, formatting is clean, and clippy reports no denied lint.

- [ ] **Step 3: Prove tests catch mutations in a temporary export**

Run only in a fresh archive under `/tmp`, never in the live checkout:

```bash
tmp=$(mktemp -d /tmp/maksut-recall-mut.XXXXXX)
git archive HEAD | tar -x -C "$tmp"
```

In that export, make one mutation at a time: remove `flags = 0` from the canonical SQL and confirm `chat_recall_test` fails; replace the outer timeout with the inner call and confirm the timeout test fails; place the recall message after the current question and confirm the index/orchestration test fails; let retrieved URLs enter `read_url` targets and confirm the authorization test fails; return partial authors on a cap hit and confirm the truncation test fails. Restore each file from the archive before the next mutation. Remove the temporary export when done.

- [ ] **Step 4: Commit docs**

```bash
git add docs/guides/chat.md docs/guides/security.md CHANGELOG.md
git commit -m "maksut: document proactive recall"
```

## Deployment boundary

Do not deploy from this plan. Live Telegram verification requires an approved deploy of the image built from the merged commit. Until then, report mocked orchestration and repository checks only, and record the deploy and live observation separately.
