//! Standalone export stylesheets and font/reading-style CSS builders,
//! copied verbatim from Marklore Electron (`src/export.css`, `src/tables.css`,
//! `src/image-layout.css`, `src/export.js`, `src/reading-fonts.js`).
//! Copyright (c) 2026 eigenfold. MIT, see THIRD_PARTY.md.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportTheme {
    #[default]
    Light,
    Dark,
}

impl ExportTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaperSize {
    #[default]
    A4,
    Letter,
    B5,
}

impl PaperSize {
    pub fn css_value(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
            Self::B5 => "B5",
        }
    }
}

pub fn paper_size_css(size: PaperSize) -> String {
    format!("@page {{\n  size: {};\n  margin: 17mm 16mm;\n}}\n", size.css_value())
}

pub fn theme_css(theme: ExportTheme) -> String {
    match theme {
        ExportTheme::Light => "\n@media print {\n  :root {\n    --reading-paper: #fff;\n  }\n}\n".to_string(),
        ExportTheme::Dark => format!("{DARK_THEME_CSS}{}", dark_print_css()),
    }
}

/// Dark export prints on the light palette as a unit: each property the dark
/// theme sets goes back to its light value in `EXPORT_CSS`'s `:root` (or to
/// `initial`, so `var()` falls back to the light colour), on white paper.
fn dark_print_css() -> String {
    let light_root = EXPORT_CSS
        .split_once(":root {\n")
        .and_then(|(_, rest)| rest.split_once("\n}"))
        .map_or("", |(root, _)| root);
    let mut decls = String::new();
    for line in DARK_THEME_CSS.lines() {
        let Some((name, _)) = line.trim().strip_prefix("--").and_then(|l| l.split_once(':')) else {
            continue;
        };
        if name == "reading-paper" {
            continue;
        }
        let prefix = format!("--{name}:");
        let light = light_root
            .lines()
            .find_map(|l| l.trim().strip_prefix(prefix.as_str()))
            .map_or("initial", |v| v.trim().trim_end_matches(';'));
        decls.push_str(&format!("    --{name}: {light};\n"));
    }
    format!(
        "\n@media print {{\n  html {{\n    color-scheme: light;\n  }}\n  :root {{\n{decls}    --reading-paper: #fff;\n  }}\n}}\n"
    )
}

const DARK_THEME_CSS: &str = r#####"
html {
  color-scheme: dark;
}
:root {
  --bg: #202523;
  --paper: #242a27;
  --reading-paper: #242428;
  --reading-ink: #d3d0ca;
  --panel: #1b211e;
  --ink: #dbe0d8;
  --muted: #a5b3a9;
  --line: #3d4840;
  --accent: #9ed1b7;
  --hover: #344338;
  --pressed: #2b382f;
  --danger: #f8aaa0;
  --inline-code-bg: #333336;
  --inline-code-border: rgba(219, 224, 216, 0.12);
  --exp-hr: rgba(211, 208, 202, 0.12);
  --exp-guide: rgba(211, 208, 202, 0.12);
  --exp-guide-hover: rgba(158, 209, 183, 0.55);
  --exp-guide-folded: rgba(158, 209, 183, 0.45);
  --exp-code-border: rgba(211, 208, 202, 0.1);
  --exp-table-bg: #2b2b30;
  --fm-pill-bg: rgba(158, 209, 183, 0.13);
  --fm-pill-fg: #b0d6c1;
  --fm-check-ink: #242a27;
  --exp-toc-l1: #dbe0d8;
  --exp-toc-sub: rgba(165, 179, 169, 0.82);
  --exp-toc-code-bg: rgba(219, 224, 216, 0.08);
  --exp-scroll-thumb: rgba(219, 224, 216, 0.22);
  --exp-scroll-thumb-hover: rgba(219, 224, 216, 0.38);
  --exp-shadow-popup: 0 8px 24px #0000004d;
  --folio-color-0: #ee9991;
  --folio-color-1: #e7b182;
  --folio-color-2: #8dccaa;
  --folio-color-3: #8fc6ee;
  --folio-color-4: #c5a7e8;
  --folio-color-5: #b1bbb5;
  --folio-highlight-0: #655628;
  --folio-highlight-1: #694c35;
  --folio-highlight-2: #355a40;
  --folio-highlight-3: #345369;
  --folio-highlight-4: #574267;
  --folio-highlight-5: #69424f;
  --folio-highlight-ink: #dbe0d8;
}
"#####;

