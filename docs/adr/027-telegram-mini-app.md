# 2026-11-10 — Telegram Mini App for owner memory and settings

## Context

`bot_self_memory` is edited only through the owner-only `remember_self` tool, and
`config.toml` only by hand on the host. The owner asked for a Telegram Mini App
that edits both: a list of memory topics with fact/source/updated_at, an edit
and a delete action, plus a form over the mutable settings, opened from a chat
button over HTTPS. The proposal named `update_topic`/`delete_topic`, which do not
exist: `src/self_memory.rs` has `record_self_fact` (write, eviction, Qdrant
write-through) and a private fuzzy `delete_self_fact`.

The host already terminates TLS in nginx for the deploy hook ([ADR 024](./024-event-driven-deploy.md)),
and `compose.yaml` publishes no port for `maksut`.

## Decision

1. **Configuration.** Add a `[web]` section: `enabled` (default `false`),
   `listen` (default `0.0.0.0:8090`), `public_url` (optional `https` address
   Telegram opens), `auth_max_age_secs` (default 86 400, range 60-1 814 400) and
   `max_body_bytes` (default 16 KiB, range 1 KiB-3 MiB; scheduled-task routes
   allow a ceiling derived from `scheduled.max_prompt_chars`). Validation rejects an
   unparseable `listen`, a non-`https`, query-bearing or path-bearing
   `public_url` (every route is served at the root), and out-of-range bounds.
   The listener is plain HTTP; the container binds all
   interfaces inside its own bridge network, and the host publishes only
   `127.0.0.1:8090`, so nginx is the only reachable path.
2. **Server.** `axum` 0.8 with `http1`, `json`, `tokio` only. `src/web.rs` owns
   the router, state and startup; the server runs only when `web.enabled`, and
   a bind failure is logged and leaves the bot running without the Mini App.
   Every request is bounded by `web.max_body_bytes` (scheduled-task routes use
   their prompt-derived ceiling) and a fixed timeout.
3. **Authorization.** Only Telegram `initData` is accepted, in
   `Authorization: tma <initData>`. `src/web_auth.rs` verifies
   `HMAC-SHA256(key = HMAC-SHA256("WebAppData", bot_token), msg = data_check_string)`,
   compares the digest in constant time, requires a fresh `auth_date`, and
   requires `user.id == owner_id`. Missing/malformed/expired/forged payloads
   answer 401; a valid payload from another user answers 403. The gate is one
   layer over the whole `/api` router, so it runs before the `Json` extractor
   and an anonymous peer is rejected from its headers instead of streaming a
   body. Static assets are public because the page must load before JavaScript
   can read `initData`; only `/api/*` is gated. `initData`, the bot token and
   the signing key are never logged.
4. **Memory API.** `GET /api/memory` returns at most `code.memory_max_rows`
   rows. `PUT /api/memory/{topic}` edits one existing row through
   `record_self_fact`, so validation, eviction and the Qdrant write-through stay
   in one place. `DELETE /api/memory/{topic}` deletes one code fact by exact
   topic through a new `delete_self_topic` that touches code facts only. Rows
   with an empty `source_url` (owner directives) answer 409: they are created
   and removed only through `remember_self`. If `LLM_API_KEY` is absent, the
   process has no `ChatConfig` and edits answer 409 instead of writing a row
   that the Qdrant mirror would miss. The mirror runs after the SQLite commit
   and is bounded (`SELF_INDEX_BUDGET`, 5 s), so an embedding call budgeted at
   up to `llm.request_timeout_secs * retry.llm.attempts` cannot turn a
   committed edit into a 504; a dropped point is repaired by the indexer's
   backfill.
5. **Settings API.** `GET /api/config` exposes a fixed whitelist of scalar keys
   with their effective value, whether an environment variable shadows the
   file, and the restart note. `PUT /api/config` accepts one `{key, value}`,
   refuses unknown keys, wrong value types and keys currently set by an
   environment variable, rewrites only that value through `toml_edit` so
   comments and layout survive, writes atomically with a `config.toml.bak`
   backup and a `0600` temp file, and validates the candidate with the startup
   parser (`Config::parse` + env overrides + `validate`) before replacing the
   file. A missing file is created only for the implicit default `config.toml`;
   an explicit `MAKSUT_CONFIG` path that does not exist is refused instead of
   being rewritten from an empty document.
   The running process keeps its installed `Config`: changes apply after a
   restart, and the response says so.
6. **Chat button.** Owner-only `/settings` in a private chat answers with an
   inline `web_app` button for `web.public_url`; with the section disabled or
   the URL absent it explains what to set. Other users and groups get nothing.
7. **Static UI.** One page, vanilla HTML/CSS/JS, embedded with `include_str!`
   from `src/web_assets/`: `Telegram.WebApp.expand()`, a memory tab with edit
   and delete, a settings tab over the whitelisted keys, and nothing else.
   Responses carry a strict CSP (`script-src 'self' https://telegram.org`,
   no inline script; inline style is allowed only because the Telegram Web SDK
   injects its iframe stylesheet), `nosniff`, `no-referrer` and `no-store`.
8. **Deployment and docs.** `compose.yaml` publishes `127.0.0.1:8090:8090`;
   README documents the nginx vhost, the `[web]` keys and `/settings`;
   `docs/guides/layout.md` and `docs/guides/security.md` gain the new modules
   and boundaries; `example.config.toml` gains the section.

## Out of scope

- Applying settings without a restart (the installed `Config` is a `OnceLock`
  read by ~300 call sites; a live layer is a separate change).
- Any role other than the owner; read-only access or group usage.
- Creating or editing owner directives (`source_url` empty) from the web UI.
- TLS termination inside the process.
- Changes to prompts, tool schemas, or `docs/communication-guide.md`.

## Limits

