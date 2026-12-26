# Owner web panel

> **When to read this:** before touching anything under `src/web_assets/` or `src/web_static.rs`, and before adding a control, list row, media element, or status message to the web panel.

The panel is a single page of vanilla ES modules embedded with `include_str!` and served by `src/web_static.rs` under a strict CSP. There is no framework, no build step, and no stylesheet preprocessing: what is in `style.css` is what the owner sees. Consistency has to be enforced in the CSS and tests because every ad-hoc value stays in the bundle.

## Design reference

Reviews use the [Apple Design Skill](https://github.com/dickwu/apple-design-skill): 123 Human Interface Guidelines pages plus five review lenses (accessibility, platform conventions, visual craft, interaction, writing). The skill and its curated guides are MIT; the HIG text belongs to Apple, is reproduced from developer.apple.com, and the project is not affiliated with Apple.

The skill is vendored in this repository at `.omp/skills/apple-design` (the upstream clone without its `.git`), so every checkout and CI run has it. To update it, replace the directory with a fresh clone; never edit it in place. Read its `SKILL.md` first, then 8 to 12 reference pages per review, never the whole directory:

- always: `references/hig/accessibility.md`, `layout.md`, `typography.md`, `color.md`, `dark-mode.md`;
- by screen: `buttons.md`, `text-fields.md`, `pickers.md` for forms; `lists-and-tables.md`, `labels.md` for rows; `settings.md` for the config tab; `feedback.md`, `loading.md`, `writing.md` for states and copy; `motion.md` when anything moves.

Apple's native platform conventions (tab bars, sheets, menu bar, Liquid Glass) apply to native apps. For this web console, apply the principles and foundations, and note in the review which native rules do not transfer.

The panel uses a dark graphite default (`color-scheme: dark light`) on `--bg` (`#0f0f11`), `--sidebar-bg` (`#141417`), `--surface` (`#18181b`), and `--surface-2` (`#202024`) with `--accent` (`#3b9eff`) links and focus rings, plus `@media (prefers-color-scheme: light)` overrides on `#f5f5f7` page background, white cards (`#ffffff`), and `#f4f4f6` rows. Filled primary buttons keep `#0066cc` with white text in both appearances. The media lightbox stays dark in both appearances. System fonts only, no translucency or blur, no imitation of native controls.

Cite every finding as `page.md › Heading` with measured numbers. Contrast floor is 4.5:1 up to 18 pt and 3:1 at 18 pt or bold (`accessibility.md › Strive to meet color contrast minimum standards`); control boundaries meet 3:1 against their surface (WCAG 1.4.11); control height is `32 px` on fine pointers (`--control-h: 32px`) and `44 px` on coarse touch pointers (`@media (pointer: coarse)`).

## Hard rules

1. **One design system: dark graphite default, flat, quiet.** `#0f0f11` page background, `#141417` sidebar, `#18181b` cards, and `#202024` inset rows in dark appearance, switching to light tokens under `prefers-color-scheme: light`. One blue accent (`#0066cc` for filled primary buttons, `#3b9eff` for text, outlines, and focus on dark). No gradients, shadows, or decorative borders. The media lightbox stays dark in both appearances.
2. **Tokens only.** Colors, radii, scrollbar colors, control height, and type sizes come from `:root` in `style.css`. A raw `#hex`, `rgb()`, or `rgba()` outside `:root`, or a raw `font-size` in px, is a bug: add a named token instead.
3. **Styles live in `style.css`.** No `style=` attributes. Markup carries classes; CSS carries geometry. The one exception is pointer-driven geometry: the lightbox writes `--lightbox-scale`/`--lightbox-x`/`--lightbox-y` custom properties because a drag cannot live in a static rule; every other value is a class or an attribute.
4. **Classes are a public API.** Reuse the blocks below. A genuinely new component adds its block to `style.css` and a bullet to this guide in the same change.
5. **Rows have one job.** `.actions` holds buttons only. `.fields` holds labeled controls plus their buttons. Never mix a labeled input into `.actions`.
6. **State lives in attributes.** `hidden`, `disabled`, `aria-selected`, `aria-pressed`, `aria-current`, `aria-expanded`, `data-auth`. CSS reacts to them; do not invent `is-open`-style classes.
7. **Density, touch, and focus.** Interactive controls use `min-height: var(--control-h)` (`32 px` on desktop, `44 px` under `@media (pointer: coarse)` with `16 px` input text). Enabled buttons press with `transform: scale(0.95)`, hover is never the only affordance, and `:focus-visible` keeps its 2 px `--primary-focus` ring (`#3b9eff` on dark, `#0071e3` on light). Controls busy during async work use `aria-disabled="true"` and guarded handlers rather than native `disabled`, so keyboard focus does not drop to `<body>`.
8. **Copy.** Russian, sentence case, no emoji, no exclamation marks, no trailing punctuation in labels. Numbers via `formatTime`/`displayValue`/`formatUsd`/`pluralRu`.
9. **Long data scrolls.** A textarea or `pre` that can hold unbounded text uses `.mono` (`max-height: 50vh`); a 400 000-character dump must never stretch the page.
10. **Media is explicit.** Use `.chat-media` (`max-height: 320px`, `object-fit: contain`). A photo or sticker sits inside a `.chat-media-frame` button; a video gets an open button (`.chat-media-expand`) because its own controls own the click. Both open `.lightbox`, a dark full-screen overlay with a top control bar, left/right navigation arrows on the stage, and a caption-only bottom bar. Mute a video only when it autoplays; autoplay only for `animation`/`video_note` when reduced motion is not set.
11. **No new dependency, no inline script, no new CSP source.** `script-src 'self'`; images may be `data:`; `media-src 'self'`. Anything else needs a security review of `src/web_static.rs`.
12. **Errors are visible and human.** Server failures go through `reportError` into `#error` (`role="alert"`, assertive); progress and confirmations stay in `#status` (`role="status"`, polite). While the app is visible, both live regions stay rendered when empty (CSS removes only their padding via `:not(:empty)`) so assistive technology announces the next change; never hide them with `display: none`. On the auth screen `#status` is `hidden` and auth failures use `#auth-status` (`role="alert"`). Never `console` alone and never a raw response body.

## Tokens

| Token | Dark default (`:root`) | Light (`prefers-color-scheme: light`) | Use |
|---|---|---|---|
| `--primary` / `--primary-focus` / `--primary-on-dark` | `#0066cc` / `#3b9eff` / `#3b9eff` | `#0066cc` / `#0071e3` / `#3b9eff` | filled CTA / focus ring / dark links and accents |
| `--bg` / `--sidebar-bg` | `#0f0f11` / `#141417` | `#f5f5f7` / `#ececef` | page background / navigation sidebar |
| `--surface` / `--surface-2` | `#18181b` / `#202024` | `#ffffff` / `#f4f4f6` | cards / inset rows and utility button fill |
| `--field-bg` | `#141417` | `#ffffff` | inputs, selects, textareas |
| `--surface-hover` / `--surface-selected` | `#27272c` / `#25252b` | `#e8e8ed` / `#ffffff` | pointer hover / active nav or segmented control |
| `--ink` / `--fg` / `--muted` | `#f4f4f5` / `#f4f4f5` / `#a1a1aa` | `#18181b` / `#18181b` / `#52525b` | primary text / meta, hints, labels |
| `--border` / `--hairline` / `--border-strong` | `#2a2a30` / `#27272a` / `#3f3f46` | `#d4d4d8` / `#e4e4e7` / `#a1a1aa` | card borders, row dividers / control outlines |
| `--link-accent` / `--tab-accent` / `--accent` | `#3b9eff` | `#0066cc` | links, selected tabs, outline buttons, `.badge.changed` |
| `--danger` / `--warn` | `#f87171` / `#eab308` | `#b91c1c` / `#a16207` | errors and destructive actions / warnings |
| `--surface-black` / `--surface-tile-1` / `--surface-tile-2` | `#09090b` / `#18181b` / `#27272a` | same | lightbox backdrop / lightbox bar / lightbox hover |
| `--control-h` | `32px` (`44px` on `pointer: coarse`) | same | shared control height |
| `--radius-xs` / `--radius-sm` / `--radius-md` / `--radius-lg` / `--radius-pill` | `4 / 6 / 8 / 12 / 9999 px` | same | small elements / controls and buttons / rows / cards / search and badges |
| `--text-xs` / `--text-sm` / `--text-base` / `--text-field` / `--text-lg` / `--text-xl` / `--text-2xl` | `12 / 13 / 14 / 14 / 17 / 20 / 24 px` (`--text-field: 16px` on touch) | same | badges / controls and meta / body / inputs / h2 / h1 / display |

Weights are 400, 600, and 700 only; 500 is absent. Soft tokens (`--accent-soft`, `--danger-soft`, `--warn-soft`, `--muted-soft`) are derived in `:root` with `color-mix`.

## Components

- **App shell**: `.shell` wraps `<aside class="sidebar">` (`<header class="top"><h1>Максут</h1></header>`, `<nav class="tabs" role="tablist">`, and `.sidebar-footer` holding `#sidebar-spend` and `#logout`) and `<div class="workspace">` (`#status`, `#error`, `#auth`, and the five `<main id="panel-*" role="tabpanel">` panels). On viewports `>= 900 px` the sidebar is a sticky `220 px` left rail showing all-chats LLM spend for the current display day and 7-day window (`GET /api/usage/summary`, refreshed every 60 s) above `#logout`; below `900 px` it collapses into a sticky top bar with horizontal scrollable tabs. On the auth screen `body[data-auth="true"]` hides the sidebar and centers `#auth`.
- **Tabs**: `.tabs` holds `<button role="tab" aria-selected="true|false" aria-controls="panel-*">` with roving `tabindex`. Arrow keys, Home, and End switch tabs and mirror the active tab in `location.hash` (`#memory`, `#config`, `#chats`, `#tasks`, `#access`).
- **Buttons**: all buttons (`button`, `button.primary`, `button.secondary`, `button.danger`, `button.ghost`, `button.ghost.danger`) share `min-height: var(--control-h)`, `border-radius: var(--radius-sm)` (`6 px`), and `font-size: var(--text-sm)`. `button.primary` uses `--primary` fill and `--on-primary` text with weight 600 for the primary action of a section; `.secondary` uses `--border-strong`, `.danger` uses a soft `--danger-soft` outline with tinted hover, `.ghost` is borderless muted text for reset actions, and `.ghost.danger` keeps per-row actions like `Забыть` quiet until hover. Row buttons never stretch full width on mobile; only `.auth .actions button` stretches.
- **Card**: `<section class="card">` or `<details class="card"><summary>` on `--surface` with `1 px solid var(--border)` and `12 px` radius, no shadow. Cards do not nest.
- **Config rows**: each `<details class="card config-section">` holds a flat single-column `ul.settings` list of `li.config-row` items separated by `--hairline` dividers (left `.config-info`, right `.config-control` with compact input and inline `.config-actions`). `Сохранить` stays hidden until a row is edited; `Сбросить` appears only when changed or dirty. Unsaved drafts and open sections survive filter and save reloads.
- **Chats split-view**: `.chats-layout` renders a two-column split view at `>= 960 px` with sticky `.chat-list-pane` (`#chat-search`, `#chats-defaults`, clickable `#chat-list` using `.chat-list-item[aria-current="true"]`) on the left and `#chat-panel` on the right; below `960 px` `#chat-select` replaces `#chat-list`. `#chat-panel` groups the chat title, meta, group toggle, and router controls into one `.chat-settings.card` above `#chat-memory-view`. Message rows place meta and the badges (`забыто` from `FLAG_FORGOTTEN`, `вне недавнего контекста` for historical `compacted_at`) together with `Забыть` for every non-forgotten row in `.message-head`, and `.messages-more` auto-loads older pages via `before_id` cursor pagination on scroll (with a fallback button). The selected chat view has no summary card or summary controls; chat meta omits summary counters.
- **Tasks rows**: each `li.task-row` shows a compact `.task-summary` (chat name, status badges, schedule and spend meta, single-line `.task-preview`, and inline actions `Изменить`, `Запустить`, `История`, `Удалить`). Clicking `Изменить` expands `.task-editor` with prompt, cron, daily limit, enabled checkbox, dirty-gated `Сохранить`, upcoming runs disclosure, and last run preview.
- **Media lightbox**: `.lightbox` is a lazily created modal `<dialog>` appended to `<body>` so 5 s chat polling cannot destroy it mid-view. Its grid has three rows: `.lightbox-top` (counter on the left; zoom `−`/`+` and close `×` on the top right), `.lightbox-stage` (centered `.lightbox-media` plus left/right edge `.lightbox-nav.lightbox-prev` and `.lightbox-nav.lightbox-next` arrows), and `.lightbox-bar` (caption only, hidden when empty), plus a direct-child `.visually-hidden` polite live region inside `<dialog>`.
- **Message text**: `.body` and `.chat-media-desc` go through `appendInlineText` (`message-text.js`): backtick spans become `<code>`, `[text](https://…)` becomes a link, and everything else stays literal.
- **Badges**: `.badge` with `.owner`, `.changed` (`--link-accent`), `.bad`, `.warn`, `.muted`; sentence case, placed after the text they qualify.

## Verification

1. `timeout 600 cargo-slot cargo test web_api`: router, CSP, auth, embedded assets, and real-socket test.
2. `make e2e-web` (or `timeout 120 nix-shell --run "python3 tools/e2e_web_ui.py --require"`): runs the panel in headless Chromium against the hermetic local mock server with the production CSP. Also run `nix-shell --run "node --check src/web_assets/*.js"` so every module parses.
3. Open the panel at **1365×900** and **390×844** across all five tabs: no horizontal overflow, clean console, focus rings visible.
4. Toggle dirty/disabled/selected/expanded states (config edit, task expand, chat switch, light/dark preference).
5. Open the media lightbox: confirm controls sit in the top bar and stage sides (none at the bottom), zoom and step through items, close with Esc or backdrop click, and verify focus returns to the message list.

New controls, state transitions, or UI bugfixes add a matching deterministic check in `tools/e2e_web_ui.py`. The manual steps above cover visual and responsive behavior that the automated checks do not assert.