pub const EXPORT_CSS: &str = r#####"* {
  box-sizing: border-box;
}
:root {
  --bg: #f6f5f1;
  --paper: #fffefa;
  --reading-paper: #f5f4f0;
  --reading-ink: #242424;
  --panel: #eeede7;
  --ink: #292e2d;
  --muted: #68716e;
  --line: #dcded6;
  --accent: #246d5d;
  --hover: #e3e9df;
  --pressed: #d5dfd0;
  --danger: #a63b31;
  --inline-code-bg: #e5e4e0;
  --inline-code-border: rgba(41, 46, 45, 0.12);
  --exp-hr: rgba(36, 36, 36, 0.12);
  --exp-guide: rgba(36, 36, 36, 0.12);
  --exp-guide-hover: rgba(36, 109, 93, 0.55);
  --exp-guide-folded: rgba(36, 109, 93, 0.45);
  --exp-code-border: rgba(36, 36, 36, 0.1);
  --exp-table-bg: #f3f4f2;
  --fm-pill-bg: rgba(36, 109, 93, 0.13);
  --fm-pill-fg: #265a4f;
  --fm-check-ink: #ffffff;
  --exp-toc-l1: #363c3a;
  --exp-toc-sub: rgba(104, 113, 110, 0.82);
  --exp-toc-code-bg: rgba(41, 46, 45, 0.06);
  --exp-scroll-thumb: rgba(41, 46, 45, 0.2);
  --exp-scroll-thumb-hover: rgba(41, 46, 45, 0.35);
  --exp-shadow-popup: 0 8px 24px #0000001f;
  --gap-scale: 1;
  --exp-lh: 1.8;
  --exp-head-lh: 1.3;
  --h1-scale: 1.85;
  --h2-scale: 1.5;
  --h3-scale: 1.25;
  --h4-scale: 1.1;
  --h5-scale: 1;
  --h6-scale: 0.95;
  --exp-h1-m: 0 0 calc(0.8em * var(--gap-scale));
  --exp-h2-m: calc(1.6em * var(--gap-scale)) 0 calc(0.7em * var(--gap-scale));
  --exp-h3-m: calc(1.5em * var(--gap-scale)) 0 calc(0.65em * var(--gap-scale));
  --exp-h4-m: calc(1.33em * var(--gap-scale)) 0 calc(0.65em * var(--gap-scale));
  --exp-h5-m: calc(1.33em * var(--gap-scale)) 0 calc(0.65em * var(--gap-scale));
  --exp-h6-m: calc(1.33em * var(--gap-scale)) 0 calc(0.65em * var(--gap-scale));
  --exp-sec-h2-mt: calc(1.6em * var(--h2-scale) * var(--gap-scale));
  --exp-sec-h3-mt: calc(1.5em * var(--h3-scale) * var(--gap-scale));
  --exp-sec-h4-mt: calc(1.33em * var(--h4-scale) * var(--gap-scale));
  --exp-sec-h5-mt: calc(1.33em * var(--h5-scale) * var(--gap-scale));
  --exp-sec-h6-mt: calc(1.33em * var(--h6-scale) * var(--gap-scale));
  --exp-p-mb: calc(1em * var(--gap-scale));
  --exp-list-m: calc(0.75em * var(--gap-scale)) 0 calc(1em * var(--gap-scale));
  --exp-li-y: calc(0.35em * var(--gap-scale));
  --exp-li-p-y: calc(0.4em * var(--gap-scale));
  --exp-sublist-y: calc(0.3em * var(--gap-scale)) 0;
  --exp-hr-y: calc(2em * var(--gap-scale));
  --exp-img-y: calc(1.2em * var(--gap-scale));
  --gap-row-y: calc(1.2em * var(--gap-scale));
  --gap-col-y: calc(1em * var(--gap-scale));
  --pad-pre: 14px;
  --exp-pre-y: calc(1em * var(--gap-scale));
  --exp-pre-lh: 1.65;
  --exp-bq-m: calc(1.2em * var(--gap-scale)) 0;
  --pad-bq: 0.65em 1.1em;
  --exp-bq-border: 4px solid var(--accent);
  --exp-bq-bg: color-mix(in srgb, var(--accent) 7%, var(--reading-paper));
  --exp-bq-radius: 0;
  --gap-table-y: calc(1.4em * var(--gap-scale));
  --table-lh: 1.6;
  --pad-table-cell: 0.62em 1em;
  --exp-table-m: calc(1.2em * var(--gap-scale)) 0;
  --exp-cell-pad: 0.5em 0.7em;
  --exp-details-m: calc(1em * var(--gap-scale)) 0;
  --exp-math-y: calc(1.05em * var(--gap-scale));
  --exp-math-pair: calc(1.25em * var(--gap-scale));
  --pad-math-y: 0.125em;
  --math-inline-scale: 0.96;
  --math-display-scale: 1.06;
  --fn-sep-display: none;
  --exp-fn-size: 0.85em;
  --exp-fn-lh: inherit;
  --exp-fn-border: 1px solid var(--line);
  --exp-fn-mt: calc(2em * var(--gap-scale));
  --exp-fn-pt: calc(0.25em * var(--gap-scale));
  --exp-fn-color: inherit;
  --exp-fn-list-m: calc(0.75em * var(--gap-scale)) 0
    calc(1em * var(--gap-scale));
  --exp-fn-li-y: calc(0.35em * var(--gap-scale));
  --exp-fn-p-y: calc(0.4em * var(--gap-scale));
  --exp-fn-p2-mt: calc(0.4em * var(--gap-scale));
  --exp-ui-font: "Segoe UI", "Microsoft YaHei", "PingFang SC", sans-serif;
  --exp-fm-mb: calc(1.1em * var(--gap-scale));
}
html {
  color-scheme: light;
  background: var(--reading-paper);
}
body {
  margin: 0;
  color: var(--reading-ink);
  font-size: 16px;
  line-height: var(--exp-lh);
  font-family:
    "Marklore Serif Latin", "Marklore Serif SC", "Songti SC", SimSun, serif;
  letter-spacing: normal;
}
article {
  max-width: 760px;
  margin: auto;
  padding: 40px 40px;
  overflow-wrap: anywhere;
}
h1,
h2,
h3,
h4,
h5,
h6 {
  line-height: var(--exp-head-lh);
  color: var(--reading-ink);
  break-after: avoid;
}
h1 {
  font-size: calc(1em * var(--h1-scale));
  font-weight: 600;
  margin: var(--exp-h1-m);
}
h2 {
  font-size: calc(1em * var(--h2-scale));
  font-weight: 600;
  margin: var(--exp-h2-m);
}
h3 {
  font-size: calc(1em * var(--h3-scale));
  font-weight: 600;
  margin: var(--exp-h3-m);
}
strong {
  font-weight: 600;
}
h4 {
  font-size: calc(1em * var(--h4-scale));
  font-weight: 600;
  margin: var(--exp-h4-m);
}
h5 {
  font-size: calc(1em * var(--h5-scale));
  font-weight: 600;
  margin: var(--exp-h5-m);
}
h6 {
  font-size: calc(1em * var(--h6-scale));
  font-weight: 600;
  margin: var(--exp-h6-m);
}
p {
  margin: 0 0 var(--exp-p-mb);
}
.formula {
  white-space: nowrap;
}
.formula .math-brk {
  white-space: normal;
}
.formula::after {
  content: "\2060";
}
ul,
ol {
  margin: var(--exp-list-m);
  padding-left: 1.6em;
}
li {
  margin-block: var(--exp-li-y);
}
li > p {
  margin-block: var(--exp-li-p-y);
}
li > ul,
li > ol {
  margin-block: var(--exp-sublist-y);
}
/* A task's box hangs where a bullet would be (as on screen). */
.task-list-item {
  list-style: none;
}
.task-list-item input.task-list-item-checkbox {
  width: 0.95em;
  height: 0.95em;
  margin: 0 0.3em 0 -1.45em;
  vertical-align: -0.08em;
}
hr {
  border: 0;
  height: 1px;
  width: 100%;
  background: var(--exp-hr);
  margin: var(--exp-hr-y) auto;
}
a {
  color: var(--accent);
  text-underline-offset: 0.15em;
}
img {
  display: block;
  max-width: 100%;
  height: auto;
  max-height: 240mm;
  object-fit: contain;
  margin: var(--exp-img-y) auto;
  break-inside: avoid;
}
article :is(td, th) img {
  display: inline-block;
  vertical-align: middle;
  margin: 0;
}
article :is(td, th) figure.image-figure {
  min-width: 0;
  margin: 0;
}
article :is(td, th) figure.image-figure > img {
  display: block;
  margin: 0 auto;
}
article :is(td[style*="text-align:left"], th[style*="text-align:left"]) figure.image-figure > img {
  margin-left: 0;
  margin-right: auto;
}
article :is(td[style*="text-align:right"], th[style*="text-align:right"]) figure.image-figure > img {
  margin-left: auto;
  margin-right: 0;
}
article :is(td, th) img[width]:not([width$="%"]) {
  max-width: none;
}
pre {
  padding: var(--pad-pre);
  margin: var(--exp-pre-y) 0;
  background: #1e1e1e;
  color: #d4d4d4;
  border: 1px solid var(--exp-code-border);
  border-radius: 5px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  line-height: var(--exp-pre-lh);
  font-size: 0.82em;
  font-variation-settings: normal;
}
code {
  font-family:
    "JetBrains Mono Variable", Consolas, Menlo, "Microsoft YaHei",
    "PingFang SC", monospace;
}
:not(pre) > code {
  background: var(--inline-code-bg);
  padding: 0.1em 0.3em;
  border-radius: 3px;
  box-shadow: inset 0 0 0 1px var(--inline-code-border);
  font-size: 0.88em;
}
blockquote {
  margin: var(--exp-bq-m);
  padding: var(--pad-bq);
  border-left: var(--exp-bq-border);
  color: var(--ink);
  font-weight: inherit;
  background: var(--exp-bq-bg);
  border-radius: var(--exp-bq-radius);
}
blockquote > :last-child {
  margin-bottom: 0;
}
table {
  width: 100%;
  border-collapse: collapse;
  font-size: 1em;
  line-height: var(--table-lh);
  margin: var(--exp-table-m);
}
th,
td {
  padding: var(--exp-cell-pad);
  border: 1px solid var(--line);
  vertical-align: top;
}
th {
  background: var(--exp-table-bg);
  text-align: left;
}
thead {
  display: table-header-group;
}
tr {
  break-inside: avoid;
}
/* Prose <details> fold (DESIGN.md §15.5): borderless body block, 24 px inset,
   12 px disclosure triangle on the 12 px axis, faint 1 px open guide line. */