| Constant | Value |
|---|---:|
| `web.listen` | `0.0.0.0:8090` |
| `web.auth_max_age_secs` | 86 400 (range 60-1 814 400) |
| `web.max_body_bytes` | 16 KiB (range 1 KiB-3 MiB) |
| `GET /api/memory` rows | `code.memory_max_rows` (default 50) |
| request timeout | 10 s |
| Qdrant mirror per write (`SELF_INDEX_BUDGET`) | 5 s |

## Consequences

- The Mini App adds one inbound listener; with `web.enabled = false` nothing
  binds and the published port stays closed in effect.
- A valid `initData` captured within `auth_max_age_secs` is a bearer credential
  for the owner. Freshness, the constant-time compare and the owner check bound
  the window; TLS stays mandatory in front.
- Settings edits are files, not live state: the UI must say "after restart", and
  keys shadowed by environment variables are not editable.
- The UI never writes SQL: memory edits go through the same functions as the
  chat tool, so a web edit cannot diverge SQLite and Qdrant.

## Update 2026-12-04 — full memory, settings, and per-chat screens

The original scope stopped at code facts, 19 whitelisted scalar keys, and
router overrides. This update supersedes decisions 4, 5 and 6 and the
"Creating or editing owner directives" out-of-scope item.

1. **Memory CRUD covers every row.** `GET /api/memory` is bounded by a fixed
   1000-row limit, not `code.memory_max_rows`: eviction and listing are
   different bounds, so lowering eviction no longer hides rows that still
   exist. `POST /api/memory` creates a row; `PUT /api/memory/{topic}` edits
   `fact`/`source_url` and accepts an optional `new_topic`; `DELETE` removes the
   exact topic. All writes still go through `src/self_memory.rs`
   (`create_self_fact`, `record_self_fact`, `update_self_fact`,
   `delete_self_topic_any`), keeping
   the security filter, eviction, and Qdrant mirror on one path. Owner
   directives are editable and deletable; their `source_url` stays empty and a
   code fact cannot lose its source. A rename is one transaction and a taken
   target answers 409; a create is one `INSERT ... ON CONFLICT DO NOTHING`, so
   two concurrent `POST`s for one topic cannot overwrite the stored fact either.
2. **The settings editor is derived from the type.** Keys, kinds, defaults and
   the environment map come from serialized `Config` / `Config::default()`, so
   all 23 sections and every leaf — bools, floats, arrays, optional strings and
   integers, enums — appear without a second list. A new field is visible
   automatically; only its Russian label is optional (the dotted path is the
   fallback). A `null` default cannot reveal the Rust type, so the six
   `Option<String>` leaves and the per-plan `Option<u64>`
   `retry.*.attempt_window_ms` carry explicit kind overrides
   (`optional_string` / `optional_int`) instead of being inferred.
   `GET /api/config` returns `[{section, title, keys: [{key, label, kind,
   value, active, default, env, env_shadowed, restart_required, secret}]}]`:
   `value` is read from the current `config.toml` on every request (parse
   only, missing file = defaults; environment overrides are visible in
   `active`), `active` is the configuration the running process installed, and `default` is
   `Config::default()`; credential-looking values are masked in all three.
   `PUT /api/config` takes one `{key, value}`, or `{key, reset: true}` to
   delete the key and let the default apply; a `[retry.<plan>]` leaf whose
   default is not `None` is rewritten to that default (the download plans'
   `attempt_window_ms` included), because the table cannot omit a field and an
   absent table falls back to the plan's `Default`. TOML has no `null`, so a JSON
   `null` is a type error and never unsets a key; only `reset` does. A partial
   `[retry.<plan>]` table is materialized from defaults on the first leaf edit
   because `RetryPolicy` has no container-level serde default. Environment-
   shadowed keys answer 409 and are never written as a no-op.
3. **Chats become visible.** A `chats` table (`chat_id`, `title`, `kind`,
   `updated_at`) is upserted on every incoming human message without a
   preceding read. `src/chat_admin.rs` merges ids from `chats`,
   `chat_settings`, `group_settings`, `chat_summaries` and `chat_messages` into
   one listing with title, kind, group toggle, effective router settings and
   counters. The selected chat exposes its summary (rendered through
   `parse_stored_archive` + `to_plain_text`) and newest 100 messages with flags;
   the summary is replaced only with `validate_summary`-checked plain text,
   the summary can be deleted, a message is soft-deleted (`flags |=
   FLAG_FORGOTTEN` 16, `compacted_at = now`), and the group toggle and router
   values are editable. `compacted_at` is also set by ordinary compaction, so
   the forgotten bit is the marker checked by `load_memory`, lexical/recent
   search, `allowed_message_ids`, parent replies and the Qdrant recheck; a
   message already folded into the summary answers 409 and the owner must edit
   the summary. Message bodies are never accepted as free text.
   > Superseded by [ADR 036](036-remove-snapcompact-archive.md): summary fields
   > and `PUT`/`DELETE /api/chats/{chat_id}/memory` are removed, and a
   > historically compacted row can be forgotten without overwriting its
   > timestamp.
4. **The UI is split into ES modules.** `src/web_assets/` carries `app.js`
   (bootstrap and tabs), `common.js` (auth header, status line, DOM helpers),
   `memory.js`, `config.js`, `chats.js`, and `chat-view.js` (shared chat list
   cache and memory renderer). They are same-origin scripts under the existing
   CSP; there is still no inline script.

The authorization boundary, CSP, `no-store`, body limit, 10 s timeout, and the
"after restart" semantics are unchanged.

Revised bounds: `GET /api/memory` — 1000 rows; `GET /api/chats` — 200 rows;
`GET /api/chats/{chat_id}/memory` — newest 100 messages; `GET /api/config` —
every static leaf.
