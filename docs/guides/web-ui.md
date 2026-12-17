# Owner web panel

> **When to read this:** before touching anything under `src/web_assets/` or `src/web_static.rs`, and before adding a control, list row, media element, or status message to the web panel.

The panel is a single page of vanilla ES modules embedded with `include_str!` and served by `src/web_static.rs` under a strict CSP. There is no framework, no build step, and no stylesheet preprocessing: what is in `style.css` is what the owner sees. That makes consistency a rule, not a preference, because every ad-hoc value survives forever.

## Design reference

Reviews use the [Apple Design Skill](https://github.com/dickwu/apple-design-skill): 123 Human Interface Guidelines pages plus five review lenses (accessibility, platform conventions, visual craft, interaction, writing). The skill and its curated guides are MIT; the HIG text belongs to Apple, is reproduced from developer.apple.com, and the project is not affiliated with Apple.

The skill is vendored in this repository at `.omp/skills/apple-design` (the upstream clone without its `.git`), so every checkout and CI run has it. To update it, replace the directory with a fresh clone; never edit it in place. Read its `SKILL.md` first, then 8–12 reference pages per review, never the whole directory:

- always: `references/hig/accessibility.md`, `layout.md`, `typography.md`, `color.md`, `dark-mode.md`;
- by screen: `buttons.md`, `text-fields.md`, `pickers.md` for forms; `lists-and-tables.md`, `labels.md` for rows; `settings.md` for the config tab; `feedback.md`, `loading.md`, `writing.md` for states and copy; `motion.md` when anything moves.

Apple's platform conventions (tab bars, sheets, menu bar, Liquid Glass) describe native apps. For this web console apply the principles and foundations, and say in the review which part does not transfer.

The panel follows [`docs/guides/DESIGN.md`](./DESIGN.md): light appearance on Action Blue with the SF Pro text/display stack. The previous dark-appearance deviation is replaced; dark surfaces appear only inside the media lightbox, where pure black is intentional for viewing media. Remaining deliberate deviations, stated in every review and not relitigated: system fonts only, no translucency or blur, no imitation of native controls.

Cite every finding as `page.md › Heading` with measured numbers. Contrast floor is 4.5:1 up to 18 pt and 3:1 at 18 pt or bold (`accessibility.md › Strive to meet color contrast minimum standards`); control boundaries meet 3:1 against their surface (WCAG 1.4.11); hit areas stay at least 44×44 px.

## Hard rules

1. **One design system: light, flat, quiet.** Parchment page background `--bg`, white `--surface` cards, a single Action Blue accent for primary actions. No gradients, shadows, or decorative borders. The media lightbox is the one dark surface.
2. **Tokens only.** Colors, radii, scrollbar colors, and type sizes come from `:root` in `style.css`. A raw `#hex`, `rgb()`, or `rgba()` outside `:root`, or a raw `font-size` in px, is a bug: add a named token instead.
3. **Styles live in `style.css`.** No `style=` attributes. Markup carries classes; CSS carries geometry. The one exception is pointer-driven geometry: the lightbox writes `--lightbox-scale`/`--lightbox-x`/`--lightbox-y` custom properties because a drag cannot live in a static rule; every other value is a class or an attribute.
4. **Classes are a public API.** Reuse the blocks below. A genuinely new component is a new block in `style.css` plus a section in this guide, in the same change.
5. **Rows have one job.** `.actions` holds buttons only. `.fields` holds labeled controls plus their buttons. Putting a labeled input into `.actions` is what produced the misaligned "Роутер / Порог" row; never repeat it.
6. **State lives in attributes.** `hidden`, `disabled`, `aria-selected`, `aria-pressed`. CSS reacts to them; do not invent `is-open`-style classes.
7. **Touch and focus.** Interactive elements are at least 44 px tall, enabled buttons press with `transform: scale(0.95)`, hover is never the only affordance, and `:focus-visible` keeps its 2 px `--primary-focus` ring (2 px `--primary-on-dark` inside the dark lightbox).
8. **Copy.** Russian, sentence case, no emoji, no exclamation marks, no trailing punctuation in labels. Numbers via `formatTime`/`displayValue`.
9. **Long data scrolls.** A textarea or `pre` that can hold unbounded text uses `.mono` (`max-height: 50vh`); a 400 000-character dump must never stretch the page.
10. **Media is explicit.** Use `.chat-media` (`max-height: 320px`, `object-fit: contain`). A photo or sticker sits inside a `.chat-media-frame` button; a video gets a «Раскрыть» `.chat-media-expand` button because its own controls own the click. Both open `.lightbox`, which is a dark full-screen overlay on `--surface-black` with `--surface-tile-1` controls. Mute a video only when it autoplays; autoplay only for `animation`/`video_note`.
11. **No new dependency, no inline script, no new CSP source.** `script-src 'self'`; images may be `data:`; `media-src 'self'`. Anything else needs a security review of `src/web_static.rs`.
12. **Errors are visible and human.** Server failures go through `reportError` into `#error` (`role="alert"`, assertive); progress and confirmations stay in `#status` (`role="status"`, polite). While the app is visible, both live regions stay rendered when empty (CSS removes only their padding via `:not(:empty)`) so assistive technology announces the next change; never hide them with `display: none`. On the auth screen `#status` is `hidden` and auth failures use `#auth-status` (`role="alert"`). Never `console` alone and never a raw response body.

## Tokens

| Token | Value | Use |
|---|---|---|
| `--primary` / `--primary-focus` / `--primary-on-dark` | `#0066cc` / `#0071e3` / `#2997ff` | Action Blue actions and links / focus ring / dark-surface links and focus |
| `--bg` (`--canvas-parchment`) | `#f5f5f7` | page background |
| `--surface` (`--canvas`) | `#ffffff` | cards, inputs |
| `--surface-2` (`--surface-pearl`) | `#fafafc` | list rows |
| `--ink` / `--fg` | `#1d1d1f` | primary text |
| `--muted` / `--border-strong` | `#6b6b6b` (derived from `#7a7a7a` for 4.5:1 on parchment) | meta, hints, labels / control outlines (4.89:1 on parchment, 3:1 control boundaries) |
| `--hairline` / `--border` | `#e0e0e0` | card and row borders, separators |
| `--divider-soft` | `#f0f0f0` | soft separators |
| `--accent` / `--accent-ink` | `var(--primary)` / `var(--on-primary)` | primary action, selection, links / text on accent |
| `--danger` / `--danger-soft` | `#b3261e` / soft | errors, destructive |
| `--warn` / `--warn-soft` | `#6f4e00` / soft | warnings |
| `--body-muted` | `#cccccc` | secondary text on dark surfaces (lightbox only) |
| `--surface-tile-1` / `--surface-tile-2` / `--surface-tile-3` | `#272729` / `#2a2a2c` / `#252527` | dark tiles (lightbox bar) |
| `--surface-black` / `--surface-chip-translucent` / `--on-dark` | `#000000` / `#d2d2d7` / `#ffffff` | lightbox background / dark button border / dark text |
| `--scroll`, `--placeholder` | `#c7c7cc`, `var(--muted)` | scrollbar, placeholder |
| `--font-display` / `--font-text` | SF Pro Display / SF Pro Text stacks with `system-ui`, `-apple-system`, `BlinkMacSystemFont`, `"Segoe UI"`, `sans-serif` | headings / body and controls |
| `--radius-sm` / `--radius-md` / `--radius-lg` / `--radius-pill` | 8 / 11 / 18 / 9999 px | compact controls / rows / cards / pills and badges |
| `--text-xs` / `--text-sm` / `--text-base` / `--text-field` / `--text-lg` / `--text-xl` / `--text-2xl` | 12 / 14 / 17 / 16 / 21 / 28 / 34 px | badges / meta, labels, hints, tabs / body, h3, primary buttons / inputs / h2 / h1 / display |

Weights are 300, 400, 600, and 700 only; 500 is deliberately absent. Soft tokens (`--accent-soft`, `--danger-soft`, `--warn-soft`, `--muted-soft`) are derived in `:root` with `color-mix` and never use raw colors outside `:root`.

## Components

- **Page skeleton**: `<header class="top">` with `<h1>Максут</h1>` and the logout button; `<nav class="tabs" role="tablist">`; `<p class="status" id="status" role="status">` for progress and confirmations plus `<p class="status error" id="error" role="alert">` for failures; one `<main id="panel-*" role="tabpanel" aria-labelledby="tab-*" tabindex="-1">` per tab, all `hidden` except the active one.
- **Tabs**: `.tabs` is a horizontally scrollable 44 px tab bar with a 1 px `--hairline` bottom rule. `<button role="tab" aria-selected="true|false" aria-controls="panel-*">` inside it uses 14 px text at weight 400, muted when inactive, and selected ink with a 2 px `--primary` bottom border at weight 600; exactly one selected and tabbable (`tabindex="0"`, others `-1`). ArrowLeft/ArrowRight/Home/End switch tabs and keep focus on the tab, activation focuses the panel, and the active tab is mirrored in `location.hash` (`#memory`, `#config`, `#chats`, `#tasks`, `#access`) so reloads, logins and browser history keep it.
- **Controls**: every input, select and textarea carries an accessible name — a wrapping `<label>`, a `field()` label, or `aria-label` when the visual label is elsewhere or absent.
- **Card**: `<section class="card">` for a group of related controls; `<details class="card"><summary>` for a collapsible one. Cards are white `--surface` with a 1 px `--hairline` border and 18 px radius, padded 24 px (17 px on mobile), no shadow; summaries are at least 44 px tall at every breakpoint. Cards do not nest.
- **Toolbar**: `.toolbar` for search/select filters above a list and their buttons (for example expand/collapse all plus a changed-key counter); it stacks on mobile.
- **Fields row**: `.fields` for one horizontal group of labeled controls and its buttons. Labels stack above their control (14 px, muted); every checkbox label (in `.fields`, `.toolbar`, or config rows) is a 44 px-min-height row with an 8 px gap and `width: fit-content`; the primary button carries `.primary`. Inputs and selects are 44 px tall with 16 px text, `--surface` fill, `--border-strong` outline and 8 px radius; toolbar search inputs and selects are pill-shaped. Stacks full-width below 900 px.
- **Actions row**: `.actions` for buttons under a card or form. The default button is an Action Blue pill (`--primary` fill, `--on-primary` text, 17 px/400, 11×22 px padding, `--radius-pill`); `.secondary` is a transparent Action Blue outline pill; `.danger` is a transparent `--danger` outline pill. All buttons are at least 44 px tall with a `scale(0.95)` press state. Compact utility buttons (`.toolbar button`, `.top button`, `.chat-media-expand`) use the 8 px radius and `--border-strong` outline; the top logout button uses danger text with a neutral border at 14 px. One primary per section.
- **Lists**: `.topics` / `.settings` for card lists, `.messages` for chat rows. Each row is a white-pearl `--surface-2` tile with a 1 px `--hairline` border and 11 px radius. Each row is one subject: title or labeled field, `.meta` line, controls. Editable fields carry their own label instead of repeating the value as a heading.
- **Config sections**: each section is a `<details class="card">` that opens by default when it contains a changed key, under a toolbar with a changed-key counter and an expand/collapse-all button.
- **Media**: `.chat-media` for `img`/`video`/`audio`; `.chat-media-desc` for the caption; `.chat-media-link` when the file cannot be shown inline. `.chat-media-frame` wraps an openable image or sticker and `.chat-media-expand` labels a video's open action.
- **Media lightbox**: `.lightbox` is a modal `<dialog>` created lazily by `openMediaLightbox(items, index)` in `media-lightbox.js` and appended to `<body>`, so a 5 s chat poll that replaces the message list cannot destroy it mid-view. It is the intentional dark surface: `--surface-black` background, `--on-dark` text, `--surface-tile-1` bar with a dark tile border, `--surface-tile-2` scrollbar on `--surface-tile-1`, `--body-muted` captions and counters, `--primary-on-dark` links, inline `code` on `--surface-tile-2` with `--on-dark` text, dark utility buttons (`--surface-tile-1` fill, `--surface-chip-translucent` border, `--on-dark` text), and a `--primary-on-dark` focus ring. It reuses `/api/chats/{id}/media/{id}`, shows one item with `.lightbox-counter` and `.lightbox-caption`, navigates by swipe on the stage or an image, by ←/→ when focus is outside the player, and by «Назад»/«Вперёд» (a video keeps its own gestures and arrow keys), closes on Esc, a background tap or a downward swipe, and zooms images 1–4× (wheel, `+`/`-`, «Крупнее»/«Мельче», double click) with bounded pan; a failed media fetch replaces the player with «не удалось открыть медиа» instead of a broken image. On close it focuses the trigger, or the `.messages-host` (`tabindex="-1"`) when the 5 s poll already replaced that row.
- **Message text**: `.body` and `.chat-media-desc` go through `appendInlineText` (`message-text.js`): a backtick span becomes `<code>`, `[text](https://…)` becomes a link, and every other character stays literal, so `<`, `>` and `&` cannot break the panel. Both stay within `max-width: 72ch` while the row card keeps full width.
- **Badges**: `.badge` with `.owner` / `.changed` / `.bad` / `.warn` / `.muted`; sentence case, no uppercase transform, and they follow the text they qualify, never replace it.
- **Hints**: `.hint` for empty states and behavior notes ("применяется после рестарта").

## Workflow: idea → feature → review → e2e

A panel change moves through four stages. Each leaves an artifact; "done" means all four exist.

1. **Idea.** An issue or a PR paragraph before code: what the owner sees, the problem, acceptance criteria, the states (empty, loading, error, long content), and the HIG pages it touches. A layout change of an existing tab needs a before/after sketch. No code in this stage.
2. **Feature.** Implementation under the hard rules: tokens, `.fields`/`.actions`, attribute states, semantic markup, no new dependency. A new component adds its block to `style.css` and its bullet to this guide in the same change.
3. **Review by the guide.** Run the Apple Design Skill over the changed screens and this guide over the diff. Findings use the skill's format — What / Why (`page.md › Heading`) / Fix — split into Critical, Improvements, Craft notes. Numbers are mandatory: contrast ratios, target sizes, breakpoints. A finding may be refuted with code or HIG evidence; record the refutation. "Looks fine" is not a review.
4. **E2E.** `timeout 600 cargo-slot cargo test web_api`; `the_panel_answers_over_a_real_socket` binds a real TCP listener and walks page → embedded assets → first-run setup → authenticated API. Then the browser gate below. A visual change without screenshots is unverified.

## Verification

1. `timeout 600 cargo-slot cargo test web_api`: router, CSP, auth, embedded assets, the real-socket test.
2. Open the panel at **1365×900** and **390×844**: the affected tab, its empty state, the long-content case; nothing overflows horizontally.
3. Console must be clean, especially of CSP refusals (`media-src`, `img-src`, `script-src`).
4. Toggle every state the change introduces (disabled, selected, error) and confirm focus rings.
5. If the change touches media, play it: `readyState >= 2`, `currentTime` advances, sound on unless autoplaying.
6. If the change opens an overlay, walk it: open a photo, reach the last item with a swipe and with →, zoom to 4× and back, close with Esc, a background tap and a downward swipe, and confirm focus returns to the message list instead of `<body>`.

## Review checklist

- No raw color/radius/font-size outside `:root`; no new one-off class in HTML without a rule in `style.css`.
- `.actions` contains buttons only; labeled controls live in `.fields` or under a plain `<label>`.
- Both breakpoints checked; nothing overflows horizontally; hit targets ≥ 44 px.
- Copy is Russian, sentence case, emoji-free; errors reach `#error`, progress `#status`; every control has an accessible name.
- Findings cite `page.md › Heading` with numbers; the CSP in `src/web_static.rs` is unchanged, or the change names the directive it needed and why.