details:not(.front-matter):not(.fm-more):not(.note-section) {
  position: relative;
  border: 0;
  border-radius: 0;
  padding: 0 0 0 24px;
  background: none;
  margin: var(--exp-details-m);
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary {
  position: relative;
  list-style: none;
  cursor: pointer;
  font-weight: inherit;
  font-variation-settings: inherit;
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary::marker {
  content: "";
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary::-webkit-details-marker {
  display: none;
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary::before {
  content: "";
  position: absolute;
  left: -18px;
  top: calc(var(--exp-lh) * 0.5em - 6px);
  width: 12px;
  height: 12px;
  background: var(--muted);
  clip-path: polygon(33.33% 20.83%, 83.33% 50%, 33.33% 79.17%);
  transition: transform 150ms ease-out, background-color 100ms ease-out;
}
details:not(.front-matter):not(.fm-more):not(.note-section)[open] > summary::before {
  transform: rotate(90deg);
}
/* The triangle's clip-path also clips hits. Cover the inset independently. */
@media screen {
  body:not(.export-folds-expanded) details:not(.front-matter):not(.fm-more):not(.note-section) > summary::after {
    content: "";
    position: absolute;
    left: -24px;
    top: calc(var(--exp-lh) * 0.5em - 12px);
    width: 24px;
    height: 24px;
  }
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary:hover::before {
  background: var(--accent);
}
details:not(.front-matter):not(.fm-more):not(.note-section) > summary:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
  border-radius: 3px;
}
details:not(.front-matter):not(.fm-more):not(.note-section)[open]::before {
  content: "";
  position: absolute;
  left: 11.5px;
  top: calc(var(--exp-lh) * 0.5em + 12px);
  bottom: 0;
  width: 1px;
  background: var(--exp-guide);
  pointer-events: none;
}
details:not(.front-matter):not(.fm-more):not(.note-section)[open]:not(:has(> :not(summary)))::before {
  display: none;
}
details:not(.front-matter):not(.fm-more):not(.note-section)[open] > summary + * {
  margin-top: var(--exp-p-mb);
}
details:not(.front-matter):not(.fm-more):not(.note-section)[open] > :last-child:not(summary) {
  margin-bottom: 0;
}
body.export-folds-expanded details:not(.front-matter):not(.fm-more):not(.note-section) > summary {
  cursor: default;
}
body.export-folds-expanded details:not(.front-matter):not(.fm-more):not(.note-section) > summary::before {
  display: none;
}
/* Heading sections (.note-section / .section-body): nested 18 px indent,
   12 px disclosure arrow on the -13 px axis, vertical guide rail and stub. */
.note-section {
  position: relative;
  border: 0;
  padding: 0;
  margin: var(--sec-mt, 0) 0 0;
  background: none;
}
.note-section:has(> h1, > .section-head > h1) {
  --sec-h: calc(1em * var(--h1-scale));
  --sec-mt: 0;
}
.note-section:has(> h2, > .section-head > h2) {
  --sec-h: calc(1em * var(--h2-scale));
  --sec-mt: var(--exp-sec-h2-mt);
}
.note-section:has(> h3, > .section-head > h3) {
  --sec-h: calc(1em * var(--h3-scale));
  --sec-mt: var(--exp-sec-h3-mt);
}
.note-section:has(> h4, > .section-head > h4) {
  --sec-h: calc(1em * var(--h4-scale));
  --sec-mt: var(--exp-sec-h4-mt);
}
.note-section:has(> h5, > .section-head > h5) {
  --sec-h: calc(1em * var(--h5-scale));
  --sec-mt: var(--exp-sec-h5-mt);
}
.note-section:has(> h6, > .section-head > h6) {
  --sec-h: calc(1em * var(--h6-scale));
  --sec-mt: var(--exp-sec-h6-mt);
}
article > .note-section:first-child {
  margin-top: 0;
}
.note-section .note-section {
  margin-left: 18px;
}
.note-section > :is(h1, h2, h3, h4, h5, h6),
.note-section > summary.section-head > :is(h1, h2, h3, h4, h5, h6) {
  margin-top: 0;
  position: relative;
}
.note-section > .section-body > :last-child {
  margin-bottom: 0;
}
details.note-section > summary.section-head {
  display: block;
  list-style: none;
  cursor: pointer;
  font-weight: inherit;
}
details.note-section > summary.section-head::marker {
  content: "";
}
details.note-section > summary.section-head::-webkit-details-marker {
  display: none;
}
details.note-section > summary.section-head:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
  border-radius: 3px;
}
details.note-section > summary.section-head > :is(h1, h2, h3, h4, h5, h6)::before {
  content: "";
  position: absolute;
  left: -19px;
  top: calc(0.65em - 6px);
  width: 12px;
  height: 12px;
  background: var(--muted);
  clip-path: polygon(33.33% 20.83%, 83.33% 50%, 33.33% 79.17%);
  transition: transform 150ms ease-out, background-color 100ms ease-out;
}
details.note-section[open] > summary.section-head > :is(h1, h2, h3, h4, h5, h6)::before {
  transform: rotate(90deg);
}
details.note-section > summary.section-head:hover > :is(h1, h2, h3, h4, h5, h6)::before {
  background: var(--accent);
}
section.note-section::before,
details.note-section[open]::before {
  content: "";
  position: absolute;
  left: -13.5px;
  top: calc(var(--sec-h, 1.25em) * 0.65 + 12px);
  bottom: 0;
  width: 1px;
  background: var(--exp-guide);
  pointer-events: none;
}
details.note-section:not([open])::before {
  content: "";
  position: absolute;
  left: -13.5px;
  top: calc(var(--sec-h, 1.25em) * 0.65 + 12px);
  height: 12px;
  width: 1px;
  background: repeating-linear-gradient(
    to bottom,
    var(--exp-guide-folded) 0 2px,
    transparent 2px 5px
  );
  pointer-events: none;
}
details.note-section[open]:has(> summary.section-head:hover)::before {
  background: var(--exp-guide-hover);
}
.note-section:has(> .section-body:empty)::before {
  display: none;
}
details.note-section:not([open]) > summary.section-head > :is(h1, h2, h3, h4, h5, h6) {
  margin-bottom: 0.4em;
}
.fm-title {
  margin: 0 0 calc(0.3em * var(--gap-scale));
  font-size: calc(1em * var(--h1-scale));
  line-height: 1.3;
  font-weight: 600;
  color: var(--reading-ink);
  overflow-wrap: anywhere;
}
article > .front-matter + .note-section,
article > .fm-title + .note-section {
  margin-top: 0;
}
details.front-matter {
  border: 0;
  background: none;
  padding: 0;
  margin: 0 0 var(--exp-fm-mb);
  border-radius: 0;
  box-shadow: none;
  font-family: var(--exp-ui-font);
  font-size: 12.5px;
  line-height: 1.5;
  font-weight: 400;
  font-variation-settings: normal;
  color: var(--muted);
}
details.front-matter > summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px 14px;
  width: fit-content;
  max-width: 100%;
  padding: 2px 6px;
  margin-left: -6px;
  border-radius: 5px;
  font-weight: 400;
  font-variation-settings: normal;
  list-style: none;
  cursor: pointer;
  color: var(--muted);
}
details.front-matter summary::marker {
  content: "";
}
details.front-matter summary::-webkit-details-marker {
  display: none;
}
details.front-matter > summary:is(:hover, :focus-visible) {
  background: var(--hover);
  color: var(--ink);
}
.front-matter .fm-when {
  color: var(--ink);
  opacity: 0.78;
  font-variant-numeric: tabular-nums;
}
.front-matter .fm-count {
  display: inline-flex;
  align-items: center;
}
.front-matter .fm-count::after {
  content: "";
  display: inline-block;
  width: 0.38em;
  height: 0.38em;
  margin: 0 0 0.14em 0.45em;
  border-right: 1.3px solid currentColor;
  border-bottom: 1.3px solid currentColor;
  transform: rotate(-45deg);
}
.front-matter[open] > summary .fm-count::after {
  transform: rotate(45deg);
  margin-bottom: 0.25em;
}
.front-matter .fm-rows {
  margin: 6px 0 0;
  padding: 2px 0 6px;
  border-bottom: 1px solid var(--line);
}
.front-matter .fm-row {
  display: grid;
  grid-template-columns: minmax(7em, 11em) minmax(0, 1fr);
  align-items: center;
  gap: 10px;
  min-height: 30px;
  line-height: 1.5;
  padding: 2px 6px;
  margin: 0 -6px;
  border-radius: 5px;
  font-size: 13px;
  break-inside: avoid;
}
.front-matter .fm-row:hover {
  background: var(--hover);
}
.front-matter .fm-key {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  color: var(--muted);
}
.front-matter .fm-key > span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.front-matter .fm-key .ui-icon {
  flex: none;
  width: 15px;
  height: 15px;
  display: block;
}
.front-matter .fm-value {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 2px 4px;
  min-width: 0;
  color: var(--ink);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.front-matter .fm-empty {
  color: var(--muted);
  opacity: 0.7;
}
.front-matter .fm-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border-radius: 4px;
  font-size: 12.5px;
  line-height: 1.45;
  background: var(--fm-pill-bg);
  color: var(--fm-pill-fg);
}
.front-matter .fm-check {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 14px;
  height: 14px;
  border: 1.3px solid var(--muted);
  border-radius: 3px;
  flex: none;
}
.front-matter .fm-check.fm-check-on,
.front-matter .fm-check[data-on="true"] {
  border-color: var(--accent);
  background: var(--accent);
}
.front-matter .fm-check.fm-check-on::after,
.front-matter .fm-check[data-on="true"]::after {
  content: "";
  width: 4px;
  height: 7.5px;
  margin-top: -1.5px;
  border-right: 1.8px solid var(--fm-check-ink);
  border-bottom: 1.8px solid var(--fm-check-ink);
  transform: rotate(45deg);
}
.front-matter details.fm-more {
  border: 0;
  padding: 0;
  margin: 0;
  border-radius: 0;
  background: none;
  box-shadow: none;
}
.front-matter details.fm-more > summary {
  display: inline-block;
  padding: 2px 6px;
  margin: 2px 0 0 -6px;
  border-radius: 5px;
  font-size: 12px;
  font-weight: 400;
  font-variation-settings: normal;
  color: var(--muted);
  list-style: none;
  cursor: pointer;
}
.front-matter details.fm-more > summary:hover {
  background: var(--hover);
}
.front-matter details.fm-more[open] > summary {
  display: none;
}
.katex {
  font-size: calc(1em * var(--math-inline-scale));
  font-weight: 400;
  letter-spacing: normal;
}
.katex-display > .katex {
  font-size: calc(1em * var(--math-display-scale));
  line-height: 1;
}
.katex .cjk_fallback {
  font-family:
    "Noto Sans SC Variable", "Noto Sans SC", "Microsoft YaHei", "PingFang SC",
    sans-serif;
}
.katex .cjk_fallback:not(text) {
  font-size: calc(1em / var(--math-inline-scale));
}
.katex-display .cjk_fallback:not(text) {
  font-size: calc(1em / var(--math-display-scale));
}
.katex-display {
  margin: 0;
  overflow: visible;
}
.math-block {
  break-inside: avoid;
  margin: var(--exp-math-y) 0;
  padding: var(--pad-math-y) 0;
  max-width: 100%;
  overflow-x: auto;
  scrollbar-width: thin;
  scrollbar-color: var(--exp-scroll-thumb) transparent;
}
.math-block + .math-block {
  margin-top: var(--exp-math-pair);
}
.math-error,
.diagram-error,
.export-image-note {
  color: var(--danger);
  white-space: pre-wrap;
}
.diagram-host {
  background: transparent;
  border: 0;
  text-align: center;
  padding: 0;
  break-inside: avoid;
}
.diagram svg {
  max-width: 100%;
  height: auto;
}
.diagram {
  --ondine-bg: var(--reading-paper);
  --ondine-fg: var(--reading-ink);
  --ondine-muted: var(--muted);
  --ondine-line: color-mix(in srgb, var(--reading-ink) 62%, transparent);
  --ondine-border: color-mix(in srgb, var(--reading-ink) 70%, transparent);
  --ondine-surface: var(--reading-paper);
  --ondine-surface-alt: color-mix(in srgb, var(--accent) 12%, var(--reading-paper));
  --ondine-accent: var(--accent);
  --ondine-stroke: 1.25px;
  --ondine-radius: 4px;
  --ondine-font: var(--exp-ui-font);
}
.footnotes-sep {
  display: var(--fn-sep-display);
}
.footnotes {
  font-size: var(--exp-fn-size);
  line-height: var(--exp-fn-lh);
  border-top: var(--exp-fn-border);
  margin-top: var(--exp-fn-mt);
  padding-top: var(--exp-fn-pt);
  color: var(--exp-fn-color);
}
.footnotes > ol {
  margin: var(--exp-fn-list-m);
}
.footnotes li {
  margin-block: var(--exp-fn-li-y);
}
.footnotes li > p {
  margin-block: var(--exp-fn-p-y);
}
.footnotes li > p + p {
  margin-top: var(--exp-fn-p2-mt);
}
.hljs-comment,
.hljs-quote {
  color: #8fae7e;
}
.hljs-keyword,
.hljs-selector-tag,
.hljs-literal {
  color: #c586c0;
}
.hljs-string {
  color: #ce9178;
}
.hljs-number {
  color: #b5cea8;
}
.hljs-attr,
.hljs-variable {
  color: #9cdcfe;
}
.hljs-title,
.hljs-built_in {
  color: #dcdcaa;
}
.diagram-host {
  color: var(--reading-ink);
}
@media print {
  body {
    font-size: 11pt;
    -webkit-print-color-adjust: exact;
    print-color-adjust: exact;
  }
  article {
    padding: 0;
    max-width: none;
  }
  .front-matter .fm-count::after,
  .footnote-backref {
    display: none;
  }
  .math-block {
    overflow-x: visible;
  }
  details:not(.front-matter):not(.fm-more):not(.note-section) > summary::before,
  details.note-section > summary.section-head > :is(h1, h2, h3, h4, h5, h6)::before {
    display: none;
  }
  details.front-matter > summary:hover,
  .front-matter .fm-row:hover {
    background: none;
  }
  /* Links keep their colour in a PDF, where they can still be clicked
     (they used to take the text's colour and read as underlined text). */
  body.export-page-breaks .export-page-break {
    break-before: page;
  }
}
.export-note + .export-note,
.export-folder + .export-note,
.export-note + .export-folder,
.export-folder + .export-folder {
  margin-top: calc(2.4em * var(--gap-scale));
}
.export-folder-title {
  break-after: avoid;
}

/* Outline toggle and slide-out panel of a standalone HTML page (DESIGN.md
   §5/§7/§8/§9/§11): top-right 28x28 outline icon opens a 224px panel via the
   native Popover API (zero script; Esc and outside click dismiss). Left out
   of print (a PDF has bookmarks). */
.export-toc-toggle,
.export-toc-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  padding: 0;
  border: 0;
  border-radius: 4px;
  background: transparent;
  cursor: pointer;
  transition: background-color 100ms ease-out, color 100ms ease-out;
}
.export-toc-toggle {
  position: fixed;
  top: 12px;
  right: 12px;
  z-index: 10;
  color: var(--muted);
}
.export-toc-toggle:hover {
  background: var(--hover);
  color: var(--ink);
}
.export-toc-toggle:active {
  background: var(--pressed);
  color: var(--ink);
}
.export-toc-close {
  color: var(--accent);
}
.export-toc-close:hover {
  background: var(--hover);
}
.export-toc-close:active {
  background: var(--pressed);
}
.export-toc-toggle:focus-visible,
.export-toc-close:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
.export-toc-panel {
  position: fixed;
  inset: 0 0 0 auto;
  margin: 0;
  border: 0;
  width: 224px;
  max-width: calc(100vw - 32px);
  height: 100vh;
  max-height: 100vh;
  padding: 12px 8px;
  background: var(--panel);
  color: var(--ink);
  box-shadow: var(--exp-shadow-popup);
  overflow: hidden;
  font-family: var(--exp-ui-font);
  opacity: 0;
  transform: translateX(16px);
  transition:
    transform 180ms cubic-bezier(0.22, 1, 0.36, 1),
    opacity 140ms ease-out,
    display 180ms allow-discrete,
    overlay 180ms allow-discrete;
}
.export-toc-panel:popover-open {
  display: flex;
  flex-direction: column;
  opacity: 1;
  transform: translateX(0);
}
@starting-style {
  .export-toc-panel:popover-open {
    opacity: 0;
    transform: translateX(16px);
  }
}
.export-toc-panel::backdrop {
  background: transparent;
}
.export-toc-header {
  flex: none;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 8px;
  padding: 0 4px 0 8px;
}
.export-toc-heading {
  font-size: 11px;
  line-height: 16px;
  font-weight: 400;
  letter-spacing: 0.06em;
  color: var(--muted);
}
.export-toc-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  margin: 0;
  padding: 0;
  list-style: none;
  scrollbar-width: thin;
  scrollbar-color: var(--exp-scroll-thumb) transparent;
}
.export-toc-list::-webkit-scrollbar {
  width: 8px;
}
.export-toc-list::-webkit-scrollbar-track {
  background: transparent;
}
.export-toc-list::-webkit-scrollbar-thumb {
  background: var(--exp-scroll-thumb);
  border: 2px solid transparent;
  background-clip: padding-box;
  border-radius: 999px;
}
.export-toc-list::-webkit-scrollbar-thumb:hover {
  background-color: var(--exp-scroll-thumb-hover);
}
.export-toc a {
  display: block;
  min-height: 28px;
  padding: 6px 8px 6px 12px;
  border-radius: 4px;
  font-size: 12px;
  line-height: 16px;
  font-weight: 400;
  color: var(--muted);
  text-decoration: none;
  overflow-wrap: anywhere;
  transition: background-color 100ms ease-out, color 100ms ease-out;
}
.export-toc a code {
  background: var(--exp-toc-code-bg);
  border-radius: 3px;
  box-shadow: none;
}
.export-toc a mark {
  background: none !important;
  color: inherit !important;
}
.export-toc a:hover {
  background: var(--hover);
  color: var(--ink);
}
.export-toc a:active {
  background: var(--pressed);
  color: var(--ink);
}
.export-toc a:focus-visible {
  background: var(--hover);
  color: var(--ink);
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.export-toc .toc-l1 > a {
  padding-left: 12px;
}
.export-toc-list:has(.toc-l2, .toc-l3) .toc-l1 > a {
  color: var(--exp-toc-l1);
}
.export-toc .toc-l2 > a {
  padding-left: 24px;
}
.export-toc .toc-l3 > a {
  padding-left: 36px;
  color: var(--exp-toc-sub);
}
.export-toc .toc-l4 > a {
  padding-left: 48px;
  color: var(--exp-toc-sub);
}
.export-toc :is(.toc-l5, .toc-l6) > a {
  padding-left: 60px;
  color: var(--exp-toc-sub);
}
.export-toc .katex {
  font-size: 1em;
}
.export-toc .katex-display,
.export-toc .katex-display > .katex {
  display: inline;
  margin: 0;
}
:target {
  scroll-margin-top: 16px;
}
@media (max-width: 760px) {
  .export-toc-panel {
    width: 212px;
  }
}
@media screen and (min-width: 901px) {
  body.with-toc:not(.export-paged) {
    padding-right: 188px;
  }
  body.with-toc:not(.export-paged) .export-toc-toggle,
  body.with-toc:not(.export-paged) .export-toc-close {
    display: none;
  }
  body.with-toc:not(.export-paged) .export-toc-panel {
    display: flex;
    flex-direction: column;
    inset: 0 0 0 auto;
    width: 188px;
    opacity: 1;
    transform: none;
    box-shadow: none;
    border-left: 1px solid var(--line);
    transition: none;
  }
}
@media screen and (min-width: 1001px) {
  body.with-toc:not(.export-paged) {
    padding-right: 224px;
  }
  body.with-toc:not(.export-paged) .export-toc-panel {
    width: 224px;
  }
}
@media (prefers-reduced-motion: reduce) {
  .export-toc-toggle,
  .export-toc-close,
  .export-toc-panel,
  .export-toc a,
  details:not(.front-matter):not(.fm-more):not(.note-section) > summary::before,
  details.note-section > summary.section-head > :is(h1, h2, h3, h4, h5, h6)::before {
    transition: none;
  }
  .export-toc-panel {
    transform: none;
  }
}
.export-paged-crumb,
.export-pager {
  display: none;
}
@supports selector(:has(:target)) {
  @media screen {
    body.export-paged .export-folder {
      display: none;
    }
    body.export-paged .export-note {
      display: none;
      margin-top: 0;
    }
    body.export-paged .export-note:target,
    body.export-paged .export-note:has(:target) {
      display: block;
    }
    body.export-paged article:not(:has(.export-note:target, .export-note :target)) > .export-note-first {
      display: block;
    }
    body.export-paged .export-note > .note-title {
      font-size: calc(1em * var(--h1-scale));
      font-weight: 600;
      margin: var(--exp-h1-m);
    }
    body.export-paged .export-paged-crumb {
      display: block;
      font-family: var(--exp-ui-font);
      font-size: 12px;
      line-height: 18px;
      color: var(--muted);
      margin-bottom: 12px;
    }
    body.export-paged .export-pager {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 16px;
      margin-top: calc(2.4em * var(--gap-scale));
      padding-top: 16px;
      border-top: 1px solid var(--line);
      font-family: var(--exp-ui-font);
      font-size: 13px;
      line-height: 20px;
    }
    body.export-paged .export-pager a {
      color: var(--accent);
      text-decoration: none;
      max-width: 48%;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    body.export-paged .export-pager a:hover {
      text-decoration: underline;
    }
    body.export-paged .export-pager-next {
      margin-left: auto;
      text-align: right;
    }
  }
  @media screen and (min-width: 1160px) {
    body.export-paged.with-toc {
      padding-left: 224px;
    }
    body.export-paged.with-toc .export-toc-toggle,
    body.export-paged.with-toc .export-toc-close {
      display: none;
    }
    body.export-paged.with-toc .export-toc-panel {
      display: flex;
      flex-direction: column;
      inset: 0 auto 0 0;
      opacity: 1;
      transform: none;
      box-shadow: none;
      border-right: 1px solid var(--line);
      transition: none;
    }
  }
}
@media print {
  .export-toc,
  .export-paged-crumb,
  .export-pager {
    display: none;
  }
  body.with-toc {
    padding-right: 0;
  }
  body.export-paged.with-toc {
    padding-left: 0;
  }
  body.export-paged .export-note + .export-note,
  body.export-paged .export-note + .export-folder,
  body.export-paged .export-folder + .export-folder {
    break-before: page;
  }
}
"#####;

pub const TABLES_CSS: &str = r#####"/* Shared by the reader, link previews and standalone exports. */
.table-scroll {
  --table-line: var(--line, #dcded6);
  --table-paper: var(--reading-paper, #fff);
  --table-ink: var(--reading-ink, #242424);
  --table-accent: var(--accent, #246d5d);
  width: fit-content;
  max-width: 100%;
  overflow-x: auto;
  margin: var(--gap-table-y, 0.95em) 0;
  border: 1px solid color-mix(in srgb, var(--table-line) 75%, transparent);
  border-radius: 8px;
  background: var(--table-paper);
  box-shadow: 0 2px 8px #00000008;
  scrollbar-width: thin;
  scrollbar-color: color-mix(in srgb, var(--table-ink) 22%, transparent)
    transparent;
}
:is(.prose, .prose .ProseMirror)
  > .table-scroll:nth-child(1 of :not(.anchor-only)),
:is(.prose, .prose .ProseMirror)
  > .table-scroll:nth-child(
    1 of :not(.fm-none, .rich-properties:empty, .anchor-only)
  ),
:root[data-reading-style="compact"]
  .prose
  .section-body
  > .table-scroll:nth-child(1 of :not(.anchor-only)) {
  margin-top: 0;
}
:is(.prose, .prose .ProseMirror)
  > .table-scroll:nth-last-child(1 of :not(.anchor-only)),
.prose .section-body > .table-scroll:nth-last-child(1 of :not(.anchor-only)) {
  margin-bottom: 0;
}
.table-scroll table,
.prose .table-scroll table {
  display: table;
  width: auto;
  max-width: 100%;
  table-layout: auto;
  border-collapse: separate;
  border-spacing: 0;
  margin: 0;
  font-size: 1em;
  line-height: var(--table-lh, 1.5);
}
.table-scroll :is(th, td),
.prose .table-scroll :is(th, td) {
  border: 0;
  border-bottom: 1px solid
    color-mix(in srgb, var(--table-line) 65%, transparent);
  padding: var(--pad-table-cell, 0.45em 0.8em);
  min-width: 2.5em;
  vertical-align: top;
  overflow-wrap: anywhere;
}
.table-scroll > table.reading-columns,
.prose .table-scroll > table.reading-columns {
  table-layout: fixed;
  width: 100%;
  min-width: var(--table-min-width);
  max-width: none;
}
.table-scroll:has(> table.reading-columns) {
  width: 100%;
}
.table-scroll > table.reading-columns :is(th, td) {
  overflow-wrap: break-word;
  word-break: normal;
}
.table-scroll th,
.prose .table-scroll th {
  background: color-mix(in srgb, var(--table-accent) 5%, var(--table-paper));
  text-align: left;
  font-weight: var(--strong-weight, 600);
}
/* A row-header first column (every body row's first cell wholly bold)
   takes the header row's background. */
.table-scroll tbody th[scope="row"] {
  background: color-mix(in srgb, var(--table-accent) 5%, var(--table-paper));
}
.table-scroll tbody tr:last-child > :is(td, th) {
  border-bottom: 0;
}
:is(
  :root[data-table-width="full"] .table-scroll,
  .table-scroll.folio-table-full
) {
  width: 100%;
}
:is(
    :root[data-table-width="full"] .table-scroll,
    .table-scroll.folio-table-full
  )
  table {
  width: 100%;
}
:is(
  :root[data-table-style="plain"] .table-scroll,
  .table-scroll.folio-table-plain
) {
  border-left: 0;
  border-right: 0;
  border-radius: 0;
  box-shadow: none;
  background: transparent;
}
:is(
    :root[data-table-style="plain"] .table-scroll,
    .table-scroll.folio-table-plain
  )
  th {
  background: transparent;
}
:is(
  :root[data-table-style="grid"] .table-scroll,
  .table-scroll.folio-table-grid
) {
  border-radius: 0;
  box-shadow: none;
}
:is(
    :root[data-table-style="grid"] .table-scroll,
    .table-scroll.folio-table-grid
  )
  :is(th, td) {
  border-right: 1px solid var(--table-line);
  border-bottom-color: var(--table-line);
}
:is(
    :root[data-table-style="grid"] .table-scroll,
    .table-scroll.folio-table-grid
  )
  tr
  > :last-child {
  border-right: 0;
}
@media (hover: hover) {
  .prose .table-scroll:hover {
    border-color: color-mix(
      in srgb,
      var(--table-accent) 28%,
      var(--table-line)
    );
  }
  :root:not([data-table-style="plain"]):not([data-table-style="grid"])
    .prose
    .table-scroll:hover {
    box-shadow: 0 3px 12px #00000012;
  }
  .prose .table-scroll tbody tr:hover {
    background: color-mix(in srgb, var(--table-accent) 6%, var(--table-paper));
  }
}
@media (prefers-reduced-motion: no-preference) {
  .prose .table-scroll {
    transition:
      border-color 140ms,
      box-shadow 140ms;
  }
  .prose .table-scroll tbody tr {
    transition: background-color 100ms;
  }
}
@media print {
  .table-scroll {
    overflow: visible;
    max-width: 100%;
    box-shadow: none;
  }
  .table-scroll > table.reading-columns {
    width: 100%;
    min-width: 0;
    max-width: 100%;
    font-size: calc(1em * var(--table-print-scale, 1));
  }
  .table-scroll > table.reading-columns :is(th, td) {
    padding: 0.38em 0.45em;
    min-width: 0;
    overflow-wrap: break-word;
  }
}
"#####;

pub const IMAGE_LAYOUT_CSS: &str = r#####"/* Image sizes, alignment and side-by-side layout (image-layout.js). Shared
   by the reader, the editor and standalone exports. A width is the image's
   own attribute (a share of the text column); centred is the default. */
/* An image nobody sized: at its own size (its recorded density taken into
   account, image-density.js), never larger, never wider than the column,
   and never taller than most of the window, so a long screenshot does not
   fill several screens. Its proportions are kept. */
:root {
  --image-max-height: min(70vh, 600px);
}
article img:not([width]),
.prose img:not([width]) {
  max-height: var(--image-max-height);
  width: auto;
}
.image-line.image-align-left > img {
  margin-left: 0;
  margin-right: auto;
}
.image-line.image-align-right > img {
  margin-left: auto;
  margin-right: 0;
}
figure.image-figure {
  width: fit-content;
  min-width: min(240px, 100%);
  max-width: 100%;
  margin: var(--exp-img-y) auto;
  text-align: center;
  break-inside: avoid;
}
figure.image-figure > img {
  margin: 0 auto;
}
figure.image-figure.image-align-left {
  margin-left: 0;
  margin-right: auto;
  text-align: left;
}
figure.image-figure.image-align-left > img {
  margin-left: 0;
  margin-right: auto;
}
figure.image-figure.image-align-right {
  margin-left: auto;
  margin-right: 0;
  text-align: right;
}
figure.image-figure.image-align-right > img {
  margin-left: auto;
  margin-right: 0;
}
figure.image-figure > figcaption {
  width: 0;
  min-width: 100%;
  margin-top: 8px;
  font-size: 0.88em;
  line-height: 1.5;
  color: var(--muted, #68716e);
}
figure.image-figure:has(> img[width$="%"]) {
  width: 100%;
  min-width: 0;
}
figure.image-figure:has(> img[width$="%"]) > figcaption {
  width: clamp(min(240px, 100%), var(--fig-w, 100%), 100%);
  min-width: 0;
  margin-left: auto;
  margin-right: auto;
}
figure.image-figure.image-align-left:has(> img[width$="%"]) > figcaption {
  margin-left: 0;
  margin-right: auto;
}
figure.image-figure.image-align-right:has(> img[width$="%"]) > figcaption {
  margin-left: auto;
  margin-right: 0;
}
div[align="left" i] img,
div[align="left" i] figure.image-figure {
  margin-left: 0;
  margin-right: auto;
}
div[align="left" i] figure.image-figure {
  text-align: left;
}
div[align="left" i] figure.image-figure > figcaption {
  margin-left: 0;
  margin-right: auto;
}
div[align="left" i] .image-row {
  justify-content: flex-start;
}
div[align="right" i] img,
div[align="right" i] figure.image-figure {
  margin-left: auto;
  margin-right: 0;
}
div[align="right" i] figure.image-figure {
  text-align: right;
}
div[align="right" i] figure.image-figure > figcaption {
  margin-left: auto;
  margin-right: 0;
}
div[align="right" i] .image-row {
  justify-content: flex-end;
}
div[align="left" i] .image-row img,
div[align="right" i] .image-row img,
div[align="left" i] :is(td, th) img,
div[align="right" i] :is(td, th) img {
  margin: 0;
}
/* Images in a row, side by side; stacked when the column gets narrow. */
.image-row,
.prose p.image-row {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  align-items: flex-start;
  gap: 12px 1.9%;
  margin: var(--gap-row-y, 0.95em) 0;
  container: image-row / inline-size;
  break-inside: avoid;
}
.image-row.image-align-left {
  justify-content: flex-start;
}
.image-row.image-align-right {
  justify-content: flex-end;
}
.image-row > img,
.prose .image-row > img,
.image-row > figure.image-figure,
.prose .image-row > figure.image-figure {
  flex: 0 1 auto;
  width: auto;
  min-width: 0;
  margin: 0;
}
.image-row > figure.image-figure > figcaption,
.prose .image-row > figure.image-figure > figcaption {
  width: auto;
  min-width: 0;
}
.image-row > figure.image-figure[style] > img,
.prose .image-row > figure.image-figure[style] > img {
  width: 100%;
}
/* The spaces between the images in the source. */
.image-row > span[data-text-from],
#rich .image-row > .soft-break {
  display: none;
}
@container image-row (max-width: 420px) {
  .image-row > img,
  .prose .image-row > img,
  .image-row > figure.image-figure,
  .prose .image-row > figure.image-figure {
    flex: 0 0 100%;
  }
}
/* Blocks side by side, each column its share; stacked when narrow. */
.columns {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 0 4%;
  margin: var(--gap-col-y, 0.95em) 0;
  container: columns / inline-size;
}
.columns > .column {
  flex: var(--share, 50) 1 0%;
  min-width: 0;
}
.columns > .column > :first-child {
  margin-top: 0;
}
.columns > .column > :last-child {
  margin-bottom: 0;
}
@container columns (max-width: 480px) {
  .columns > .column {
    flex-basis: 100%;
  }
}
/* In the editor, the spaces between the images (white space a flex row
   drops once it collapses) and what ProseMirror puts around images at a
   line's ends take no room in a row. */
#rich .image-row,
#rich .image-line {
  white-space: normal;
}
#rich :is(.image-row, .image-line) > img.ProseMirror-separator,
#rich :is(.image-row, .image-line) > br {
  display: none !important;
}
.columns > .column > p:first-child > img,
.prose .columns > .column > p:first-child > img {
  margin-top: 0;
}
@media print {
  :root {
    --image-max-height: 240mm;
  }
  article img:not([width]),
  .prose img:not([width]) {
    max-height: 240mm;
  }
}
"#####;

pub const RATEX_SVG_CSS: &str =
    "\n.ratex-svg{display:inline-block;vertical-align:baseline;overflow:visible}\n.katex-display{display:block;text-align:center}\n.katex-tagged>.katex{display:grid;grid-template-columns:1fr auto 1fr}\n.katex-tagged .ratex-svg:first-child{grid-column:2}\n.katex-tagged .ratex-svg:last-child{justify-self:end}";

pub const SERIF_STACK: &str =
    r#""Marklore Serif Latin","Marklore Serif SC","Songti SC",SimSun,serif"#;
pub const EXPORT_SANS: &str = "Noto Sans SC Variable";
pub const EXPORT_MONO: &str = "JetBrains Mono Variable";

pub fn font_family_stack(typeface: &str, built_in_cjk: bool) -> &'static str {
    match typeface {
        "serif" | "serif-literata" => SERIF_STACK,
        "kai" => r#""Marklore WenKai","Kaiti SC",KaiTi,STKaiti,"Songti SC",SimSun,serif"#,
        "yahei" => r#""Microsoft YaHei","Microsoft YaHei UI","PingFang SC",sans-serif"#,
        "classic" => r#"Arial,"Microsoft YaHei","PingFang SC",sans-serif"#,
        "book" => r#"Cambria,Georgia,"Songti SC",SimSun,serif"#,
        _ if built_in_cjk => r#""Noto Sans SC Variable","Noto Sans SC","Microsoft YaHei","PingFang SC",sans-serif"#,
        _ => r#""Noto Sans SC","Microsoft YaHei","PingFang SC",sans-serif"#,
    }
}

pub fn resolve_export_family_stack(
    typeface: &str,
    built_in_cjk: bool,
    reading_cjk: &str,
    reading_latin: &str,
    has_literata: bool,
    has_kai: bool,
    has_sans_sc: bool,
) -> String {
    let base: String = match typeface {
        "serif-literata" if has_literata => format!("\"Marklore Literata\",{SERIF_STACK}"),
        "kai" if has_kai => {
            r#""Marklore WenKai","Kaiti SC",KaiTi,STKaiti,"Songti SC",SimSun,serif"#.to_string()
        }
        "kai" => r#""Kaiti SC",KaiTi,STKaiti,"Songti SC",SimSun,serif"#.to_string(),
        "balanced" if has_sans_sc => {
            r#""Marklore Sans SC","Noto Sans SC","Microsoft YaHei","PingFang SC",sans-serif"#
                .to_string()
        }
        "system" if !reading_cjk.is_empty() => {
            format!("\"{reading_cjk}\",\"Microsoft YaHei\",\"PingFang SC\",sans-serif")
        }
        "system" => font_family_stack("yahei", false).to_string(),
        _ => font_family_stack(typeface, built_in_cjk).to_string(),
    };
    if !reading_latin.is_empty() {
        format!("\"{reading_latin}\",{base}")
    } else {
        base
    }
}

pub fn resolve_export_code_stack(
    code_font: &str,
    code_family: &str,
    has_maple: bool,
) -> Option<String> {
    match code_font {
        "maple" if has_maple => Some(
            r#""Marklore Maple Mono","JetBrains Mono Variable","Cascadia Mono",Consolas,Menlo,"Microsoft YaHei","PingFang SC",monospace"#
                .to_string(),
        ),
        "maple" => Some(
            r#""Maple Mono CN","JetBrains Mono Variable","Cascadia Mono",Consolas,Menlo,"Microsoft YaHei","PingFang SC",monospace"#
                .to_string(),
        ),
        "system" if !code_family.is_empty() => {
            Some(format!("\"{code_family}\",\"JetBrains Mono Variable\",Consolas,Menlo,\"Microsoft YaHei\",\"PingFang SC\",monospace"))
        }
        _ => None,
    }
}

pub fn font_weight_css(
    typeface: &str,
    built_in_cjk: bool,
    wght: u16,
    static_weight: u16,
    bold_weight: u16,
    heading_weight: u16,
) -> String {
    let family = font_family_stack(typeface, built_in_cjk);
    font_weight_css_with_stacks(
        built_in_cjk,
        family,
        None,
        wght,
        static_weight,
        bold_weight,
        heading_weight,
    )
}

pub fn font_weight_css_with_stacks(
    built_in_cjk: bool,
    family: &str,
    code_stack: Option<&str>,
    wght: u16,
    static_weight: u16,
    bold_weight: u16,
    heading_weight: u16,
) -> String {
    let code_css = match code_stack {
        Some(cf) if !cf.is_empty() => format!("\ncode,pre{{font-family:{cf}}}"),
        _ => String::new(),
    };
    if built_in_cjk {
        return format!(
            "\n.katex .cjk_fallback{{font-family:{family}}}{code_css}\n:root{{--strong-weight:{bold_weight}}}\nbody{{font-family:{family};font-weight:{wght}}} strong,b,th{{font-weight:{bold_weight}}} h1,h2,h3,h4,h5,h6{{font-weight:{heading_weight}}} .fm-title{{font-weight:{heading_weight}}}"
        );
    }
    format!(
        "\n.katex .cjk_fallback{{font-family:{family}}}{code_css}\n:root{{--strong-weight:{bold_weight}}}\nbody{{font-family:{family};font-weight:{static_weight};font-variation-settings:\"wght\" {wght}}} strong,b,th{{font-weight:{bold_weight};font-variation-settings:\"wght\" {bold_weight}}} h1,h2,h3,h4,h5,h6{{font-weight:{heading_weight};font-variation-settings:\"wght\" {heading_weight}}} .fm-title{{font-weight:{heading_weight};font-variation-settings:\"wght\" {heading_weight}}} pre,.katex{{font-variation-settings:normal}}"
    )
}

pub fn reading_style_css(reading_style: &str, typeface: &str) -> &'static str {
    match reading_style {
        "relaxed" => "\n:root{--exp-lh:1.85;--exp-pre-lh:1.65;--table-lh:1.65;--gap-scale:1.15}",
        "compact" => "\n:root{--exp-lh:1.7;--exp-head-lh:1.3;--h1-scale:1.6;--h2-scale:1.32;--h3-scale:1.15;--h4-scale:1.05;--h5-scale:1;--h6-scale:0.94;--exp-h1-m:0 0 0.95em;--exp-h2-m:1.55em 0 0.45em;--exp-h3-m:1.55em 0 0.45em;--exp-h4-m:0.95em 0 0.45em;--exp-h5-m:0.95em 0 0.45em;--exp-h6-m:0.95em 0 0.45em;--exp-sec-h2-mt:calc(1.55em * var(--h2-scale));--exp-sec-h3-mt:calc(1.55em * var(--h3-scale));--exp-sec-h4-mt:calc(0.95em * var(--h4-scale));--exp-sec-h5-mt:calc(0.95em * var(--h5-scale));--exp-sec-h6-mt:calc(0.95em * var(--h6-scale));--exp-p-mb:0.95em;--exp-list-m:0.95em 0;--exp-li-y:0.28em;--exp-li-p-y:0.95em;--exp-sublist-y:0.45em 0;--exp-hr-y:0.95em;--exp-img-y:0.95em;--gap-row-y:0.95em;--gap-col-y:0.95em;--pad-pre:12px 16px 14px;--exp-pre-y:0.95em;--exp-pre-lh:1.5;--exp-bq-m:0.95em 0;--pad-bq:0.45em 1.05em;--exp-bq-border:3px solid color-mix(in srgb,var(--accent) 42%,transparent);--exp-bq-bg:color-mix(in srgb,var(--accent) 3.5%,var(--reading-paper));--exp-bq-radius:0 4px 4px 0;--gap-table-y:0.95em;--table-lh:1.5;--pad-table-cell:0.45em 0.8em;--exp-table-m:0.95em 0;--exp-cell-pad:0.45em 0.8em;--exp-details-m:0.95em 0;--exp-math-y:0.95em;--exp-math-pair:0.95em;--pad-math-y:0.125em;--fn-sep-display:none;--exp-fn-size:0.88em;--exp-fn-lh:1.65;--exp-fn-mt:1.55em;--exp-fn-pt:0.95em;--exp-fn-color:var(--muted);--exp-fn-list-m:0;--exp-fn-li-y:0.28em;--exp-fn-p-y:0;--exp-fn-p2-mt:0.45em}",
        _ if matches!(typeface, "serif" | "serif-literata") => "\n:root{--exp-lh:1.7}",
        _ => "",
    }
}

/// Emits `:root` math scale overrides when `typeface` or `scales` differs from
/// the serif defaults (`0.96` inline / `1.06` display).
pub fn math_scale_css(typeface: &str, scales: Option<(f32, f32)>) -> String {
    let is_serif = matches!(typeface, "serif" | "serif-literata");
    match scales {
        Some((inline, display)) => {
            if is_serif
                && (inline - 0.96).abs() < 1e-6
                && (display - 1.06).abs() < 1e-6
            {
                String::new()
            } else {
                format!("\n:root{{--math-inline-scale:{inline};--math-display-scale:{display}}}")
            }
        }
        None if is_serif => String::new(),
        None => "\n:root{--math-inline-scale:1.05;--math-display-scale:1.12}".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_export_code_stack;

    #[test]
    fn export_code_stack_includes_macos_fallbacks() {
        let maple = resolve_export_code_stack("maple", "", true).unwrap();
        assert!(maple.contains("Menlo"));
        assert!(maple.contains("\"PingFang SC\""));
        let sys = resolve_export_code_stack("system", "Menlo", false).unwrap();
        assert!(sys.starts_with("\"Menlo\""));
        assert!(sys.contains("\"PingFang SC\""));
    }
}
