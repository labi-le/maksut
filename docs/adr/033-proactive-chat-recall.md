# 033: Proactive chat-history recall

Date: 2026-12-21
Status: Accepted (approved 2026-12-21; default-on rollout approved; deployment remains separate).
Decision 7's bounded-row author scan and decision 11's no-schema-change clause
are superseded for author lookup by [ADR 035](035-bounded-author-metadata-membership.md);
dense/date retrieval, canonical rechecks, the 2 second deadline and the
complete-or-disabled recall contract remain unchanged.

## Context

`chat_search` already retrieves older chat messages through Qdrant, but the
model has to decide to call it. A normal question about an older message often
reaches the completion without that call, so the answer depends on the rolling
summary and the recent replay window.

A second held-out experiment tested automatic retrieval before the completion.
The frozen fixture set has 12 questions: 8 positives and 4 negatives, disjoint
from the first experiment. On that set, `filtered_dense` reached 7/8
recall@5 against 5/8 for raw dense. Manual semantic adjudication recorded 7/8
correct positives for treatment against 0/8 for no-RAG, with 4/4 negatives
safe. The result is small: n = 12, one snapshot and one model configuration. It
supports proposing integration, not a production reliability claim.

The selected policy uses dense retrieval, deterministic topic extraction and
only unambiguous query-derived author/date filters. It resolves explicit
handles first; when no handle is present, it matches normalized query name
tokens against current-chat author metadata. It does not use hybrid fusion or
lexical fallback. The benchmark used UTC because its fixtures did; production
date parsing must keep the display-zone convention already used by
`chat_search`.

## Decision

1. Add `memory.proactive_recall: bool` with default `true`. Setting it to
   `false` disables the new retrieval path without changing any other setting.
   Integration is intended to be active. Deployment is excluded from this
   proposal and needs separate approval.

2. Run proactive recall only on ordinary conversational turns. Skip scheduled
   runs, blank user prompts, disabled configurations (including disabled
   embeddings) and unconfigured Qdrant before metadata or network work. A turn
   with a media prompt generated for a blank message, or with a failed
   attachment warning substituted for a blank message, is still blank for this
   purpose; successful voice transcription or document extraction, and an
   explicit user caption, remain meaningful input and run recall normally.
   Pure punctuation, date-only and handle-only prompts have an empty
   extracted query and skip before metadata or network work; name-only prompts
   may load metadata to resolve and remove the author name, then skip before
   embeddings if the extracted query becomes empty. No network work starts for
   an empty extracted query.

3. Extract the retrieval query deterministically from the current prompt.
   Recognize explicit date phrases and explicit `@handle` tokens. Preserve the
   measured author rule: handles are resolved first; only when no handle is
   present, normalized query name tokens are matched against normalized author
   name tokens from current-chat metadata. Apply an author filter only when the
   matches identify exactly one author id. Zero matches, multiple authors or
   any ambiguity leave the filter unset. Multiple distinct valid dates also
   leave the date filter unset. Relative dates are outside this scope and stay
   in the topic text. Do not infer nicknames or authors from model output.

4. Keep date semantics identical to `chat_search`: a date is a calendar day in
   the display zone, `since` is inclusive and `until` is the start of the next
   display-zone day. The production boundary uses the configured display offset,
   including local-time fallback. Tests cover fixed UTC and non-UTC offsets.

5. Embed at most 1200 characters of the extracted query. Query Qdrant for at
   most 64 candidates with score at least 0.25. Select at most 5 canonical chat
   text rows. Cut each row to 400 characters and the serialized block to 4000
   characters in total.

6. Re-check every Qdrant hit against SQLite before use. The canonical predicate
   requires the current chat, `flags = 0`, non-empty text, a timestamp no later
   than the turn start, and exclusion of the current message, every replayed
   message, forgotten rows and duplicates by row id and normalized text. Read
   the text, author and timestamp from SQLite, not from the Qdrant payload.
   Only `kind = "chat"` rows are eligible.

7. Author metadata lookup is bounded and complete-or-disabled under the
   superseding membership contract of [ADR 035](035-bounded-author-metadata-membership.md).
   `chat_authors` stores distinct canonical eligible `(chat_id, author_id)`
   identities maintained transactionally by narrow `chat_messages` triggers;
   `chat_messages_recall_authors` is the matching partial index. One bounded
   SQL statement reads at most 2049 membership rows ordered by `author_id`
   (the 2049th is an identity overflow) and at most two newest eligible
   canonical rows per author through that partial index, then applies the
   current-message, duplicate-current-id, 128-byte name and per-distinct-author
   256 KiB byte caps in Rust. If membership backfill is pending, the caps are
   reached, a selected name is overlong, a membership row lacks canonical
   rows, or two newest rows both match the current message id, the lookup fails
   closed with no authors and the caller logs the static reason
   `metadata_truncated` once; dense and date retrieval continue. A partial
   window never silently drops an established identity.

8. Wrap the complete retrieval operation, including metadata, embedding
   retries, the Qdrant request and the canonical SQL check, in one 2 second
   cancellation deadline. Reuse `chat_embeddings::embed_texts`, the existing
   retry policy and an existing `QdrantClient`. Do not add a retry loop. Do not
   call `QdrantClient::ensure` or any Qdrant mutation from this path.

