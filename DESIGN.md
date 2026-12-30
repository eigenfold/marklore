# Marklore Gate Chrome — DESIGN.md

Checked against the gate's screenshots. Read it before any chrome change. The note body follows Electron; its numbers, text rendering and images are in §15 (added 2026-11-28 after a cross-validated audit: the body had been left as "same as Electron" with no numbers, and drifted).

## 1. Design Thesis & Visual Atmosphere

Marklore's chrome is a quiet, dense local notebook desk: warm neutral paper and panel surfaces with one restrained teal accent, engineered so every bar, tree, menu, and dialog recedes behind the Markdown prose.

- **Surface budget**: >= 90% neutral warm grey/paper surfaces; <= 10% teal accent reserved strictly for primary actions, active location, focus rings, and interactive link state.
- **Density**: High-efficiency desktop density (`28 px` list rows, `32 px` controls, `40 px` topbar) with `4 px` grid rhythm; never inflate chrome with marketing padding.
- **Contrast**: WCAG AA minimum (`>= 4.5:1` body/UI text, `>= 3:1` icons, focus rings, and control edges) in both Light and Dark themes.
- **Texture**: Flat matte solid surfaces only; no decorative gradients, blur/glassmorphism, noise textures, or brand billboards.

## 2. Reference Split: Electron vs. Gate Chrome

- **Stays exactly as Electron** (do not redesign; numbers and checks in §15): rendered note body (`--reading-paper`, `--reading-ink`, line heights, heading scale, lists, quotes, tables, code blocks, details, frontmatter properties, KaTeX math, selection & find-hit highlights, broken-link dashed underline), the 6 muted tab-group hues (`tab-bar.css`), and the thin `4 px` reading scrollbar.
- **One body exception — diagrams** (Mermaid via Ondine). Electron passes no size options and only caps width, so a top-down flowchart is drawn at 16 px text and its full height (e.g. 457 × 1138 px). The gate draws them like a figure, not a page:
  - Render with Ondine `fontSize` = 0.8 × note size (13 px at 16 px), `responsive: false`, `maxWidth` = column width; never scale up.
  - Height cap `H = min(480 px, 60 % of the viewport)`. If the diagram fits at scale ≥ 0.8, scale it down to fit. Otherwise draw it at 0.8 inside an `H`-tall frame, clipped, with a `32 px` fade at the bottom edge.
  - A clipped or scaled diagram shows, on hover/focus, a `28×28` `expand` icon button (top right of the frame); clicking the diagram or the button opens a full-window viewer: fit to window, wheel/pinch zoom 25–400 %, drag to pan, `0` resets, `Esc` closes. In Edit the source stays one click away (`code` icon) as in Electron; in Read there is no source button, a click opens the viewer, and the caret never opens the source (Read cannot move the caret out again).
  - Diagram colours follow Electron's `--ondine-*` mapping (`diagrams.css`); text never smaller than 10 px on screen.
- **Folder index lists** (`_目录.md`, `SUMMARY.md`): the note's own headings, prose and properties stay in the §15 reading font (with Read-mode heading folds hiding enclosed prose and list bands alike), while each link list renders as a **Bounded Contents Band**, names, counts and controls in chrome type (`ui_font()`), excerpts in the reading font, sizes as in §4 (§3 tokens, `4 px` radius, `1.6`-stroke SVGs) inside the reading column:
  - Bounded top and bottom by `1 px` `line` hairlines with no box or shadow; top eyebrow `目录 · N 项` (`chrome-xs`, `muted`, `tabular-nums`) with a quiet `24×24` expand/collapse-all toggle when expandable rows exist; in Edit mode two `24×24` icon buttons, `新建页面` (`plus`) and `新建文件夹` (`folder`), sit before it on every band, the empty one included. The eyebrow line always reserves the `24 px` icon box, so a band is the same height in Read and Edit.
  - Subfolders start collapsed with `N 页`; in-folder sub-pages keep the `<= 12` auto-open threshold.
  - The fold guide lines here and on the start page are those of a note's section folds (`foldguide.rs`): `24 px` hit width, the same resting and lit colours and easing. A line is one folder over its whole height, lights that folder's triangle too, and folds it on mouse down.
  - Every band closes with the hairline only, in Read and Edit, so switching modes moves nothing; the inline input for a new page or folder opens where the new row lands. An index with no list run shows one empty band after the last prose (`暂无页面` in Read; in Edit its eyebrow carries the two buttons). `未列入目录 · N` attaches `8 px` below the last band, before trailing prose.
- **Led by the gate** (designed here first, ported back to Electron afterwards; Electron is not the model): the folder index page (role, list, new-page actions, measuring; owner 12-09).
- **Owned by this `DESIGN.md`**: all app chrome — topbar, tab strip, top-right toolbar, library sidebar/tree, outline panel, breadcrumb & menu, context & export menus, selection bubble, color picker, find bar, link box, link picker, link preview, backlinks card, dialogs, settings panel, toasts, tooltips, table sort buttons, and chrome scrollbars.

## 3. Color Palette & Semantic Roles

All chrome reads from one Rust token module (`theme.rs`); raw hex literals outside `theme.rs` are forbidden.

| Token | Light | Dark | Allowed Chrome Roles |
| :--- | :--- | :--- | :--- |
| `bg` | `#f6f5f1` | `#202523` | Recessed field fills (search, text inputs, selects, size steppers) |
| `paper` | `#fffefa` | `#242a27` | Floating surfaces (menus, popovers, bubble, dialogs, settings), primary button text |
| `panel` | `#eeede7` | `#1b211e` | Docked chrome (topbar, library sidebar, outline dock), modal list wells |
| `ink` | `#292e2d` | `#dbe0d8` | Primary chrome labels, active icons, dialog/section headings |
| `muted` | `#68716e` | `#a5b3a9` | Secondary labels, shortcuts, breadcrumbs, resting icons, placeholders |
| `line` | `#dcded6` | `#3d4840` | `1 px` docked dividers, control hairlines, library tree indent guides, dark floating outlines |
| `accent` | `#246d5d` | `#9ed1b7` | Primary CTA fill, focus ring, active nav/tree/outline text, on-switch, drop marker |
| `accent-hover` | `#1e5c4e` | `#8ac4a7` | Primary CTA hover fill |
| `accent-soft` | `#246d5d24` | `#9ed1b724` | Active toggle/search-hit wash, badge tint (14% alpha) |
| `hover` | `#e3e9df` | `#344338` | Interactive hover fill for buttons, rows, tabs, active nav/tree/outline row bg |
| `pressed` | `#d5dfd0` | `#2b382f` | Pointer-down feedback fill on neutral interactive controls |
| `danger` | `#a63b31` | `#f8aaa0` | Destructive CTA fill, destructive menu label, validation error text/ring |
| `danger-hover` | `#8e3128` | `#e5958a` | Destructive CTA hover fill |
| `danger-soft` | `#a63b311a` | `#f8aaa01f` | Destructive menu row hover tint |
| `diff-add` | `#2f7a3e` (ink `#22602f`) | `#8fd69b` | Added text and accepted state in AI review diffs: bar, ink; washes at 18% (block), 12% (source line), 28% (changed word). A green of its own, never `accent` |
| `diff-del` | `#a63b31` (ink `#8e3128`) | `#f8aaa0` | Removed text and rejected state in AI review diffs: same hue as `danger`; washes at 14% (block), 10% (source line), 23% (changed word) |
| `tab-active` | `#fffefa` | `#2e3632` | Active tab fill (neutral; never carries accent or group hue) |
| `tab-inactive` | `#e4e3de` | `#232926` | Resting inactive tab fill |
| `tab-inactive-hover` | `#dcdcd6` | `#2b332f` | Hovered inactive tab fill |
| `toast-bg` | `#292e2d` | `#2e3632` | Toast surface (calm dark neutral in both themes) |
| `toast-fg` | `#fffefa` | `#dbe0d8` | Toast label and action text |
| `scrim` | `#0000005c` | `#00000085` | Full-window modal backdrop behind `L3` dialogs |

