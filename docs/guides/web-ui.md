# Owner web panel

> **When to read this:** before touching anything under `src/web_assets/` or `src/web_static.rs`, and before adding a control, list row, media element, or status message to the web panel.

The panel is a single page of vanilla ES modules embedded with `include_str!` and served by `src/web_static.rs` under a strict CSP. There is no framework, no build step, and no stylesheet preprocessing: what is in `style.css` is what the owner sees. That makes consistency a rule, not a preference, because every ad-hoc value survives forever.

## Hard rules

1. **One design system: dark, flat, quiet.** Background `--bg`, surfaces one step up, a single blue accent for primary actions. No gradients, shadows, or decorative borders.
2. **Tokens only.** Colors, radii, and scrollbar colors come from `:root` in `style.css`. A raw `#hex`, `rgb()`, or `rgba()` outside `:root` is a bug: add a named token instead.
3. **Styles live in `style.css`.** No `style=` attributes, no `element.style.*` in JS. Markup carries classes; CSS carries geometry.
4. **Classes are a public API.** Reuse the blocks below. A genuinely new component is a new block in `style.css` plus a section in this guide, in the same change.
5. **Rows have one job.** `.actions` holds buttons only. `.fields` holds labeled controls plus their buttons. Putting a labeled input into `.actions` is what produced the misaligned "Роутер / Порог" row; never repeat it.
6. **State lives in attributes.** `hidden`, `disabled`, `aria-selected`, `aria-pressed`. CSS reacts to them; do not invent `is-open`-style classes.
7. **Touch and focus.** Interactive elements are at least 44 px tall, hover is never the only affordance, and `:focus-visible` keeps its 2 px accent ring.
8. **Copy.** Russian, sentence case, no emoji, no exclamation marks, no trailing punctuation in labels. Numbers via `formatTime`/`displayValue`.
9. **Long data scrolls.** A textarea or `pre` that can hold unbounded text uses `.mono` (`max-height: 50vh`); a 400 000-character dump must never stretch the page.
10. **Media is explicit.** Use `.chat-media` (`max-height: 320px`, `object-fit: contain`). Mute a video only when it autoplays; autoplay only for `animation`/`video_note`.
11. **No new dependency, no inline script, no new CSP source.** `script-src 'self'`; images may be `data:`; `media-src 'self'`. Anything else needs a security review of `src/web_static.rs`.
12. **Errors are visible and human.** Server failures go through `reportError` into `#status` (`role="alert"`), never into `console` alone and never as a raw response body.

## Tokens

| Token | Value | Use |
|---|---|---|
| `--bg` | `#000000` | page background |
| `--surface` | `#0a0a0a` | cards, inputs |
| `--surface-2` | `#101010` | list rows, default buttons |
| `--border` | `#1d1d1d` | separators inside surfaces |
| `--border-strong` | `#262626` | control outlines |
| `--fg` | `#ececec` | primary text |
| `--muted` | `#8f8f8f` | meta, hints, labels |
| `--accent` | `#4c8dff` | primary action, selection, links |
| `--accent-ink` | `#000000` | text on accent |
| `--danger` / `--danger-soft` | red | errors, destructive |
| `--warn` / `--warn-soft` | amber | warnings |
| `--scroll`, `--placeholder` | gray | scrollbar, placeholder |
| `--radius-sm` / `--radius-md` / `--radius-lg` / `--radius-pill` | 8 / 10 / 12 / 999 px | controls / rows / cards / badges |

## Components

- **Page skeleton**: `<header class="top">` with `<h1>Максут</h1>` and the logout button; `<nav class="tabs" role="tablist">`; `<p class="status" id="status" role="status">`; one `<main id="panel-*">` per tab, all `hidden` except the active one.
- **Tabs**: `<button role="tab" aria-selected="true|false">` inside `.tabs`; exactly one selected.
- **Card**: `<section class="card">` for a group of related controls; `<details class="card"><summary>` for a collapsible one. Cards do not nest.
- **Toolbar**: `.toolbar` for search/select filters above a list; it stacks on mobile.
- **Fields row**: `.fields` for one horizontal group of labeled controls and its buttons. Labels stack above their control (13 px, muted); the primary button carries `.primary`. Stacks full-width below 900 px.
- **Actions row**: `.actions` for buttons under a card or form; the default button is the primary one, `.secondary` is the alternative. One primary per section.
- **Lists**: `.topics` / `.settings` for card lists, `.messages` for chat rows. Each row is one subject: title, `.meta` line, controls.
- **Media**: `.chat-media` for `img`/`video`/`audio`; `.chat-media-desc` for the caption; `.chat-media-link` when the file cannot be shown inline.
- **Badges**: `.badge` with `.owner` / `.changed` / `.bad` / `.warn`; they follow the text they qualify, never replace it.
- **Hints**: `.hint` for empty states and behavior notes ("применяется после рестарта").

## Verification

Every UI change ships with proof, not a description:

1. `cargo-slot cargo test web_api`: the embedded-asset, CSP, and API tests.
2. Open the panel and check the change at **1365×900** and **390×844**: the affected tab, its empty state, and the long-content case.
3. Console must be clean, especially of CSP refusals (`media-src`, `img-src`, `script-src`).
4. Toggle every state the change introduces (disabled, selected, error) and confirm focus rings.
5. If the change touches media, play it: `readyState >= 2`, `currentTime` advances, sound on unless autoplaying.

## Review checklist

- No raw color/radius outside `:root`; no new one-off class in HTML without a rule in `style.css`.
- `.actions` contains buttons only; labeled controls live in `.fields` or under a plain `<label>`.
- Both breakpoints checked; nothing overflows horizontally; hit targets ≥ 44 px.
- Copy is Russian, sentence case, emoji-free; errors reach `#status`.
- The CSP in `src/web_static.rs` is unchanged, or the change names the directive it needed and why.
