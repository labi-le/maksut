# 2026-10-29 — Multi-query research tool

> Superseded in part by [ADR 020](020-reply-casing.md): `style_research_reply` no longer lowercases the body or the source titles. Paragraph handling, citation sanitizing, the source block and the 4800/6000 character bounds below are unchanged.
> Amended 2026-12-09 ([#180](https://github.com/labi-le/maksut/issues/180)): `research.timeout_secs` bounds waiting on query tasks; progress edits are capped separately and are not charged to it.
> Amended 2026-12-10: research lazily creates the 💭 stub on its first phase; ordinary chat sends no stub. Phases show actions without the «думаю» prefix.
> Amended 2026-12-15 ([#187](https://github.com/labi-le/maksut/issues/187)): `src/chat_stub.rs` owns the shared `TurnProgress` writer; research publishes its own search and tracker phases only. «Обрабатываю результаты» and the terminal «Формирую ответ» belong to the common chat turn, and terminal phases never create a stub when no tool created one. The same writer now carries event-driven phases for `web_search`, `read_url`, the GitHub tools, `inspect_code` and `read_url` image checks, with sanitized, bounded fragments and no phases from validation failures or cache hits.

## Context

`web_search` was the only search tool. It returns one provider response,
formats it with 280-character chat styling, and has no source identifiers.
A model can call it several times, but collision-prone query rewriting, the
300-token completion limit, and the single-snippet formatting make a real
survey impossible.

The bot must answer research and comparison requests from several sources,
with citations and a reliable source list, without widening the security
boundary: no arbitrary URL fetching, redirects, or SSRF.

## Decision

- Add a public `research` tool next to `web_search`. The model decides when to
  use it; there is no keyword matcher. It passes a question and 2-4 distinct
  queries. `web_search` stays the tool for one fresh fact.
- Split provider transport into `SearchClient::search_hits_with_recency` and
  `SearchClient::public_web_search` (`src/search.rs`, `src/search_providers.rs`,
  `src/search_parse.rs`). `web_search` runs the omp-style automatic keyless chain
  (`Firecrawl` v2/v1, `DuckDuckGo`, `Parallel` MCP, `Exa` MCP, `Startpage`,
  `Mojeek`, `Ecosia`, plus `Tavily` when configured), while `research` fans each
  query out across the keyless engines in parallel (`public_web_search`) and
  merges results by cross-engine consensus before cross-query ranking.
  `web_search` keeps its bounded output contract: 1-10 results (default 5),
  2500 characters, optional `recency`, and the same user-facing error strings.
- Run research in a `JoinSet` over an owned `Arc<SearchClient>` so tasks are
  `'static`. Each query asks for four results with the existing 10-second HTTP
  timeout. Waiting on query tasks is bounded by `research.timeout_secs`
  (default 15 s); when it expires, remaining tasks are aborted and recorded as
  failures instead of silently disappearing. Publishing thought-cloud progress is
  best effort and sits outside that budget: one edit is capped at 2 s, and the
  first failed or timed-out edit disables further progress edits, so the budget
  bounds query waiting rather than the total wall clock. A query that completes
  while a phase is being published is still joined and recorded.
- Normalize every hit: only `http`/`https`, no credentials, a host is
  required, fragment and tracking parameters are removed, the host is
  lower-cased, default ports are dropped, and URLs longer than 2048 characters
  are rejected. Deduplication uses a canonical URL with sorted query
  parameters; the displayed URL keeps the original order. `domain` drops a
  leading `www.` so the model does not mistake one site for two.
- Clean titles and snippets: strip HTML, decode numeric and common named
  entities, remove control/bidi characters, neutralize `@` mentions and
  non-web schemes, replace `[`/`]` with `(`/`)`, and cut on word boundaries.
  This prevents mention pings and citation spoofing from untrusted text.
- Rank by the number of distinct queries that returned the URL, then by the
  best provider position, then by URL. Keep at most eight sources and assign
  ids after ranking. The dossier is capped at 5000 characters: snippets are
  shortened first, then sources are dropped from the end.
- After a successful `research`, the final reply uses
  `style_research_reply`: lowercase except URLs, preserved paragraphs, body
  capped at 4800 characters, valid `[n]` markers kept, invalid ones removed,
  and a bot-generated `источники:` block added. If the model cited nothing,
  the first up to three sources are listed. The total is capped at 6000
  characters; the source URL is never cut.
- One research pass per reply, at most six search calls per reply, a 20-second
  per-user cooldown, and `RESEARCH_MAX_TOKENS = 1500` for every completion
  after a successful pass. The 6000-character limit is a hard ceiling, not a
  guarantee: 1500 Russian tokens usually produce less text.
- After research, the tool payload is reduced to read-only tools (`web_search`, `research`, `read_url`, `inspect_code`).
  `propose_feature` returns only when the user explicitly asked for a feature;
  `find_stickers` and `send_sticker` return only when the user explicitly asked
  for a sticker. Queue tools are never offered in research mode. Dispatch
  repeats the same per-kind check, so an injected tool call cannot bypass it.
- The prompt documents tool choice and makes the research style explicitly
  override the "one or two short sentences" rule. A mode-specific system
  message is appended after a successful pass.
- Typing status is refreshed every four seconds while a reply is being
  produced, so a 15-second research pass plus generation still looks alive.

## Limits

| Constant | Value |
|---|---:|
| `RESEARCH_MIN_QUERIES` | 2 |
| `RESEARCH_MAX_QUERIES` | 4 |
| `RESEARCH_RESULTS_PER_QUERY` | 4 |
| `RESEARCH_MAX_SOURCES` | 8 |
| `RESEARCH_TITLE_CHARS` | 160 |
| `RESEARCH_SNIPPET_CHARS` | 300 |
| `RESEARCH_DOSSIER_CHARS` | 5000 |
| `RESEARCH_TIMEOUT` | 15 s |
| `RESEARCH_MAX_TOKENS` | 1500 |
| `RESEARCH_BODY_CHARS` | 4800 |
| `RESEARCH_SOURCES_CHARS` | 1200 |
| `RESEARCH_MAX_CHARS` | 6000 |
| `SEARCH_CALLS_PER_REPLY` | 6 |
| `RESEARCH_MAX_PER_REPLY` | 1 |
| `RESEARCH_COOLDOWN` | 20 s |

`RESEARCH_TIMEOUT` is the default `research.timeout_secs`: it bounds waiting on
the query tasks of one pass, and progress edits are not charged to it.

## Consequences

- Research never fetches the pages it cites. A source is a provider search
  result: title, URL, and snippet. The fixed search host and disabled redirects
  remain the network boundary.
- Partial failures produce a partial dossier with a per-query error list; all
  failures return `поиск недоступен` and no sources. Zero results return
  `ничего не найдено`.
- The model cannot fabricate the final source list: the bot builds it from the
  dossier, removes invalid markers, and adds fallback sources when needed.
- Empty research text is `empty` before stickers or buttons are attached.
- Automatic stickers are disabled in research mode; an explicit request still
  works.
- `docs/communication-guide.md` is unchanged. Tool behavior lives in tool
  descriptions, `SYSTEM_PROMPT`, and this ADR.