**Deviations from Electron**:
- `toast-bg` (dark) uses `#2e3632` instead of Electron's inverted `var(--ink)` (`#dbe0d8`), eliminating blinding white toast bars over dark notes.
- `tab-active` (dark) uses `#2e3632` instead of Electron's `20%` mix (`#494e4a`), keeping the active tab calm on `#1b211e`.
- `pressed`, `accent-soft`, and `danger-soft` are formalized as tokens so components never hardcode ad-hoc alpha blends.
- `diff-add` / `diff-del`: review diffs keep the usual green = added, red = removed reading, toned to this palette; `accent` teal is not reused for "added", since it already means interactive / current location.

## 4. Typography Scale (Chrome Only)

- **Which font** (owner 2026-12-22): a preview of a note's text (the excerpt under a name on an index page, the note in a hover preview) uses the reading font; everything else, names, counts, labels, controls, search hits and backlink lines, uses the UI font, on every page.
- **Size of note lists** (updated for unified sizes): the start page, index pages and generated folder pages use the file tree's rows. Names share `ui_size` (`sm`) with the tree, tabs and outline; excerpts are `1 px` smaller (`xs`); labels and counts follow `UiScale`. Reading size and window width do not scale the rows.
- **UI family**: the system stack, `"Segoe UI"` for Latin with `"Microsoft YaHei"` for Chinese (`"PingFang SC"` on macOS), returned by one `ui_font()` helper. Both are hinted for 11–13 px on Windows. Electron's bundled Inter + Noto Sans SC is not adopted (Noto Sans SC alone is over 10 MB and unhinted at these sizes); revisit only if side-by-side screenshots after the polish pass show the letterforms still stand out.
- **Mono family**: `"Consolas"` via one `mono_font()` helper — used only for hex inputs, paths in tooltips, and the `Aa` toggle.
- **Numeric alignment**: `tabular-nums` mandatory on `px` text-size steppers, find match counts (`3/12`), backlink badges, and link counts.
- **Weights on the system stack** (added 2026-11-28): Microsoft YaHei has only 290 / 400 / 700, Segoe UI no 500. So: no `500` anywhere (it draws as 400); `600` only on `md`/`lg` heads, where YaHei's 700 reads as intended; at `xs`/`sm` (tabs, tree, outline, badges) active and selected state is shown by `ink`/`accent` colour and the selected fill at `400`, as Electron does — never by 600, which turns 11–12 px Chinese into 700 bold. The table below is read with this rule at the default `ui_size = 12 px`.

All chrome text sizes derive from one setting, `ui_size` (`10–16 px`, default `12 px`), inside `shell_style::ui_scale()`, which returns a `Copy` `UiScale`. `scripts/design-lint.sh` enforces zero text-size literals outside `shell_style.rs`. Reading body text (`body_size`, `4–36 px`, default `18 px`) and link preview cards (`preview_size`, `4–36 px`, default `18 px`) are independent whole-pixel settings with no font-base multiplier or viewport-width scaling.

| Role | Formula (`ui = ui_size`) | Default (`12 px`) | Weight | Chrome Surfaces |
| :--- | :--- | :--- | :--- | :--- |
| `xs` | `ui - 1`, lh `round(s * 1.45)` | `11 px` / `16 px` | `400` | Eyebrows (`0.06 em` tracking), breadcrumbs, kbd shortcuts, path meta, row hints, excerpts |
| `sm` | `ui`, lh `round(s * 1.35)` | `12 px` / `16 px` | `400` | Tabs, library tree, outline, badges, tooltips, find count, snippet text |
| `md` | `ui + 1`, lh `round(s * 1.5 / 2) * 2` | `13 px` / `20 px` | `400` / `600` | Menu items, inputs, selects, buttons, settings labels & section heads (`600`), dialog body |
| `lg` | `ui + 4`, lh `round(s * 1.5)` | `16 px` / `24 px` | `600` | All modal dialog titles and Settings header title |

**Deviation from Electron**: collapsed Electron's 12 scattered chrome sizes (`10–25 px`, incl. `10.5/11.5/12.5/13.5 px`) into 4 integer steps derived from `ui_size`, and unified `15 px`/`18 px` dialog titles at `ui + 4`.

## 5. Spacing Grid & Layout Geometry

- **Grid**: `4 px` multiples ONLY: `0, 4, 8, 12, 16, 20, 24` px. `2 px` is allowed strictly for inner track/thumb insets (switch thumb, active color-bar, scrollbar edge inset). Values `3, 5, 7, 9, 10, 14, 18, 22 px` are banned.
- **Topbar & derived heights**: derived from `ui_scale()` in `shell_style.rs` so rows and controls scale smoothly across `ui_size = 10–16 px` with no lower-limit clamps: `row_h = md.lh + 8` (`24–34 px`, `28 px` at 12), `control_h = md.lh + 12` (`28–38 px`, `32 px` at 12), `topbar_h = control_h + 8` (`36–46 px`, `40 px` at 12), `settings_header_h = lg.lh + 24` (`48 px` at 12), `card_header_h = md.lh + 16` (`36 px` at 12), `peek_footer_h = xs.lh + 12` (`28 px` at 12), `badge_h = xs.lh + 4` (`20 px` at 12). Fixed text-bearing widths (`style_width_zh/en`, `image_bar_label_w`) scale proportionally from `12 px`; the find bar's reserved width (`find_bar_chrome_w`) measures the currently displayed count/error text with `tabular-nums` (`find_count_w_for`) and the Read-mode text button. Standard icon boxes derive from `ui_size` (`row_h`, `28×28` at 12) uniformly across every bar; compact boxes, spacing, radii, scrollbar, switches, swatches, and drag areas stay fixed.
- **Sidebars (Library & Outline)**: `224 px` at `> 1000 px`, `188 px` at `761–1000 px`, `212 px` floating overlay at `<= 760 px`; panel padding `12 px` vertical / `8 px` horizontal, `8 px` gap between header and list.
- **Viewport margins**: `16 px` minimum inset for modals; `8 px` clamp margin for menus/popovers (`12 px` for tooltips and link preview).

