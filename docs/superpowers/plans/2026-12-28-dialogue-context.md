# Dialogue graph implementation plan

**Goal:** Distinguish the author of a message, the participant who requested a bot action and the actual reply target. Keep unrelated conversations separate.

**Spec:** [ADR 039](../../adr/039-dialogue-context.md). **Execution:** delegated Rust work, parent review and verification. SQLite remains canonical; Qdrant and BM25 supply candidates. No new storage service, journal-mode change, reindex, legacy backfill or live chat replay.

## Global constraints

- Preserve `chat_messages.id` as the canonical row key. Scope both new Telegram IDs to a chat. Keep `thread_id` for topic scope, not parentage. Preserve legacy `author_id` for accounting and burst suppression.
- Never infer a persisted link from proximity, names or model output. Missing evidence stays unknown. Never copy hidden text into a new row. Retain current tool permissions, selection proofs, URL restrictions and scheduled isolation.
- Run Rust checks through `cargo-slot`. Keep tests in dedicated test modules. Run separate architecture and performance reviews, including rollback and failure paths. No live writes or deployment as part of offline validation.

## Review focus

1. Duplicate Telegram IDs, including one invisible duplicate, must not resolve to one visible parent.
2. An edited stub, a rejected target and a partial multi-part delivery can each have different evidence of a parent.
3. Cycles, very wide branches and stale topics must not increase the work budget or expose excluded rows.
4. A second speaker's question cannot take ownership of an existing exchange. Late completions cannot undo a stop.
5. A forged reference in a message, a search neighbor or a prior tool round cannot grant a new permission.

## 1. Store observed links, without changing model inputs

- [ ] `src/database.rs`: extend `SCHEMA` and `ensure_schema` beside `migrate_chat_message_threads`. Independently add missing nullable `reply_to_message_id INTEGER` and `trigger_message_id INTEGER`. Test fresh, old, partially migrated and twice-opened databases; preserve IDs, flags, content, existing indexes and NULL historical links. No reverse index yet.
- [ ] `src/memory.rs`: extend `RecordMessage` and `record_message` with optional links defaulting to absent. In `user_record`, take only a verified, non-self, same-chat native parent from Telegram. Never use a forward origin or a quoted string as a parent. No trigger on inbound rows. Test a reply, a plain message, external quotation and a forum topic.
- [ ] `src/chat_delivery.rs`, `src/chat_stub.rs`, `src/rich_message.rs`: retain confirmed first-send ID, topic and actual parent together through send/edit/fallback. Record command ID as trigger independently. An accepted send with missing parent evidence stores NULL, even when a parent was requested. Do not persist discarded stubs or failed sends as new deliveries. Test distinct command and target, target deletion, fallback, edit and partial delivery.
- [ ] `src/handler.rs`, `src/delivery.rs`, `src/media_send.rs`, `src/scheduled_delivery.rs`: carry the same evidence for existing sticker, media and scheduled records. No synthetic user as trigger; preserve junk flags and accounting. Check every `record_message` caller. Include a fake Telegram response that omits the requested parent.
- [ ] Verify `cargo-slot cargo test -- database_test:: memory_test:: handler_test:: chat_delivery reply_target sticker scheduled_delivery media_send rich_message chat_stub` plus the new migration and receipt test filters. Prove a swapped trigger and parent fails in a temporary archive. Stop before turning on graph reads.

## 2. Build a bounded read-only graph

- [ ] Add `src/dialogue_graph.rs`, `src/dialogue_graph_test.rs` and register in `src/main.rs`. Represent canonical rows and typed edges. Use an indexed batch for parents with at most two raw matches per key before visibility checks. In `src/database.rs` migrate columns before creating the reverse index `(chat_id, reply_to_message_id, id)` on upgraded databases.
- [ ] Expand two hops, 32 additional nodes and 256 raw rows total at most; inspect eight children per seed, select up to two. Require one chat, verified topic, time cutoff, eligibility and the originating consumer's deadline. Deduplicate nodes but keep both edge labels. Preserve all tighter consumer limits. Drop unresolved links and never follow them. Test review items 1 and 3, shared nodes, timeout and repeated IDs. Inspect query plans on a disposable database and compare lookup latency under concurrent ingestion.

## 3. Compare the views before switching behavior

- [ ] `src/chat.rs`, `src/memory.rs`, `src/chat_recall_render.rs`: render stable turn-local references, preserve API roles, current question position and tool-call pairing. Budget metadata and escaping. Test duplicate names, spoofed labels, owner versus participant, vision and retry rounds. No direct action eligibility from graph-only context.
- [ ] Freeze separate diagnostic and unseen conversations. Replay chronologically with the same models, settings and tools, without dispatch. Compare attribution, missed requests, unwanted interventions, unsupported claims, wrong recipients, tokens and latency. Separate observed edges from unknown legacy rows. Reject any wrong-recipient or permission violation, regression on controls or lack of improvement on the failing class. Report counts, not just percentages.

## 4. Integrate one consumer at a time

- [ ] `src/chat_attention.rs`, `src/router_gate.rs`: bound expiring branches by chat, topic and confirmed anchor, with participant membership. Test two speakers, a nine-second clarification, a human-to-human reply, 60-second personal stop, explicit re-entry, 180-second initiative cooldown and late completion. Keep Jev within six rows and 1,200 characters.
- [ ] `src/chat_search_selector_neighbors.rs` and `src/chat_recall.rs`: compare linked evidence to chronological neighbors on identical seeds. Preserve both 4,000-character output caps. Do not turn extra graph nodes into selectable `chat_search` results. Check forgotten intermediates, no extra embeddings and identical authority on timeout.
- [ ] `src/reply_target.rs`, `src/chat_tools.rs` and delivery paths: share a verified anchor across actions. Test wrong-author selection, stale references, topic mismatch and missing target without fallback to an unintended recipient. Remove the sticker-specific resolver only if independent recipient evidence passes the same controls. No tool schema change in this plan.
- [ ] For each accepted change update the affected guides and changelog. Run targeted tests of changed modules and callers, `cargo-slot cargo check --bin maksut`, `cargo-slot cargo clippy --bin maksut` and `cargo-slot cargo fmt -- --check`. Record pre-existing lint failures separately. After a separately authorized deployment, verify real reply IDs only in the test group.