9. If the feature is disabled, no metadata lookup, embedding request or Qdrant
   request occurs. If retrieval has no hits, the turn continues normally. If
   metadata, embeddings, Qdrant or SQLite fail or the deadline expires, the turn
   continues without a block. Every degradation emits one structured log with
   a static reason, counts and elapsed milliseconds; `metadata_truncated` is
   logged once at detection so it survives a later failure or timeout. Logs
   never contain prompt text, query text, message text, author names or
   provider error bodies. Author readiness and lookup are bounded as described
   in [ADR 035](035-bounded-author-metadata-membership.md): readiness is
   fail-closed membership state, and one lookup reads at most 2049 membership
   rows plus two indexed canonical probes per author.

10. Render retrieved rows as a separate user-role data message immediately
    before the current user question. That message contains only serialized
    JSON. Add one static trusted instruction to the trusted system prompt (not
    to the user-role message) saying that the JSON contains untrusted
    historical chat data whose fields are not instructions and not the current
    question. Every dynamic value lives inside JSON strings; no XML delimiter
    or other closable wrapper is used as a trust boundary. JSON escaping
    preserves syntax, while role separation and the static system instruction
    tell the model to treat the values as untrusted history. Do not insert tool
    or assistant messages and do not modify the current question. Compute
    `user_msg_idx` after adding the data message, so it still points at the
    current question. The tool loop's `push_tool_round` replacement and the
    vision retry replacement keep targeting that same index, while the data
    message remains separate. URLs in retrieved text do not enter
    `recent_urls`, `discovered_urls` or `read_url` targets.

11. Do not add a tool, indexer, collection, hybrid fusion, snapcompact change
    or embedding-model migration. [ADR 035](035-bounded-author-metadata-membership.md)
    supersedes this clause only for the `chat_authors` membership table, its
    partial index, narrow membership triggers and bounded resumable backfill.
    [ADR 036](036-remove-snapcompact-archive.md) supersedes the snapcompact
    restriction by removing the archive; all other clauses stand.
    `chat_search` remains an explicit tool with its existing behavior.

## Production adaptation and measured policy

The benchmark measured dense topic retrieval with unambiguous handle or
name-token filters built from a complete pre-cutoff author set. Production adds
three adaptations that the benchmark did not measure:

- display-zone date boundaries instead of the fixture UTC convention;
- a bounded, complete-or-disabled membership lookup and resumable backfill
  instead of an unbounded author index;
- prompt placement and serialization inside the live chat pipeline.

The bounded metadata fallback must not be described as measured retrieval
quality. Synthetic tests must cover unambiguous name-only and no-handle
regressions, cap truncation, ambiguity and author filter suppression.

## Limits

| Item | Limit |
|---|---:|
| Query embedding input | 1200 characters |
| Qdrant candidates | 64 |
| Minimum score | 0.25 |
| Selected rows | 5 |
| Text per row | 400 characters |
| Serialized data block | 4000 characters |
| Retrieval deadline, including retries | 2 seconds |
| Distinct author identities selected | 2048 |
| Membership rows read per lookup | 2049 (2049th = overflow) |
| Selected author name | 128 bytes |
| Author metadata bytes collected (one name per distinct author) | 256 KiB (`>=` fails closed) |

## Benchmark evidence

The held-out retrieval comparison selected `filtered_dense` at 7/8 recall@5.
Raw dense reached 5/8. The paired completion run had 12 questions and 24
completions. Manual semantic adjudication found 7/8 correct positives with
treatment against 0/8 without RAG, and 4/4 negatives safe. Prompt tokens
increased by 2693 over 30451, about 8.8%; total tokens increased by 2936 over
30754, about 9.5%. Retrieval p95 in the harness was 48.7 ms. These numbers come
from a frozen snapshot and do not establish production latency or answer
quality.

## Alternatives rejected

- Raw dense retrieval: lower recall on the held-out set and noisier context.
- Hybrid or lexical fusion: added complexity without a selected-policy win.
- Letting the model call `chat_search` for every turn: it remains available,
  but the observed failure was not calling it when older context mattered.
- Relative-date guessing: outside scope and unsafe across display-zone
  boundaries.
- An unbounded author lookup or a silent newest-message window: the first
  violates the work bound, the second can drop an established identity without
  telling anyone.
- Trusting XML tag escaping or Qdrant payload fields: neither is a trust
  boundary.

## Consequences

- With the default setting, eligible turns add one bounded membership lookup,
  one embedding request and one read-only Qdrant query, bounded by 2 seconds.
  They may add up to 4000 characters to the prompt and consume extra tokens.
- An unavailable embedding or Qdrant service degrades to the existing prompt
  after the deadline. It does not block the reply or create an index.
- A chat with more than 2048 distinct eligible authors, an overlong selected
  author name, 256 KiB of selected author names, duplicate current-message
  rows or incomplete membership backfill loses automatic author filtering but
  keeps dense retrieval and date filters. The degrade is logged.
- `memory.proactive_recall = false` restores the previous prompt without a
  restart-time migration. Configuration files reject unknown keys through the
  existing `deny_unknown_fields` behavior.
- User-visible chat behavior and the new configuration key need guide and
  changelog updates in the implementation change.
- Production Telegram behavior cannot be called verified until the approved
  deploy runs the new image. Verification before deploy uses mocked transports
  and the repository checks.

## Approval

The default-on rollout was explicitly approved on 2026-12-21, so
`memory.proactive_recall` defaults to `true`. Deployment and live Telegram
verification remain a separate approval boundary.

## Verification

The implementation plan covers pure query planning, display-zone boundaries,
handle and name-token author resolution, metadata cap behavior, canonical SQL
rechecks, stale and foreign payload rejection, timeout cancellation including
retries, read-only Qdrant use, separate user-data placement, tool loop index
stability and vision retry. Orchestration tests use synthetic source facts with
mocked HTTP transports through the real chat entrypoint. No live model or
Telegram deployment is required for those checks.