## 6. Border Radius (3 Steps + Pill)

- **`r-sm` = `4 px`**: buttons, inputs, selects, menu/tree/outline/picker rows, color swatches, inline rename box, tab close target.
- **`r-md` = `8 px`**: tabs, selection bubble, find bar, link box, menus, link picker, color picker, backlinks card, link preview, toasts, tooltips, modal list wells.
- **`r-lg` = `12 px`**: modal dialogs and Settings panel.
- **`r-pill` = `999 px`**: backlink count badges, switch tracks & thumbs, scrollbar thumbs.
- **Concentric rule**: nested corner radius = `max(4 px, outer_radius - container_padding)` (e.g., `r-md` `8 px` menu with `4 px` padding holds `r-sm` `4 px` rows).
- **Deviation from Electron**: replaced Electron's 9 chrome radii (`3, 4, 5, 6, 7, 8, 9, 10, 999 px`) with 3 hierarchy levels plus pill.

## 7. Depth, Elevation & Layering

**Hard rule: one depth system per element — border OR shadow, never both.**

| Layer | Surfaces | Light Theme Depth | Dark Theme Depth | Z-Priority |
| :--- | :--- | :--- | :--- | :--- |
| `L0` Docked & Inline | Topbar, sidebars, active tab, inputs, secondary buttons | `1 px solid line`, `0` shadow | `1 px solid line`, `0` shadow | `0` |
| `L1` Compact Floating | Selection bubble, find bar, link box, tooltips, toasts | `0` border, `0 4px 12px #00000014` | `1 px solid line`, `0` shadow | `1` (find, image bar), `2` (bubble, link box, tip), `20` (toast) |
| `L2` Menus & Rich Cards | Context/export/breadcrumb/select menus, link picker, color picker, backlinks, link preview | `0` border, `0 8px 24px #0000001f` | `1 px solid line`, `0` shadow | `2` (menus), `3` (pickers/cards), `15` (modal select) |
| `L3` Modals | Confirmation dialogs, tree dialogs, repair dialog, Settings | `scrim` + `0` border, `0 16px 40px #0000002e` | `scrim` + `1 px solid line`, `0` shadow | `10` |

- **Overlay sidebar (`<= 760 px`)**: uses `L2` shadow on the open edge in Light, `1 px solid line` in Dark.
- **Modal-toast exclusion**: opening any `L3` modal suppresses/dismisses active toasts so toasts never sit behind or collide with a modal scrim.
- **Deviation from Electron**: removed double border+shadow on every popup and active tab, and collapsed 5 disparate gate shadows into 3 light levels plus clean dark hairlines.

### Floating chrome: zones and avoidance

- **Zones**: the editor's top-left (`8 px`) and top-right (`12 px`) corners, `12 px` from the top, belong to the panel toggles (`28×28`, `4 px` apart when paired; on the right the outline toggle sits inside the library toggle); sidebar headers keep the same inset free for them. The top strip of the editor belongs to docked banners (conflict bar, error), padded past the corner toggles. Below the top bar on the right (`8 px` top) is the find bar; bottom centre (`24 px` inset) toasts; the right `12 px` lane the scrollbar; the trailing slot of a heading (`8 px` gap) its backlink badge. Anchored chrome (selection bubble, color picker, link box and picker, formula popover, link preview, backlinks card, tooltips, context menus) floats at its anchor, kept `8 px` inside the viewport (`12 px` for tooltips and previews).
- **Stacking and exclusion**: `L0` docked chrome and banners < `L1` compact floats (find bar, bubble, link box, tooltip) < `L2` overlay docks, menus, pickers, cards < `L3` scrim and dialogs. An open `L3` modal dismisses and suppresses all `L1`/`L2` menus, popovers, tab previews and toasts; opening an `L2` menu closes sibling menus and tab previews.
- **What moves**: the find bar keeps `8 px` from floating corner toggles (`12 px` right margin when clear) and from an open overlay dock, shrinking its input to `64 px` before it would overlap; under a top banner it sits below the banner. The selection bubble opens `8 px` above the selection and flips below when it would hit the viewport top, the Edit-mode toolbar or the find bar. `L3` modals keep a `16 px` viewport inset and stack label and control rows below `560 px` modal width.
- **Placement (`floating::place_floating`)**: the selection bubble, link box, color picker, formula popover and image bar share one placement. (1) Open on the preferred side of the anchor (`8 px` gap; the bubble above, the rest below), aligned to its start (display formulas centred). (2) Flip to the other side when the preferred one does not fit the viewport. (3) When neither fits (an anchor taller than the viewport), sit inside the anchor at the top of what is visible. (4) Keep `8 px` inside the viewport horizontally. (5) Avoid the selection band (the bubble and the Edit-mode toolbar), the find bar and the image bar, with `4 px` clearance; the bubble hides while the color picker is open. (6) Once shown, keep the side while the anchor and viewport stay put, so a popup does not jump while its content changes. A popup is measured on its first frame and fades in once placed.
- **Modals**: a form whose content grows (an error line, language suggestions) keeps its top edge, pinned at `max(16 px, 20%` of the window height`)`, and grows downward.

## 8. Iconography

- **Single set**: Marklore SVG paths (`src/icons.js`, `24×24` viewBox, `stroke-width="1.6"`, round caps/joins, `fill="none"` except theme half-disc). Add matching `1.6`-stroke SVGs for `bold`, `italic`, `strike`, `code`, `chevronUp`, `chevronDown`, `sortNeutral`, `sortAsc`, `sortDesc`, `externalLink`.
- **Fixed box / glyph pairs**:
  - **Compact**: `24×24 px` hit box, `12 px` glyph (`tab-close`, `tree-chevron`, `backlink-badge`, `table-sort`, `search-clear`, `outline fold/expand`, `preview text size`).
  - **Standard**: `row_h` square hit box (`28×28 px` at `ui_size = 12`), `16 px` glyph (`topbar` history/export/settings/theme, `sidebar/outline toggle`, `bubble` tools, `editing toolbar` tools, `find` actions, `dialog/preview close`).
- **Color**: `muted` at rest -> `ink` on hover -> `accent` when toggled on/active.
- **Deviation from Electron**: normalized Electron's `12–18 px` icons and `22–32 px` boxes to 2 pairs, replacing raw Unicode (`×`, `✓`, `↑`, `↓`, `↕`, `↗`), custom `PathBuilder` strokes, and CSS-div theme circles.

## 9. Motion, Delays & Reduced Motion

- **Durations**: `0 ms` active tab press-switch; `100 ms` hover/press fill & color; `140 ms` focus border, theme swap, switch thumb, popover/tooltip opacity; `180 ms` sidebar & modal enter/exit.
- **Easings**: `cubic-bezier(0.22, 1, 0.36, 1)` for geometry/transform; `ease-out` for opacity/color.
- **Delays & safe geometry**:
  - Tooltips: `500 ms` hover delay (info-icon tooltips `300 ms`, §11); instant hide on leave, click, scroll, or keypress.
  - Link preview: `700 ms` rest (`250 ms` Ctrl, `4 px` rest slop, `1000 ms` post-selection quiet, `240 ms` leave grace). Holding Ctrl during a hover-mode rest opens the card within `250 ms`.
  - Link hover before the card (previewable body links only; with "Ctrl" previews only while Ctrl is held): a `12%` `accent` tint (`r-sm`, `2 px` side pad) fades in over `100 ms`; the underline becomes `2 px` (`40%` `accent` over `reading_paper`) and fills with solid `accent` left to right over the last `450 ms` of the rest (the whole `250 ms` with Ctrl). While the card is open its source link keeps the tint and a solid `2 px` underline; on leave the underline drops to `1 px` at once and the tint fades out over `100 ms`. Every preview card (body link, tree, backlinks, search) fades in over `140 ms`, and a list row keeps its hover fill while its card is open. Reduced motion: no fades and no fill progress, final states only. Painted over the laid-out text, never relaying out the note.
  - Arrival mark (the place a preview card was opened for: the words found, a link, a heading, or a whole block without words of its own; every one of several words at once, one mark on each line they run over): once the card has faded in and stands at the place, its line comes in over `180 ms` (geometry easing) and the ground is lit in `accent` at `24%`, held to `1200 ms` and gone `600 ms` later. The line is the choice `预览定位标记`: a `2 px` frame (`r-sm`) closing in from `8 px` outside to `2 px`, thinning to `1 px` as the light goes, or a `2 px` underline drawn from left to right. The thin line stays until the card closes, and it is `code-ink` on words in code (around a whole code block, on the page, `accent`). The one hit the card was opened for decides where it stands, and the others in the block are only marked: when it is further down its block than the card shows (a long table or paragraph), it is brought to the top instead of the block's start. When the fold of a code box hides it, the box is marked, with the other hits in sight, and the card stands at its top. A hit in the definition of a footnote marks the footnote at the end of the note. The underline of a whole block that reaches into sight and goes on below the card is at the lower edge of the part in sight. The card goes to a place again (reopened, previous/next, a link in a pinned card): it plays again; a pin, another size, the rest of the note read or the note changed: it does not; back/forward, or a scroll by hand before the card is there: the thin line alone. `1200 + 600 ms` is longer than the `100–180 ms` steps because those answer a control under the pointer, while here the eye has to find a place it does not know yet; the split view's locate mark has the same times and ground. Reduced motion: the thin line at once, no ground. Painted over the card by a view of its own: no bar, no indent, no lasting ground, so the place is never taken for a quote block or a highlight.
  - Backlinks hover card: `250 ms` open, `240 ms` leave grace.
  - Submenus: `120 ms` open delay, `200 ms` close grace, and a triangular safe corridor from pointer to the open submenu's vertical edge before switching sibling rows.
- **Reduced motion**: when OS reduced-motion is enabled, all chrome durations become `0 ms`, slide transforms are disabled, and smooth scroll turns off.
- **Fold & disclosure motion**:
  - State changes that reveal or hide content (heading sections, `<details>`, long code blocks, folded atoms, outline/tree groups) are continuous: content collapses toward and unfolds from its toggle control, which stays pinned on screen as the anchor during and after the change.
  - Reveal/hide uses clipped height plus opacity (content fades out over the first `60%` on collapse and fades in from `40%` on expand); text is never scaled or transformed (§15 reading surface rule stands).
  - Duration scales by distance: `180 ms` up to `120 px`, growing to `260 ms` at one viewport; distance beyond one viewport is not animated (the first viewport animates, the rest snaps). Geometry easing `cubic-bezier(0.22, 1, 0.36, 1)`; disclosure chevron rotates in `140 ms` together.
  - Content below moves with the clip edge (no end jump), and scroll offset preserves the anchor row's screen `y`.
  - Instant (`0 ms`) with OS reduced motion, for a bulk fold/unfold of more than `8` sections or groups at once (a level of long sections, or of an index page's folder groups, from the outline's fold buttons still animates), and for navigation-driven reveals (find, anchor link, outline jump). Never triggered by scrolling; user input during the animation finishes it at once and acts on the final layout.
- **Deviation from Electron**: consolidated Electron's 5 durations (`100/120/140/160/180 ms`) into 3 and specified submenu delays + safe corridor.

## 10. Interactive Control States

| Control | Default | Hover | Pressed | Focus-Visible | Disabled | Selected / Active |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| Icon button | Transparent, `muted` | `hover` bg, `ink` | `pressed` bg, `ink` | `1 px` `accent` ring, `2 px` out | `0.45` opacity, arrow cursor | `accent-soft` bg, `accent` icon (panel toggles such as sidebar/outline: stay transparent, `accent` icon only) |
| Secondary button | `paper` or `bg`, `1 px` `line`, `ink` | `hover` bg | `pressed` bg | `1 px` `accent` ring, `2 px` out | `0.45` opacity | `hover` bg, `600` weight |
| Primary / Danger CTA | `accent` / `danger` bg, `paper` fg | `accent-hover` / `danger-hover` | `92%` brightness | `1 px` `accent` ring, `2 px` out | `0.45` opacity | — |
| Menu / List row | Transparent, `ink` | `hover` bg (`danger-soft` if destructive) | `pressed` bg | `hover` bg + `2 px` inset `accent` | `0.45` opacity, skipped by keys | `hover` bg + `accent` text + SVG `check` |
| Input / Select | `bg` fill, `1 px` `line`, `ink` | `line` -> `muted` border | — | `1 px` `accent` border, no glow | `0.45` opacity | Open select: `accent` border |
| Switch / Checkbox | `line` track / `paper` box (`1 px` `line`) | `muted` edge | — | `1 px` `accent` ring, `2 px` out | `0.45` opacity | `accent` fill, `paper` thumb / SVG `check` |
| Tab | `tab-inactive`, `muted` | `tab-inactive-hover`, `ink` | Immediate `tab-active` | `2 px` `accent` line along the bottom, inside | — | `tab-active`, `1 px` `line`, `ink` `600` |

- **One focus function**: every indicator comes from `shell_style::focus::ring(radius, kind)` (`Button`, `Row`, `Line`), an absolute overlay that never moves layout; a ring outside a control is concentric with it (`radius + 2 px`). Elements whose focus GPUI tracks and that render without a window use `focus_visible` to turn their own `1 px` edge `accent`.
- **Keyboard only**: button, row and line indicators show only after keyboard input (`focus::visible`, CSS `:focus-visible`); a mouse click never draws them. A text input shows its `accent` border whenever it holds the caret.
- **Large surfaces** (link preview card) show keyboard focus as the `2 px` line under their title bar, not a frame around the card.
- **`border_2` is spelled only in `shell_style.rs`** (`focus::ring`, and `frame_2` for a picked swatch or a drop target); the design lint fails on any other use, except the dashed image drop zone.

## 11. Component Rules (Every Chrome Surface)

- **Sidebar & Library Tree**: `panel` bg, `1 px` inner `line`. Sidebar toggle (`28×28`, `16 px` `folder` SVG) has transparent background on `panel` (never a `reading_paper` patch). Header `32 px` tall, `chrome-xs` `600` `muted`. Rows `28 px` tall (`chrome-sm`), `12 px` indent step, `1 px` `line` guide. Active open note = `hover` bg + `accent` `600` text; keyboard/right-click row selection = `1 px` inset `accent` border only (distinct from open note). Inline rename/new input (`24 px` tall, `r-sm`, `1 px` `accent` border) preserves the `20 px` chevron column so note names stay aligned.
- **Tab Bar & Top-Right Toolbar**: `40 px` bar (`panel` bg, `1 px` bottom `line`, `8 px` horizontal pad, `4 px` gap). Tabs `32 px` tall (`r-md`), `180 px` basis (`100 px` active min, `28 px` inactive min); narrow (`<= 84 px`) hides close & fades edge; tiny (`<= 32 px`) centers initial. A folder's page shows the `12 px` folder icon and the folder's display name (its index page's own heading, else its name on disk), never `_目录.md`; other notes show their file name. Close button (`24×24`, `12 px` SVG) shows only on active, hover, or focus. Right toolbar: optional `history` back/forward, `1 px × 16 px` divider, then `export`, `settings`, `theme` — all `28×28` with `16 px` SVGs and `4 px` gap. A window started by opening a file (its tabs are not kept) shows a `28 px` label left of the mode switch: `16 px` `clock` in `accent`, `临时窗口` in `chrome-sm` `ink`, `accent-soft` fill; up to `900 px` only the icon. The window title carries the same words; the taskbar icon stays as it is. A lone file outside a library shows its tab like any other (Electron always shows the tab bar); never render developer debug strings.
- **Top-Bar Mode Switch**: shows `阅读` / `编辑` by default (`Ctrl+3` still enters Source with neither button selected while hidden); the Editing setting `顶栏显示「源码」按钮` (`show_source_button`, default off) restores the third button immediately.
- **Context & Export Menus**: `L2` surface, `min-w 200 px`, `4 px` outer pad, `28 px` rows (`8 px` x-pad, `r-sm`), `chrome-md` label + right-aligned `chrome-xs` `muted` shortcut. Group related actions with `8 px` gaps first; at most 3 horizontal `1 px` dividers. Destructive actions (`删除`, `移除`, `移到回收站`) use `danger` text and `danger-soft` hover. Never ship permanently disabled `"暂不支持"` stub entries above active items.
- **Selection Bubble**: `L1` surface, `4 px` pad, `r-md`, `4 px` gap, `28×28` buttons (`16 px` SVG for all 8 actions including Bold/Italic/Strike/Code — no text letters). At most 2 `1 px × 16 px` dividers (`B I S` | `Highlight Color` | `Link Code Math`). Highlight & color buttons show a `16×2 px` bottom bar in the remembered color.
- **Color Picker**: `L2` surface (`paper` bg, `r-md`), `216 px` wide, `12 px` pad, `12 px` vertical gaps. 6 borderless `24×24` (`r-sm`) swatches with `4 px` gap; the active swatch gets a `2 px` `muted` frame (`frame_2`), the keyboard-focused one the focus ring. Custom row (`28 px` tall): `20 px` color preview dot + `mono_font()` `12 px` hex input + `应用` ghost button; bottom full-width `28 px` ghost clear button (`muted` -> `ink`).
- **Find Bar**: `L1` surface, `8 px` from editor top-right, `4 px` pad, `r-md`, `4 px` gap. `200 px` wide, `row_h` tall `bg` input (`r-sm`, `0` border at rest, `1 px` `accent` on focus, `danger` on zero hits), `tabular-nums` `chrome-sm` count measured against the displayed text (`find_count_w_for`), `row_h` square `Aa`/`ab`/`.`* toggles, and `row_h` square `16 px` SVG `chevronUp`/`chevronDown`/`close`. Its total height (`find_bar_height`) includes the `1 px` dark border and is shared by wrapping, editing toolbar placement, and popups.
- **Dialogs (`ModalDialog`, `AskLinks`, `PickFolder`, `Repair`)**: `L3` surface, `440 px` wide, `20 px` pad, `16 px` gap, `r-lg`. Title always `chrome-lg` (`16 px` `600`). Description `chrome-md` `muted`. Embedded lists sit in borderless `panel` wells (`r-md`, `4 px` pad — never a bordered box inside a bordered modal). Footer right-aligned, `8 px` gap, max 3 buttons (`32 px` tall, `12 px` x-pad, `r-sm`): at most 1 Primary or 1 Danger CTA; Cancel stays plain neutral secondary (never accent-bordered beside Danger).
- **Dialog overflow**: keep the title and footer fixed inside the `16 px` viewport inset. Shrink the export list to three rows first, then scroll only the body. Keep keyboard targets visible and popups outside the clip.
- **Export Menu & Unified Export Dialog**: the topbar export menu shows a single `导出…` entry (disabled only when there is neither an active note nor a multi-note source, or while exporting) opening one `L3` modal for 1–N notes (`440 px` wide; `520 px` when the multi-note picker well is shown, `20 px` pad, `16 px` vertical gaps, no row dividers). Header is `chrome-lg` (`导出“<名称>”`, plus a quiet `chrome-sm` `accent` `选择多篇…` action on single-note dialogs when a library or multiple tabs exist). One `224×32 px` format choice group (`HTML | PDF`; PDF shown only when Chromium is available) sits above the checkbox stack (`12 px` gaps; explanations strictly behind `24×24` `(i)` icons with `300 ms` hover / immediate focus tooltip, zero inline helper lines): HTML offers `附带目录`, `保留折叠交互` `(i)`, and `打包为单个文件（嵌入图片与字体）` `(i)` with `16 px`-indented children `每次显示一篇` `(i)` (multi-note, active when single-file is on; `(i)` stays active when dimmed) and `打包为 .zip 压缩包` (active when single-file is off; dimmed to `0.45` when disabled); PDF offers `展开全部折叠内容` `(i)` and `每篇另起一页` (multi-note); folder/subpages sources prepend scope checkboxes (`包括子文件夹`, `包括未列入目录的笔记`). Below the checkboxes sits a borderless `28 px` collapsible `高级` section (collapsed by default with a `chrome-xs` `muted` summary) holding two `224×32 px` dropdown selects: `主题` (`浅色 / 深色 / 跟随界面`) and `纸张大小` (`A4 / Letter / B5`). The primary CTA reads `导出 HTML…` / `导出 PDF…` by format and persists the last used options.
- **Settings Panel**: `L3` surface, `640×520 px`, `r-lg`. `48 px` header (`设置` `chrome-lg` + `28×28` SVG close). `168 px` left nav (`8 px` pad, `28 px` search input + `28 px` nav items, `4 px` gap). Right pane `20 px` pad; section heading `chrome-md` `600` `ink`; the scrolling rows begin with one `chrome-xs` `muted` line naming what the page holds (`8 px` below it); `12 px` spacing between rows with **no** per-row dividers (`20 px` gap between groups). Sub-group eyebrows (`chrome-xs` `muted`) sit `20 px` below the previous group (`4 px` after that line for the first group) with `8 px` below to the first row. Hard-dependent child rows indent `16 px` from the left while keeping the `224 px` right control edge aligned; when the parent is off, child labels and controls drop to `0.45` opacity and ignore input while preserving stored values and keeping their `(i)` icon active. Collapsible groups at page bottoms (`高级`, `字体下载`) use a borderless `28 px` row (`12 px` chevron SVG + `chrome-xs` `muted` label, collapsed by default, auto-expanded when a search hit lands inside). All right-side selects and unified `px` steppers (`界面字号`, `正文字号`, `预览字号` — `[ − | N px | + ]`, click middle value to reset) share exact `224 px` width and `control_h` (`32 px` at 12); remove duplicate theme button next to theme select. Search-hit highlight uses `accent-soft` across `-8 px` horizontal bleed with zero text/control shift. Switches are `32×20 px` (`r-pill`, `16 px` `paper` thumb, `0` shadow). Hide unimplemented settings in gate builds. The `快捷键` page is read-only: each shortcut is a key chip (`chrome-xs` `muted` on `bg`, `r-sm`, `4 px` x-pad, `0` border, `4 px` gap) right-aligned in the control column; `PageUp`/`PageDown` scroll the pane. On `外观与布局`, `编辑` and `导航与文件`, a borderless `192 px` (`r-md`) live scaled window preview is pinned under the page title above the scrolling rows; on `阅读与排版`, a real-size note corner sits in the same place: opening the page and `恢复默认排版` show the text, a changed setting shows what it acts on (the table, the code block, or for `正文栏宽` a scaled window broad enough for all three narrow widths, whatever `宽版` says; `宽版` shows in the window of the other pages). The preview may leave out controls no setting changes, but what it shows follows the rules of the real window, and everything that has a size scales except `1 px` hairlines. Other pages, search results, and low dialogs where the rows would get less height than the preview omit it.
- **Info icons (settings and dialogs)**: a row shows only its label and control. Any explanation (what a setting does, a trade-off, a restart note) goes behind a `16 px` `info` icon (`muted`, `24×24` hit box, `4 px` after the label), never as a description line under the label. The icon is visible at rest only on rows that have an explanation; its tooltip opens on hover after `300 ms` or at once on keyboard focus (Tab reaches it), `chrome-sm`, max width `280 px`, at most 3 lines; longer help links out. Search in settings also matches the hidden explanation text and opens its tooltip on the hit row. A warning that the user must see before acting (data loss, restart required now) stays inline in `danger`/`ink`, not behind an icon. Live status of a system integration (registered or not, which program opens `.md`, the program path) is not a line under the label either: the button label carries the state (`注册` / `更新`), the details go in that row's info tooltip, and a status that needs action (registration points to another copy) is the one inline warning. The `版本` row alone says on a `chrome-xs` `muted` second line what goes on with an update (checking, found, downloading, ready, failed); at rest it has no such line. Rows that hold buttons put them in the same `224 px` control column (two buttons share it equally, `8 px` apart); no footnote lines at the end of a page.
- **Link Box & Link Picker**: Both `r-md` (`8 px`). Link Box (`L1`, `4 px` pad): `260×28 px` `bg` input + `28 px` ghost `应用`/`打开` + `danger` `移除`. Link Picker (`L2`, `4 px` below Link Box, matching left edge and `min-w 320 px`): `4 px` pad, `28 px` rows (`chrome-md` note `600` / heading `400` + right-aligned `chrome-xs` `muted` detail).
- **Link Preview Card**: `L2` surface, `560 px` max width, `r-md`. `36 px` header (`chrome-md` `600` title + library-relative `chrome-xs` path — never absolute drive paths — + `28×28` SVG `externalLink`/`close`). `reading_paper` scroll body with `16 px` pad and `8 px` top/bottom fade mask so lines never slice cleanly across the header. `peek_footer_h` footer (`xs` shortcut hint + `24×24` SVG `minus`/`plus` + `tabular-nums` `N px` reset button, independent of `body_size`). The place it was opened for keeps a thin `accent` line until the card closes (a `1 px` frame `2 px` outside, or a `2 px` underline; arrival mark, §9), its text level with the paragraphs around it.
- **Backlinks Card**: `L2` surface, `420 px` max width, `r-md`. `36 px` header (`12 px` `backlink` SVG + `chrome-sm` `600` count). `4 px` list pad, `8 px` gap between entries, thin `4 px` scrollbar when overflowing; keep group headings bound to at least their first entry (no bottom-edge orphan headers).
- **Outline Panel**: `panel` bg, `1 px` inner `line`. `32 px` header (`chrome-xs` `600` `muted`); fold/expand-all `24×24` buttons appear only on header hover/focus; toggle button transparent on `panel`. `28 px` rows (`chrome-sm`), `12 px` depth indent, depth-stepped ink (`ink` top -> `muted` deep), active heading = `hover` bg + `accent` `600`.
- **Breadcrumb & Menu**: `chrome-xs` `muted` single line (`20 px` tall) above note title. `12 px` `chevronRight` SVG separators as Electron: an interactive `›` after any segment whose folder has other pages (also after the current note, opening its siblings), a static `›` between ancestors without siblings, none after a leaf without siblings. Dropdown is an `L2` menu with `12 px` SVG `check`.
- **Table Sort Buttons**: `24×24` hit box, `12 px` SVG `sortNeutral`/`sortAsc`/`sortDesc`; hidden at rest on unsorted columns, shown on header hover/focus; stays visible in `accent` when actively sorted.
- **Toasts**: `L1` surface (`toast-bg`/`toast-fg`), bottom-center `24 px` inset, `8 px 16 px` pad, `r-md`, `chrome-md`, optional `4 px 8 px` bordered undo button; suppressed whenever an `L3` modal is open.
- **Tooltips**: `L1` surface, `4 px 8 px` pad, `r-md`, `chrome-sm` (`chrome-xs` `muted` meta), `max-w 360 px`, `8 px` anchor gap, `12 px` viewport clamp.
- **Scrollbars**: Trackless `4 px` pill thumb (`r-pill`), `2 px` right inset inside `12 px` hit lane, `min-h 32 px`, `20%` -> `35%` ink opacity on hover/drag across editor, proposal review, tree, outline, settings, backlinks, and pickers. A press in the lane beside the thumb brings the thumb's middle to the pointer, and the page with it, and goes on as a drag.

## 12. Explicit Bans

1. **Never** use spacing or sizing off the `4 px` grid (no `3, 5, 7, 9, 10, 14, 18, 22 px` margins/paddings/heights).
2. **Never** put both a `1 px` border AND a drop shadow on the same element.
3. **Never** nest a bordered box inside another bordered box (no bordered lists inside bordered modals, no bordered swatch frames inside bordered pickers, no bordered layout preview inside Settings).
4. **Never** draw horizontal dividers between sibling list/settings rows where `8–12 px` spacing already groups them.
5. **Never** add subtitles, taglines, or explanatory headers that repeat an adjacent navigation label or layout role, or a description line under a settings label (use an info icon, §11). The one line at the top of a settings page names what the page holds (§11).
6. **Never** paint a sidebar/outline toggle button with a different background color than the panel it sits on.
7. **Never** render raw Unicode symbols (`×`, `✓`, `↑`, `↓`, `↕`, `↗`), CSS-div fake shapes, custom `PathBuilder` icons, or plain text letters (`B`/`I`/`S`) where an SVG icon belongs.
8. **Never** hardcode `"Microsoft YaHei"`, `"Consolas"`, or the note-body font in chrome components; always use `ui_font()` or `mono_font()`. Only the preview of a note's text uses the reading font (§4).
9. **Never** expose developer telemetry, byte-identical debug strings, or raw `D:\...` absolute filesystem paths in user chrome.
10. **Never** leave secondary controls (`table sort ↕`, `outline fold/expand`, `inactive tab close`, `folder index open`) permanently visible when not hovered, focused, or active.
11. **Never** invert dark-mode toasts to bright white/cream (`p.ink`), and never allow a toast to render behind or overlap an open modal dialog.
12. **Never** use accent color on > 10% of chrome area, or apply accent borders to Cancel buttons next to Danger actions.

## 13. Acceptance Checklist (Screenshot-Driven)

Verify every UI pass on **both Light and Dark screenshots** at `1280×800` and `720×700`, judged by a reviewer who did not author the change:

- [ ] **No chrome occlusion**: no control covers another with the library on/off, the outline right/left/hidden, in Read/Edit/Source, at `1400×900`, `1000×780`, `760×560` and the minimum width, at display scales `100 %` and `150 %`, and at interface sizes `10`, `12` and `16 px` (toggles vs find bar, bubble vs find bar, badges vs long headings, banners vs toggles, narrow settings, modals suppressing menus and toasts).
- [ ] **Chrome font**: with the reading typeface set to serif, every chrome text uses the UI font (`chrome-fonts` script step).
- [ ] **Tokens only**: zero raw hex colors, raw font strings, or off-grid pixel literals outside `theme.rs` / `shell_style.rs`.
- [ ] **Depth hygiene**: light popovers/menus/modals show shadow with zero border; dark popovers/menus/modals show `1 px` `line` border with zero shadow; zero box-in-box nesting anywhere.
- [ ] **Single icon voice**: every icon in topbar, bubble, find bar, menus, dialogs, preview, and table headers is a crisp `1.6`-stroke SVG in `24×24` (`12 px`) or `28×28` (`16 px`).
- [ ] **Alignment**: Settings right-column controls share one `224 px` left/right edge; search-hit highlight causes `0 px` horizontal shift; inline tree rename aligns with sibling note text.
- [ ] **Surface continuity**: sidebar/outline toggles blend seamlessly into `panel`; color picker matches bubble's `paper` surface; dark toast is calm `#2e3632` and never appears while a modal is open.
- [ ] **Intentional chrome**: unsorted table headers show no `↕`; outline header hides `[+]`/`[-]` at rest; breadcrumb shows a trailing `›` only when the current note has siblings; topbar has no debug status line; link preview shows relative path with clean top scroll clip.
- [ ] **States & legibility**: hover, pressed, `2 px` focus ring, disabled, active vs. selected tree row, and long truncated titles all pass WCAG AA in both themes.
- [ ] **Scale**: the same shots at 100 % and 150 % display scale; nothing blurs, clips or misaligns.
- [ ] **Electron side by side** (surfaces that keep Electron's behaviour): the same state screenshotted in the Electron build at the same window size; list every difference and whether this file asks for it.
- [ ] **Lint**: a script fails on colour, font, radius, shadow, duration or off-grid size literals in chrome files outside `theme.rs` / `shell_style.rs`.
- [ ] **Speed**: scroll frame time on the long-note trace (`MARKLORE_TRACE=1`, `frame(window.draw)`) within 5 % of before; no animation inside note rows or driven by scrolling.
- [ ] **Review**: the screenshots are judged by a reviewer who did not make the change, then by a maintainer.

## 14. Implementation Guide

When implementing or restyling gate chrome:
1. Read this `DESIGN.md` and `theme.rs` / `shell_style.rs` before editing; treat borrowed code (Quiet.md, Ely, gpui-kit) as behaviour-only and strip 100% of its visual styling.
2. Add or reuse semantic tokens in `theme.rs` and geometry constants in `shell_style.rs`; never inline hex colors, shadows, radii, or font names in component files.
3. Implement all 6 control states (default, hover, pressed, focus, disabled, selected/active) and both Light and Dark themes in the same change.
4. Capture Light and Dark screenshots of every touched surface and state; inspect the rendered pixels against §12 Bans and §13 Checklist before reporting done.
5. Never touch note-body rendering rules (`reading_paper`, `reading_ink`, prose/math/table/code typography) unless the task explicitly targets the note body; then follow §15.

## 15. Note Body: Typesetting, Text Rendering and Images

The body matches Electron. Values below are copied from Electron's code (cited), not measured from screenshots; screenshots verify them. Items marked **measure first** are decided only after a side-by-side screenshot at the same window size and display scale, judged by the owner.

### 15.1 Colours

- Paper / ink: light `#f5f4f0` / `#242424`, dark `#242428` / `#d3d0ca` (`style.css` `--reading-paper`, `--reading-ink`). Code block paper `#1e1e1e`, ink `#d4d4d4`. No user setting for ink colour (Electron has none).
- Text antialiasing as Electron (`desktop/text-rendering.mjs` `decide`): ClearType below 200 % display scale, grayscale at 200 % and above; a setting `auto | grayscale | subpixel` overrides.
- Dark-mode glyph contrast: the gate's DirectWrite path drops its contrast boost for light ink (`alpha_correction.hlsl`, brightness > 0.75), so `#d3d0ca` text can read thinner than Electron's. **Measure first** (dark, 100 % and 150 %) before changing gamma or contrast.

### 15.2 Typefaces and weight

- The default typeface is `yahei` (`settings.rs`, `Settings::default`): the system's Microsoft YaHei. The others and their pairing follow Electron's settings (`desktop/settings-schema.mjs`: `serif` = Source Serif 4, `size-adjust 113 %`, with bundled variable Noto Serif SC; Latin and Chinese of one style, owner's decision 2026-11-25). The gate must use those same fonts for `serif`; a system fallback (YaHei/SimSun) does not stand in for them.
- Weight steps `300 350 400 450 500 550` (stored `600` → `550`); `auto` = `(display scale ≤ 1.25 and light ? 450 : 400) + (serif ? 100 : 0)` with the real display scale; Noto Serif SC drawn at weight + `100` (`CJK_BOOST`); bold and headings `min(800, max(600, w + 200))` (`src/typography.js`, `src/reading-fonts.js`). Variable fonts are driven through the font's weight axis so every step is real; static system faces snap below 500 to 400 and show Electron's notice that the weight cannot change.

### 15.3 Size, spacing between letters, and lines

- Size: the setting `body_size` in whole px (default `18`), the same for every typeface and window width. Column `680 px` + `80 px` padding.
- Shaping: kerning on (`font-kerning: normal`), ligatures as Electron (`liga`, `clig`, `calt` on in prose, off in code); glyph advances fractional (no snapping to whole pixels). Whether the gate's DirectWrite path applies `kern` when other features are set: **measure first** (width of `AVATAR` with and without `kern`).
- Chinese–Latin spacing: Electron's CSS adds none; Chromium 140+ may add `0.125 em` by default (`text-autospace`). **Measure first** in the Electron build (`中文English2026`) and match what it draws.
- Line height (unitless × font size; leading split evenly above and below, as CSS): prose `1.7` (serif, and compact), `1.8` (other typefaces, standard), `1.85` (relaxed); fenced code `1.65` (standard, relaxed), `1.5` (compact); `pre` and tables `1.6` / `1.65` relaxed / `1.5` compact; headings `1.3`. A line holding inline code or math grows to fit it.
- Block spacing tokens (× note size): tight `0.28`, inner `0.45`, block `0.95`, section `1.55`, × gap scale (`1.15` relaxed); list item `0.35 em` (compact `0.28`), paragraph in item `0.4 em` (compact `0.95`). Heading scales `1.85 1.5 1.25 1.1 1.0 0.95`, compact `1.6 1.32 1.15 1.05 1.0 0.94` (`style.css`).

### 15.4 Images and SVG

- Unsized raster image: natural size ÷ its density (`1×`–`4×` from file metadata), never wider than the column, height capped at `min(70 vh, 600 px)`, `20 px` above and below. A `width="NN%"` is a share of the real column width.
- SVG (file or `data:image/svg+xml`): laid out from its `viewBox` at 1×, rasterised at `drawn width × display scale` device pixels (re-rasterised when that changes), as diagrams already are. Never a fixed-resolution bitmap scaled up.
- Image destinations snap to whole device pixels; images drawn below half their natural size are downsampled with a good filter (no single-level bilinear shimmer).
- Layout forms (resize, align, rows, columns) as Electron's `image-layout.js`; the Markdown written is Electron's, byte for byte.
- Opt-in image captions: rendered only when an image carries a non-empty `title` (`![alt](x.png "图注")` or `<img title="图注">`) and stands outside prose (lone image, `.image-row`/`.columns`, image-only list item, `<details>` body, or image-only table cell); `alt` is never shown as a caption and untitled images render unchanged. Captions use the note reading typeface (`style.font`, never UI chrome font) at `0.88×` body size, `1.5` line height, `muted` colour, `8 px` below the image, aligned like the image (`center` default, `left`/`right` under `<p align>` or table alignment), wrapping to `clamp(min(240 px, column), image_width, column)` for lone images or slot width (`center`) in rows. In Edit, the floating selected-image bar (`360 px` wide, `8 px` pad) has one row per field, a `56 px` `chrome-xs` `muted` label column (`地址`, `替代文字`, `图注`) and a full-width `28 px` input (`1 px` `accent` border on focus, `Tab`/`Shift+Tab` cycling the three), then an action row with the layout buttons and `移除图片` in `danger` on the right; it is placed like the other popups (§7), below the image and any caption; clicking a rendered caption selects the image and focuses `图注`. Export emits `<figure><img …><figcaption>…</figcaption></figure>` with `break-inside: avoid`.

### 15.5 Folds (`<details>`)

- A fold reads as part of the text, not a widget: no box, border, background or extra padding. The fold is a body block on the text column — never in the gutter and never interrupting a heading section's guide line. Its `12 px` disclosure arrow sits on the text column (its `24×24` hit box starts at the text start, centred at `12 px`). The summary (body type at body weight, bold only from its own Markdown) follows after the arrow at `24 px` (`DETAILS_INSET`), and the open body is indented to the same `24 px`, with a faint `1 px` vertical guide line under the arrow (`12 px` axis) and paragraph spacing between body blocks. Nested folds, and folds inside lists and quotes, add the same `24 px` step. Hover tints only the arrow (`muted` → `accent`); the focus ring shows only for keyboard focus; open/close uses the fold motion (§9). Same in Read and Edit; Electron follows (`src/rich/rich.css`, `src/style.css`); the gate's numbers live in `blockdraw.rs` (`DETAILS_*`).

### 15.6 Acceptance (in addition to §13)

- [ ] A body comparison set (mixed Chinese–Latin paragraph, list, quote, code block, table, inline code and math, a PNG and an SVG) shot in Electron and the gate at `1280×800` and `1920×1080`, 100 % and 150 % scale, light and dark; cumulative line positions of a 20-line paragraph within `1 px` per line of Electron's; the owner judges weight and ink.
- [ ] Every number in §15 has a test or a script check where the code computes it.

### 15.7 Export (HTML and PDF)

- **Theme and paper**: Exported HTML uses CSS custom properties seeded from `theme.rs` — warm `#f5f4f0` reading paper (`#242424` ink) for `ExportTheme::Light` (default) and `#242428` (`#d3d0ca` ink) for `ExportTheme::Dark`, switching Light paper to `#fff` inside `@media print`. `@page` emits the selected `PaperSize` (`A4` default, `Letter`, or `B5`) with `17mm 16mm` margins.
- **Folds and sections**: Prose `<details>` blocks match §15.5 (borderless, `24 px` inset, `12 px` arrow axis, body-weight inline-Markdown `<summary>`, `1 px` open guide line), respecting `open` in interactive HTML and expanding all bodies without arrows in PDF/expanded export. Heading sections (`.note-section` / `.section-body`) keep `18 px` nested indent and `-13 px` guide rails; interactive HTML uses zero-JS `<details class="note-section">` seeded from `folded_sections` (default all open), while PDF/expanded export emits plain `<section>`. Front matter folds by default in interactive HTML and expands in PDF.
- **Code, math, diagrams and images**: Inline code uses the `3 px` radius and `1 px` inset hairline pill. Exported Mermaid SVGs render at the `680 px` article column width with `UI_FONT_STACK` and the active export theme palette (white paper in Light PDF). Wide `.math-block` equations scroll horizontally on screen (`overflow-x: auto`). Lone `<figcaption>` width clamps to the image width (`min 240 px`), `@media print` caps unsized images at `240mm`, and `div[align="left"|"right"]` preserves image vertical margins while honoring wrapper alignment.

