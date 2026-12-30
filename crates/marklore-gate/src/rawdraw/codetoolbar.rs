//! Code-block toolbar matching Electron's `src/code-blocks.js`,
//! `src/code-blocks.css`, `src/rich/blocks.js`, and `src/rich/rich.css`:
//! `复制` (with `已复制` feedback), `换行` toggle (+ horizontal scroll when off),
//! and Edit-mode language picker (curated list + free text).

use std::cell::{Cell, RefCell};
#[cfg(feature = "shot")]
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, CursorStyle, ElementId, Entity, FocusHandle, Focusable, Hsla,
    KeyBinding, MouseButton, MouseDownEvent, Pixels, Point, RenderOnce, ScrollHandle, Size,
    Subscription, TextAlign, Window, actions, canvas, div, fill, linear_color_stop,
    linear_gradient, point, px, relative, size,
};
use marklore_core::codeblock::{CodeBlock, params_lang};
use marklore_core::diffview::LineKind;
use marklore_core::edit::{Flat, TextPath};
use marklore_core::i18n::{t, t_plural};

use crate::codeedit::CODE_SIZE;
use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::diagram_view::CARD_BORDER;
use crate::editor::Editor;
use crate::find::{FindInput, SearchEvent, SearchField};
use crate::floating::{FloatSpec, Side, mount_in_window, place_floating};
use crate::icons::{Icon, icon};
use crate::quoteedit::CodeClip;
use crate::rawdraw::hscroll::{BarSizes, HScrollbar, ScrollBox, bar_sizes};
use crate::settings::ReadingStyle;
use crate::shell_style::{elevation, mono_font, space, ui_font};
use crate::textblock::{
    CodeSpan, Formulas, Line, TextBlock, TextStyle, UNWRAPPED_W, layout_read_only_at,
};
use crate::tooltip::Tooltip;

const COPY_RESET_MS: u64 = 1600;
const MENU_WIDTH: f32 = 260.0;
const MENU_MAX_HEIGHT: f32 = 240.0;
const FIELD_WIDTH: f32 = 132.0;
const FOLD_MAX_LINES: usize = 30;
const FOLD_MAX_CHARS: usize = 4000;
const FOLD_COLLAPSED_EM: f32 = 18.0;
const FOLD_FADE_EM: f32 = 7.0;

pub(crate) fn code_line_count(source: &str) -> usize {
    let trimmed = source
        .strip_suffix("\r\n")
        .or_else(|| source.strip_suffix('\n'))
        .unwrap_or(source);
    trimmed.split('\n').count()
}

pub(crate) fn code_fold_lines(source: &str) -> Option<usize> {
    let lines = code_line_count(source);
    (lines > FOLD_MAX_LINES || source.encode_utf16().count() > FOLD_MAX_CHARS).then_some(lines)
}

/// Shared predicate for whether a rendered code box is long enough to fold.
pub(crate) fn foldable_code_lines(editable: bool, params: &str, text: &str) -> Option<usize> {
    if editable || crate::diagram::is_mermaid_info(params) {
        return None;
    }
    code_fold_lines(text)
}

/// What is seen of folded code, among a text of `font_px`.
pub(crate) fn folded_code_h(font_px: f32) -> f32 {
    font_px * CODE_SIZE * FOLD_COLLAPSED_EM
}

/// How a view shows a code block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CodeLook {
    pub wrap: bool,
    /// The height the code is cut at, folded or while its fold moves.
    pub cut_h: Option<f32>,
    /// The height a diagram fits into, or `None` where its text is shown.
    pub viewport_h: Option<f32>,
    /// `TextStyle::page_scale` of the page it is on.
    pub page_scale: f32,
    /// The editor and block that own a diagram's measured width and inline zoom.
    pub diagram_owner: Option<crate::diagram_view::DiagramOwner>,
}

/// Resolved code card display state shared by drawing and height estimation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedCodeLook {
    pub look: CodeLook,
    pub fold_lines: Option<usize>,
    pub is_collapsed: bool,
    pub fold_frame: Option<crate::motion::FoldFrame>,
}

/// One decision shared by drawing and height estimation for code card display state.
pub(crate) fn resolve_code_look(
    editable: bool,
    params: &str,
    text: &str,
    code_open: bool,
    code_wrap: bool,
    fold_frame: Option<crate::motion::FoldFrame>,
    font_px: f32,
    viewport_h: Option<f32>,
    page_scale: f32,
    diagram_owner: Option<crate::diagram_view::DiagramOwner>,
) -> ResolvedCodeLook {
    let is_mermaid = crate::diagram::is_mermaid_info(params);
    let fold_lines = foldable_code_lines(editable, params, text);
    let is_collapsed = fold_lines.is_some() && !code_open;
    let active_frame = fold_lines.and_then(|_| fold_frame.filter(|frame| frame.target_expanded == !is_collapsed));
    let cut_h = fold_lines.and_then(|_| match active_frame {
        Some(frame) => (!frame.need_measure || frame.target_expanded).then_some(frame.cur_h),
        None => is_collapsed.then(|| folded_code_h(font_px)),
    });
    let look = CodeLook {
        wrap: is_mermaid || code_wrap,
        cut_h,
        viewport_h,
        page_scale,
        diagram_owner,
    };
    ResolvedCodeLook {
        look,
        fold_lines,
        is_collapsed,
        fold_frame: active_frame,
    }
}

impl CodeLook {
    /// In a view that only shows it, as it is there at first.
    pub(crate) fn read_only(block: &CodeBlock, font_px: f32, viewport_h: f32, page_scale: f32) -> Self {
        let state = CodeCardState::default();
        Self::for_preview(block, !state.collapsed, state.wrap, font_px, viewport_h, page_scale)
    }

    /// In a read-only preview card with its own open/wrap preferences.
    pub(crate) fn for_preview(
        block: &CodeBlock,
        code_open: bool,
        code_wrap: bool,
        font_px: f32,
        viewport_h: f32,
        page_scale: f32,
    ) -> Self {
        resolve_code_look(
            false,
            &block.params,
            &block.text,
            code_open,
            code_wrap,
            None,
            font_px,
            Some(viewport_h),
            page_scale,
            None,
        )
        .look
    }
}

/// The height of the card of the code block `raw`, read as `block`, `width`
/// wide among `est`, before it is laid out.
pub(crate) fn code_card_height(
    raw: &str,
    block: &CodeBlock,
    look: CodeLook,
    est: &crate::sections::EstimateStyle,
    width: f32,
) -> f32 {
    let m = toolbar_metrics_for(look.page_scale, est.reading_style, est.ui_xs_size);
    let source_open = look.viewport_h.is_none();
    let error_h = match crate::diagram_view::decide_diagram(
        raw,
        Some(block),
        source_open,
        px(est.font_px),
        px(width),
        look.viewport_h.unwrap_or(0.0),
        look.page_scale,
        look.diagram_owner,
        false,
    ) {
        crate::diagram_view::DiagramChoice::Pending { frame, .. } => {
            return m.around_body_h() + 2.0 * crate::diagram_view::HOST_PAD + frame.1;
        }
        crate::diagram_view::DiagramChoice::Drawn { frame, .. } => {
            return m.around_body_h() + 2.0 * crate::diagram_view::HOST_PAD + frame.height;
        }
        crate::diagram_view::DiagramChoice::Source => 0.0,
        crate::diagram_view::DiagramChoice::SourceWithError(msg) => {
            crate::diagram_view::error_height(&msg, width, est.ui_sm)
        }
    };
    let size = est.font_px * CODE_SIZE;
    let room = look.wrap.then(|| (width - 2.0 * (CARD_BORDER + m.pre_pad_x)) / size);
    let rows = crate::sections::code_rows(&block.text, room) as f32;
    let line_h = size * est.code_line_height;
    let h = m.pre_pad_t + rows * line_h + m.pre_pad_b;
    let body = look.cut_h.map_or(h, |cut| h.min(cut));
    m.around_body_h() + body + error_h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LangEntry {
    pub name: &'static str,
    pub title: &'static str,
    pub aliases: &'static [&'static str],
}

/// Curated language list matching Electron's `src/highlighting.js` `codeLanguages()`.
pub(crate) const LANGUAGES: &[LangEntry] = &[
    LangEntry { name: "bash", title: "Bash", aliases: &["sh", "zsh"] },
    LangEntry { name: "c", title: "C", aliases: &["h"] },
    LangEntry { name: "cmake", title: "CMake", aliases: &["cmake.in"] },
    LangEntry { name: "cpp", title: "C++", aliases: &["cc", "c++", "h++", "hpp", "hh", "hxx", "cxx"] },
    LangEntry { name: "csharp", title: "C#", aliases: &["cs", "c#"] },
    LangEntry { name: "css", title: "CSS", aliases: &[] },
    LangEntry { name: "dart", title: "Dart", aliases: &[] },
    LangEntry { name: "diff", title: "Diff", aliases: &["patch"] },
    LangEntry { name: "dockerfile", title: "Dockerfile", aliases: &["docker"] },
    LangEntry { name: "go", title: "Go", aliases: &["golang"] },
    LangEntry { name: "graphql", title: "GraphQL", aliases: &["gql"] },
    LangEntry { name: "groovy", title: "Groovy", aliases: &[] },
    LangEntry { name: "haskell", title: "Haskell", aliases: &["hs"] },
    LangEntry { name: "xml", title: "HTML, XML", aliases: &["html", "xhtml", "rss", "atom", "xjb", "xsd", "xsl", "plist", "wsf", "svg"] },
    LangEntry { name: "java", title: "Java", aliases: &["jsp"] },
    LangEntry { name: "javascript", title: "JavaScript", aliases: &["js", "jsx", "mjs", "cjs"] },
    LangEntry { name: "json", title: "JSON", aliases: &["jsonc", "json5"] },
    LangEntry { name: "julia", title: "Julia", aliases: &["jl"] },
    LangEntry { name: "kotlin", title: "Kotlin", aliases: &["kt", "kts", "ktm", "ktx"] },
    LangEntry { name: "latex", title: "LaTeX", aliases: &["tex"] },
    LangEntry { name: "less", title: "Less", aliases: &[] },
    LangEntry { name: "lua", title: "Lua", aliases: &["pluto"] },
    LangEntry { name: "makefile", title: "Makefile", aliases: &["mk", "mak", "make"] },
    LangEntry { name: "markdown", title: "Markdown", aliases: &["md", "mkdown", "mkd"] },
    LangEntry { name: "matlab", title: "Matlab", aliases: &[] },
    LangEntry { name: "mermaid", title: "Mermaid", aliases: &[] },
    LangEntry { name: "objectivec", title: "Objective-C", aliases: &["mm", "objc", "obj-c", "obj-c++", "objective-c++"] },
    LangEntry { name: "perl", title: "Perl", aliases: &["pl", "pm"] },
    LangEntry { name: "php", title: "php", aliases: &[] },
    LangEntry { name: "php-template", title: "PHP template", aliases: &[] },
    LangEntry { name: "text", title: "Plain text", aliases: &["plaintext", "txt"] },
    LangEntry { name: "powershell", title: "PowerShell", aliases: &["pwsh", "ps", "ps1"] },
    LangEntry { name: "python", title: "Python", aliases: &["py", "gyp", "ipython"] },
    LangEntry { name: "python-repl", title: "python-repl", aliases: &["pycon"] },
    LangEntry { name: "r", title: "R", aliases: &[] },
    LangEntry { name: "ruby", title: "Ruby", aliases: &["rb", "gemspec", "podspec", "thor", "irb"] },
    LangEntry { name: "rust", title: "Rust", aliases: &["rs"] },
    LangEntry { name: "scala", title: "Scala", aliases: &[] },
    LangEntry { name: "scss", title: "SCSS", aliases: &[] },
    LangEntry { name: "shell", title: "Shell Session", aliases: &["console", "shellsession"] },
    LangEntry { name: "sql", title: "SQL", aliases: &[] },
    LangEntry { name: "swift", title: "Swift", aliases: &[] },
    LangEntry { name: "ini", title: "TOML, also INI", aliases: &["toml"] },
    LangEntry { name: "typescript", title: "TypeScript", aliases: &["ts", "tsx", "mts", "cts"] },
    LangEntry { name: "vbnet", title: "Visual Basic .NET", aliases: &["vb"] },
    LangEntry { name: "wasm", title: "WebAssembly", aliases: &[] },
    LangEntry { name: "yaml", title: "YAML", aliases: &["yml"] },
];

pub(crate) fn first_word_lower(value: &str) -> String {
    value
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn display_lang_label(params: &str) -> String {
    let first = params.split_whitespace().next().unwrap_or("");
    let raw = if first.is_empty() { "text" } else { first };
    raw.chars().take(40).collect()
}

/// Match rank matching Electron's `src/rich/blocks.js:139`:
/// 0 = exact name/alias, 1 = prefix of name/alias, 2 = prefix of title,
/// 3 = substring of name/alias/title, 4 = empty query, None = no match.
pub(crate) fn rank_lang(entry: &LangEntry, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(4);
    }
    if entry.name == q || entry.aliases.contains(&q) {
        return Some(0);
    }
    if entry.name.starts_with(q) || entry.aliases.iter().any(|a| a.starts_with(q)) {
        return Some(1);
    }
    let title = entry.title.to_ascii_lowercase();
    if title.starts_with(q) {
        return Some(2);
    }
    if entry.name.contains(q)
        || entry.aliases.iter().any(|a| a.contains(q))
        || title.contains(q)
    {
        return Some(3);
    }
    None
}

/// Filters and ranks `LANGUAGES` matching Electron's `languageMenu.filter`.
/// Returns `(matching_indices, initial_active_index)`.
pub(crate) fn filter_languages(value: &str, typed: bool) -> (Vec<usize>, isize) {
    let q = first_word_lower(value);
    let query = if typed { q.as_str() } else { "" };
    let mut ranked: Vec<(u8, String, usize)> = LANGUAGES
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| {
            rank_lang(entry, query).map(|r| (r, entry.title.to_ascii_lowercase(), i))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let items: Vec<usize> = ranked.into_iter().map(|(_, _, i)| i).collect();
    let active = if items.is_empty() {
        -1
    } else if typed {
        if q.is_empty() { -1 } else { 0 }
    } else {
        items
            .iter()
            .position(|&i| {
                let e = &LANGUAGES[i];
                e.name == q || e.aliases.contains(&q.as_str())
            })
            .map_or(-1, |pos| pos as isize)
    };
    (items, active)
}

/// Replaces the first word of `current` with the picked language, keeping any
/// exact alias the user typed and preserving trailing words (`src/rich/blocks.js:243`).
pub(crate) fn apply_pick(current: &str, entry: &LangEntry) -> String {
    let mut parts = current.split_whitespace();
    let first = parts.next().unwrap_or("");
    let q = first.to_ascii_lowercase();
    let rest: Vec<&str> = parts.collect();
    let chosen = if entry.name == q || entry.aliases.contains(&q.as_str()) {
        q.as_str()
    } else {
        entry.name
    };
    if rest.is_empty() {
        chosen.to_string()
    } else {
        format!("{chosen} {}", rest.join(" "))
    }
}

struct LangPickerState {
    path: TextPath,
    orig_params: String,
    input: Entity<FindInput>,
    menu_scroll: ScrollHandle,
    items: Vec<usize>,
    active: isize,
    typed: bool,
    field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    done: Rc<Cell<bool>>,
    _blur_sub: Subscription,
}

#[derive(Default)]
struct CopyFeedbackState {
    copied: bool,
    copy_gen: u64,
}

struct DiffBgCache {
    inner_w_bits: u32,
    size_bits: u32,
    lh_bits: u32,
    wrap: bool,
    text_hash: u64,
    text_len: usize,
    bands: Vec<(Pixels, Pixels, Hsla)>,
}

pub(crate) struct CodeCardState {
    wrap: bool,
    collapsed: bool,
    hscroll: ScrollHandle,
    picker: Option<LangPickerState>,
    diff_bg: Rc<RefCell<Option<DiffBgCache>>>,
}

impl Default for CodeCardState {
    fn default() -> Self {
        Self {
            wrap: true,
            collapsed: true,
            hscroll: ScrollHandle::new(),
            picker: None,
            diff_bg: Rc::default(),
        }
    }
}

fn diff_line_bg(kind: LineKind) -> Option<Hsla> {
    let hl = crate::theme::code_highlight();
    match kind {
        LineKind::Add => Some(hl.diff_add_bg),
        LineKind::Delete => Some(hl.diff_del_bg),
        LineKind::Hunk => Some(hl.diff_hunk_bg),
        _ => None,
    }
}

fn diff_visual_bands_from_spans(
    text: &str,
    spans: impl IntoIterator<Item = (std::ops::Range<usize>, Pixels, Pixels)>,
) -> Vec<(Pixels, Pixels, Hsla)> {
    let diff_lines: Vec<_> = marklore_core::diffview::lines(text).collect();
    let mut bands: Vec<(Pixels, Pixels, Hsla)> = Vec::new();
    let mut dl_ix = 0usize;
    for (range, top, bottom) in spans {
        while dl_ix < diff_lines.len() && diff_lines[dl_ix].bytes.end <= range.start {
            dl_ix += 1;
        }
        let Some(dl) = diff_lines.get(dl_ix) else {
            break;
        };
        if range.start < dl.bytes.start {
            continue;
        }
        let Some(bg) = diff_line_bg(dl.kind) else {
            continue;
        };
        if let Some(prev) = bands.last_mut()
            && prev.2 == bg
            && f32::from(top - prev.1).abs() < 0.5
        {
            prev.1 = bottom;
        } else {
            bands.push((top, bottom, bg));
        }
    }
    bands
}

fn diff_visual_bands(text: &str, visual_lines: &[Line]) -> Vec<(Pixels, Pixels, Hsla)> {
    diff_visual_bands_from_spans(
        text,
        visual_lines.iter().map(|vis| (vis.range.clone(), vis.top, vis.bottom)),
    )
}

fn diff_bg_canvas(
    cache: Rc<RefCell<Option<DiffBgCache>>>,
    flat: Rc<Flat>,
    highlights: Rc<Vec<CodeSpan>>,
    code_style: TextStyle,
    wrap: bool,
    pad_x: f32,
    pad_t: f32,
) -> AnyElement {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    flat.text.hash(&mut hasher);
    let text_hash = hasher.finish();
    let text_len = flat.text.len();
    let size_bits = f32::from(code_style.size).to_bits();
    let lh_bits = code_style.line_height.to_bits();
    canvas(
        move |bounds, window, cx| {
            let inner_w = if wrap {
                (bounds.size.width - px(2.0 * pad_x)).max(px(1.0))
            } else {
                UNWRAPPED_W
            };
            let inner_w_bits = f32::from(inner_w).to_bits();
            let mut slot = cache.borrow_mut();
            let hit = slot.as_ref().is_some_and(|c| {
                c.wrap == wrap
                    && (!wrap || c.inner_w_bits == inner_w_bits)
                    && c.size_bits == size_bits
                    && c.lh_bits == lh_bits
                    && c.text_hash == text_hash
                    && c.text_len == text_len
            });
            if !hit {
                let lay = layout_read_only_at(
                    &flat,
                    None,
                    &code_style,
                    inner_w,
                    &Formulas::default(),
                    None,
                    Some(&highlights),
                    None,
                    &[],
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                let bands = diff_visual_bands(&flat.text, &lay.lines);
                *slot = Some(DiffBgCache {
                    inner_w_bits,
                    size_bits,
                    lh_bits,
                    wrap,
                    text_hash,
                    text_len,
                    bands,
                });
            }
            slot.as_ref().map(|c| c.bands.clone()).unwrap_or_default()
        },
        move |bounds, bands, window, _| {
            for (top, bottom, color) in bands {
                if bottom > top {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), bounds.top() + px(pad_t) + top),
                            size(bounds.size.width, bottom - top),
                        ),
                        color,
                    ));
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// The sizes of a code card, in pixels.
#[derive(Clone, Copy)]
struct ToolbarMetrics {
    min_h: f32,
    pad_t: f32,
    pad_r: f32,
    pad_b: f32,
    pad_l: f32,
    line_h: f32,
    btn_min_h: f32,
    btn_pad_y: f32,
    btn_pad_x: f32,
    pre_pad_t: f32,
    pre_pad_x: f32,
    pre_pad_b: f32,
    text: f32,
    gap: f32,
    btn_gap: f32,
    btn_radius: f32,
    icon: f32,
    icon_gap: f32,
    card_radius: f32,
    hscroll: BarSizes,
}

impl ToolbarMetrics {
    /// The height of a card without its body: the bar with the line under it,
    /// and the card's border.
    fn around_body_h(&self) -> f32 {
        let button = self.btn_min_h.max(self.text * self.line_h + 2.0 * self.btn_pad_y);
        self.min_h.max(self.pad_t + button + self.pad_b + CARD_BORDER) + 2.0 * CARD_BORDER
    }
}

/// The sizes in `reading_style` with `xs_size`, on a page of the scale `k`
/// (`TextStyle::page_scale`).
fn toolbar_metrics_for(k: f32, reading_style: ReadingStyle, xs_size: f32) -> ToolbarMetrics {
    let compact = matches!(reading_style, ReadingStyle::Compact);
    let by_style = |tight: f32, wide: f32| if compact { tight } else { wide };
    ToolbarMetrics {
        min_h: by_style(27.0, 0.0) * k,
        pad_t: by_style(2.0, 4.0) * k,
        pad_r: by_style(8.0, 10.0) * k,
        pad_b: by_style(2.0, 4.0) * k,
        pad_l: by_style(14.0, 16.0) * k,
        line_h: by_style(1.4, 1.5),
        btn_min_h: by_style(22.0, 26.0) * k,
        btn_pad_y: by_style(2.0, 3.0) * k,
        btn_pad_x: 6.0 * k,
        pre_pad_t: by_style(12.0, 14.0) * k,
        pre_pad_x: 16.0 * k,
        pre_pad_b: by_style(14.0, 16.0) * k,
        text: xs_size * k,
        gap: 12.0 * k,
        btn_gap: 4.0 * k,
        btn_radius: 4.0 * k,
        icon: 14.0 * k,
        icon_gap: 5.0 * k,
        card_radius: 7.0 * k,
        hscroll: bar_sizes(k),
    }
}

/// The sizes in the reading style that is set, on a page of the scale `k`
/// (`TextStyle::page_scale`).
fn toolbar_metrics(k: f32) -> ToolbarMetrics {
    let (reading_style, xs_size) = crate::settings::with_current(|s| {
        (s.reading_style, crate::shell_style::ui_scale_for(s.ui_size).xs.size)
    });
    toolbar_metrics_for(k, reading_style, xs_size)
}

/// The space around code in its card, in the reading style that is set.
pub(crate) fn code_padding(d: gpui::Div, style: &TextStyle) -> gpui::Div {
    let m = toolbar_metrics(style.page_scale);
    d.px(px(m.pre_pad_x)).pt(px(m.pre_pad_t)).pb(px(m.pre_pad_b))
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
pub(crate) struct CodeToolbarSnapshot {
    pub lang: String,
    pub params: String,
    pub wrap: bool,
    pub copied: bool,
    pub picker_open: bool,
    pub hscroll_key: String,
    pub copy_bounds: Option<Bounds<Pixels>>,
    pub wrap_bounds: Option<Bounds<Pixels>>,
    pub lang_bounds: Option<Bounds<Pixels>>,
    pub foldable: bool,
    pub collapsed: bool,
    pub fold_lines: Option<usize>,
    pub fold_bounds: Option<Bounds<Pixels>>,
    pub body_height: f32,
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
pub(crate) struct LangMenuSnapshot {
    pub count: usize,
    pub active: isize,
    pub items: Vec<String>,
    pub row_bounds: Vec<Bounds<Pixels>>,
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
pub(crate) struct DiagramCopySnapshot {
    pub copied: bool,
    pub copy_bounds: Option<Bounds<Pixels>>,
    pub zoom_label: String,
    pub can_zoom_out: bool,
    pub can_zoom_in: bool,
    pub zoom_out_bounds: Option<Bounds<Pixels>>,
    pub zoom_reset_bounds: Option<Bounds<Pixels>>,
    pub zoom_in_bounds: Option<Bounds<Pixels>>,
    pub zoom_out_focused: bool,
    pub zoom_reset_focused: bool,
    pub zoom_in_focused: bool,
}

#[cfg(feature = "shot")]
thread_local! {
    static SHOT_TOOLBARS: RefCell<HashMap<(Option<gpui::EntityId>, TextPath), CodeToolbarSnapshot>> =
        RefCell::new(HashMap::new());
    static SHOT_DIAGRAM_COPY: RefCell<HashMap<(Option<gpui::EntityId>, TextPath), DiagramCopySnapshot>> =
        RefCell::new(HashMap::new());
    static SHOT_MENU: RefCell<Option<LangMenuSnapshot>> = const { RefCell::new(None) };
    static SHOT_LANG_INPUT: RefCell<Option<gpui::WeakEntity<FindInput>>> = const { RefCell::new(None) };
}

#[cfg(feature = "shot")]
pub(crate) fn focused_lang_input(window: &Window, cx: &App) -> Option<Entity<FindInput>> {
    let weak = SHOT_LANG_INPUT.with(|c| c.borrow().clone())?;
    let inp = weak.upgrade()?;
    inp.read(cx).is_focused(window).then_some(inp)
}

#[cfg(feature = "shot")]
pub(crate) fn shot_toolbar(editor_id: Option<gpui::EntityId>, path: &TextPath) -> Option<CodeToolbarSnapshot> {
    SHOT_TOOLBARS.with(|m| m.borrow().get(&(editor_id, path.clone())).cloned())
}

#[cfg(feature = "shot")]
pub(crate) fn shot_toolbars_for(editor_id: Option<gpui::EntityId>) -> Vec<(TextPath, CodeToolbarSnapshot)> {
    SHOT_TOOLBARS.with(|m| {
        let mut items: Vec<_> = m
            .borrow()
            .iter()
            .filter(|((eid, _), _)| *eid == editor_id)
            .map(|((_, p), s)| (p.clone(), s.clone()))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    })
}

#[cfg(feature = "shot")]
pub(crate) fn shot_menu() -> Option<LangMenuSnapshot> {
    SHOT_MENU.with(|m| m.borrow().clone())
}

#[cfg(feature = "shot")]
pub(crate) fn shot_diagram_copy(editor_id: Option<gpui::EntityId>, path: &TextPath) -> Option<DiagramCopySnapshot> {
    SHOT_DIAGRAM_COPY.with(|m| m.borrow().get(&(editor_id, path.clone())).cloned())
}

#[cfg(feature = "shot")]
pub(crate) fn clear_editor_shot_toolbars(editor_id: gpui::EntityId) {
    SHOT_TOOLBARS.with(|m| m.borrow_mut().retain(|(eid, _), _| *eid != Some(editor_id)));
    SHOT_DIAGRAM_COPY.with(|m| m.borrow_mut().retain(|(eid, _), _| *eid != Some(editor_id)));
}

#[cfg(feature = "shot")]
pub(crate) fn clear_block_shot_toolbars(editor_id: gpui::EntityId, block: usize) {
    SHOT_TOOLBARS.with(|m| m.borrow_mut().retain(|(eid, p), _| *eid != Some(editor_id) || p.block != block));
    SHOT_DIAGRAM_COPY.with(|m| m.borrow_mut().retain(|(eid, p), _| *eid != Some(editor_id) || p.block != block));
}

#[cfg(feature = "shot")]
pub(crate) fn retain_shot_toolbars(editor_id: gpui::EntityId, keep: impl Fn(usize) -> bool) {
    SHOT_TOOLBARS.with(|m| m.borrow_mut().retain(|(eid, p), _| *eid != Some(editor_id) || keep(p.block)));
    SHOT_DIAGRAM_COPY.with(|m| m.borrow_mut().retain(|(eid, p), _| *eid != Some(editor_id) || keep(p.block)));
}

fn place_lang_menu(field_bounds: Option<Bounds<Pixels>>, viewport: Size<Pixels>) -> Point<Pixels> {
    let anchor = field_bounds
        .unwrap_or_else(|| Bounds::new(point(px(16.0), px(60.0)), size(px(FIELD_WIDTH), px(0.0))));
    place_floating(FloatSpec {
        gap: space::S1,
        clamp_x: (false, false),
        keep: Some(Side::Below),
        ..FloatSpec::in_window(anchor, size(px(MENU_WIDTH), px(MENU_MAX_HEIGHT)), viewport, Side::Below)
    })
    .origin
}

fn step_lang_picker(len: usize, active: isize, down: bool) -> isize {
    let step = ListStep::By(if down { 1 } else { -1 });
    step_list_cursor(usize::try_from(active).ok(), step, len, |_| true, ListEdge::Wrap)
        .map_or(active, |ix| ix as isize)
}

fn close_picker(
    state: &Entity<CodeCardState>,
    editor: &Entity<Editor>,
    keep: bool,
    refocus_editor: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let commit = state.update(cx, |st, cx| {
        let picker = st.picker.as_ref()?;
        if picker.done.get() {
            return None;
        }
        picker.done.set(true);
        let picker = st.picker.take().unwrap();
        let value = picker.input.read(cx).text.trim().to_string();
        Some((picker.path, picker.orig_params, value))
    });
    #[cfg(feature = "shot")]
    if commit.is_some() {
        SHOT_MENU.with(|m| *m.borrow_mut() = None);
        SHOT_LANG_INPUT.with(|c| *c.borrow_mut() = None);
    }
    let Some((path, orig_params, value)) = commit else {
        return;
    };
    editor.update(cx, |ed, cx| {
        if keep && value != orig_params {
            ed.set_code_language(&path, &value, cx);
        } else {
            cx.notify();
        }
    });
    if refocus_editor {
        let ed_focus = editor.read(cx).focus.clone();
        window.focus(&ed_focus, cx);
    }
}

fn open_picker(
    state: &Entity<CodeCardState>,
    editor: &Entity<Editor>,
    path: TextPath,
    orig_params: String,
    window: &mut Window,
    cx: &mut App,
) {
    let p = crate::theme::palette();
    let (items, active) = filter_languages(&orig_params, false);
    let state_ev = state.clone();
    let ed_ev = editor.clone();
    let on_event = move |ev: SearchEvent, window: &mut Window, cx: &mut App| match ev {
        SearchEvent::Query(val) => {
            state_ev.update(cx, |st, _| {
                if let Some(picker) = st.picker.as_mut() {
                    picker.typed = true;
                    let (items, active) = filter_languages(&val, true);
                    picker.items = items;
                    picker.active = active;
                    if active >= 0 {
                        picker.menu_scroll.scroll_to_item(active as usize);
                    }
                }
            });
            ed_ev.update(cx, |_, cx| cx.notify());
        }
        SearchEvent::StepList(down) => {
            state_ev.update(cx, |st, _| {
                if let Some(picker) = st.picker.as_mut()
                    && !picker.items.is_empty()
                {
                    picker.active = step_lang_picker(picker.items.len(), picker.active, down);
                    picker.menu_scroll.scroll_to_item(picker.active as usize);
                }
            });
            ed_ev.update(cx, |_, cx| cx.notify());
        }
        SearchEvent::Submit(_) => {
            state_ev.update(cx, |st, cx| {
                if let Some(picker) = st.picker.as_ref()
                    && picker.active >= 0
                    && let Some(&entry_ix) = picker.items.get(picker.active as usize)
                {
                    let entry = &LANGUAGES[entry_ix];
                    picker.input.update(cx, |inp, cx| {
                        let next = apply_pick(&inp.text, entry);
                        inp.set_text(&next, cx);
                    });
                }
            });
            close_picker(&state_ev, &ed_ev, true, true, window, cx);
        }
        SearchEvent::Cancel => close_picker(&state_ev, &ed_ev, false, true, window, cx),
        SearchEvent::Cleared | SearchEvent::Tab => {}
    };

    let input = cx.new(|cx| {
        let mut inp = FindInput::new_search("code-lang-input", "LinkInput", "text", false, on_event, cx);
        inp.set_text(&orig_params, cx);
        inp.select_all_text(cx);
        inp.set_text_style(Some(crate::find::InputTextSize::Step(crate::shell_style::typography::ScaleStep::Xs)), false, cx);
        inp.set_text_color(Some(p.code_toolbar_lang_hover_fg), cx);
        inp
    });
    let input_focus = input.read(cx).focus_handle(cx);
    let menu_scroll = ScrollHandle::new();
    if active >= 0 {
        menu_scroll.scroll_to_item(active as usize);
    }

    let state_blur = state.clone();
    let ed_blur = editor.clone();
    state.update(cx, |st, cx| {
        let blur_sub = cx.on_blur(&input_focus, window, move |_, window, cx| {
            let st_ref = state_blur.clone();
            let ed_ref = ed_blur.clone();
            window.defer(cx, move |window, cx| {
                close_picker(&st_ref, &ed_ref, true, false, window, cx);
            });
        });
        st.picker = Some(LangPickerState {
            path,
            orig_params,
            input: input.clone(),
            menu_scroll,
            items,
            active,
            typed: false,
            field_bounds: Rc::new(Cell::new(None)),
            done: Rc::new(Cell::new(false)),
            _blur_sub: blur_sub,
        });
    });
    #[cfg(feature = "shot")]
    {
        let weak = input.downgrade();
        SHOT_LANG_INPUT.with(|c| *c.borrow_mut() = Some(weak));
    }
    window.focus(&input_focus, cx);
    editor.update(cx, |_, cx| cx.notify());
}

fn render_lang_menu(
    state: &Entity<CodeCardState>,
    editor: &Entity<Editor>,
    field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    items: &[usize],
    active: isize,
    menu_scroll: &ScrollHandle,
    viewport: gpui::Size<Pixels>,
    cx: &App,
) -> Option<AnyElement> {
    if items.is_empty() {
        #[cfg(feature = "shot")]
        SHOT_MENU.with(|m| {
            *m.borrow_mut() = Some(LangMenuSnapshot {
                count: 0,
                active,
                items: Vec::new(),
                row_bounds: Vec::new(),
            });
        });
        return None;
    }
    let anchor_pos = place_lang_menu(field_bounds.get(), viewport);
    let p = crate::theme::palette();
    let theme = crate::theme::current();
    let ui = ui_font(cx);
    let mono = mono_font(cx);

    #[cfg(feature = "shot")]
    let row_bounds_vec = Rc::new(RefCell::new(vec![Bounds::default(); items.len()]));
    #[cfg(feature = "shot")]
    {
        let names: Vec<String> = items.iter().map(|&i| LANGUAGES[i].name.to_string()).collect();
        SHOT_MENU.with(|m| {
            *m.borrow_mut() = Some(LangMenuSnapshot {
                count: items.len(),
                active,
                items: names,
                row_bounds: Vec::new(),
            });
        });
    }

    let mut list = div()
        .id("code-language-menu-list")
        .w_full()
        .max_h(px(MENU_MAX_HEIGHT - 8.0))
        .overflow_y_scroll()
        .track_scroll(menu_scroll)
        .flex()
        .flex_col();

    for (row_ix, &entry_ix) in items.iter().enumerate() {
        let entry = &LANGUAGES[entry_ix];
        let is_active = active == row_ix as isize;
        let mut names_list = Vec::with_capacity(4);
        names_list.push(entry.name);
        for &a in entry.aliases {
            if names_list.len() >= 4 {
                break;
            }
            names_list.push(a);
        }
        let names_str = names_list.join(", ");
        let st_pick = state.clone();
        let ed_pick = editor.clone();
        let row = div()
            .id(("code-lang-row", row_ix))
            .relative()
            .w_full()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .when(is_active, |d| d.bg(p.accent_soft))
            .when(!is_active, |d| d.hover(move |s| s.bg(p.hover)))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                st_pick.update(cx, |st, cx| {
                    if let Some(picker) = st.picker.as_ref() {
                        picker.input.update(cx, |inp, cx| {
                            let next = apply_pick(&inp.text, entry);
                            inp.set_text(&next, cx);
                        });
                    }
                });
                close_picker(&st_pick, &ed_pick, true, true, window, cx);
            })
            .child(
                div()
                    .font(ui.clone())
                    .text_size(px(crate::shell_style::ui_scale().sm.size))
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .child(entry.title),
            )
            .child(
                div()
                    .font(mono.clone())
                    .text_size(px(crate::shell_style::ui_scale().xs.size))
                    .text_color(p.muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(names_str),
            );
        #[cfg(feature = "shot")]
        let row = {
            let rb = row_bounds_vec.clone();
            let count = items.len();
            row.child(
                canvas(
                    |_, _, _| (),
                    move |b, _, _, _| {
                        let mut vec = rb.borrow_mut();
                        if row_ix < vec.len() {
                            vec[row_ix] = b;
                            if row_ix + 1 == count {
                                let snapshot = vec.clone();
                                SHOT_MENU.with(|m| {
                                    if let Some(menu) = m.borrow_mut().as_mut() {
                                        menu.row_bounds = snapshot;
                                    }
                                });
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
        };
        list = list.child(row);
    }

    let st_out = state.clone();
    let ed_out = editor.clone();
    let fb_out = field_bounds;
    let panel = elevation::apply_depth(
        div()
            .id("code-language-menu")
            .occlude()
            .w(px(MENU_WIDTH))
            .p(px(4.0))
            .rounded(px(6.0))
            .bg(p.paper)
            .font(ui)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(move |ev: &MouseDownEvent, window, cx| {
                if fb_out.get().is_none_or(|rect| !rect.contains(&ev.position)) {
                    close_picker(&st_out, &ed_out, true, false, window, cx);
                }
            })
            .child(
                list.child(crate::smooth_scroll::wheel_for_handle(
                    "code-lang-menu-smooth",
                    menu_scroll.clone(),
                    None,
                )),
            ),
        elevation::Elevation::L2,
        theme,
    );

    Some(mount_in_window(anchor_pos, elevation::z::FLOAT_CARD, panel))
}

/// A code card's text that no selection takes, wrapped or not.
pub(crate) type CodeText = Box<dyn FnOnce(bool) -> AnyElement>;

#[derive(IntoElement)]
pub(crate) struct CodeCard {
    pub editor: Option<Entity<Editor>>,
    pub peek: Option<gpui::WeakEntity<crate::linkpreview::NotePeek>>,
    pub path: TextPath,
    pub editable: bool,
    pub paint_rev: u64,
    /// The info string (`CodeBlock::params`).
    pub params: String,
    pub flat: Rc<Flat>,
    pub highlights: Rc<Vec<CodeSpan>>,
    pub style: TextStyle,
    /// Where no selection takes the text; otherwise the editor's text block shows it.
    pub read_text: Option<CodeText>,
}

impl RenderOnce for CodeCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            editor,
            peek,
            path,
            editable,
            paint_rev,
            params,
            flat,
            highlights,
            style,
            read_text,
        } = self;

        let ed_id = editor.as_ref().map(Entity::entity_id);
        let peek_id = peek.as_ref().map(|p| p.entity_id());
        let state_id: ElementId = format!("code-card:{ed_id:?}:{peek_id:?}:{path:?}").into();
        let state = window.use_keyed_state(state_id.clone(), cx, |_, _| CodeCardState::default());
        let copy_state = window.use_keyed_state((state_id.clone(), "copy-state"), cx, |_, _| CopyFeedbackState::default());

        // If Read mode (or editable became false), close any open language picker.
        if !editable && state.read(cx).picker.is_some() {
            state.update(cx, |st, _| {
                st.picker = None;
            });
            #[cfg(feature = "shot")]
            SHOT_MENU.with(|m| *m.borrow_mut() = None);
        }

        let (state_wrap, state_collapsed, hscroll, picker_open, diff_bg_cache) = {
            let st = state.read(cx);
            (st.wrap, st.collapsed, st.hscroll.clone(), st.picker.is_some(), st.diff_bg.clone())
        };
        let code_open = match &editor {
            Some(ed) => ed.read(cx).is_code_open(&path),
            None => match peek.as_ref().and_then(gpui::WeakEntity::upgrade) {
                Some(pk) => pk.read(cx).is_code_open(&path),
                None => !state_collapsed,
            },
        };
        let wrap = match &editor {
            Some(ed) => ed.read(cx).is_code_wrapped(&path),
            None => match peek.as_ref().and_then(gpui::WeakEntity::upgrade) {
                Some(pk) => pk.read(cx).is_code_wrapped(&path),
                None => state_wrap,
            },
        };
        let copied = copy_state.read(cx).copied;
        let lang_label = display_lang_label(&params);
        let is_mermaid = crate::diagram::is_mermaid_info(&params);
        let is_diff = crate::highlight::canonical_lang(params_lang(&params)) == Some("Diff")
            && !flat.text.is_empty()
            && flat.text.len() <= 100_000;
        let fold_key = crate::motion::FoldKey::Code(path.clone());
        let raw_fold_frame = ed_id.and_then(|eid| crate::motion::fold_state(eid, &fold_key));
        let ResolvedCodeLook { look, fold_lines, is_collapsed, fold_frame } = resolve_code_look(
            editable,
            &params,
            &flat.text,
            code_open,
            wrap,
            raw_fold_frame,
            f32::from(style.size),
            None,
            style.page_scale,
            None,
        );
        if let Some(eid) = ed_id
            && raw_fold_frame.is_some()
            && fold_frame.is_none()
        {
            crate::motion::fold_cancel(eid, &fold_key);
        }
        let fold_anim = ed_id.zip(fold_frame);
        let effective_wrap = look.wrap;
        let m = toolbar_metrics(style.page_scale);
        let p = crate::theme::palette();

        // Left slot: static label, editable clickable label, or active input + menu.
        let mut menu_overlay: Option<AnyElement> = None;
        #[cfg(feature = "shot")]
        let lang_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));

        let left_slot: AnyElement = if editable && picker_open {
            let st = state.read(cx);
            let picker = st.picker.as_ref().unwrap();
            let input_el = picker.input.clone();
            let fb = picker.field_bounds.clone();
            let fb_canvas = fb.clone();
            if let Some(ed) = &editor {
                menu_overlay = render_lang_menu(
                    &state,
                    ed,
                    fb,
                    &picker.items,
                    picker.active,
                    &picker.menu_scroll,
                    window.viewport_size(),
                    cx,
                );
            }
            let field_box = SearchField::new((state_id.clone(), "lang-field"), input_el, true)
                .code_toolbar()
                .render(cx)
                .w(px(FIELD_WIDTH))
                .max_w_full()
                .ml(px(-5.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    canvas(
                        move |b, _, _| fb_canvas.set(Some(b)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                );
            #[cfg(feature = "shot")]
            let field_box = {
                let lb = lang_bounds_cell.clone();
                field_box.child(
                    canvas(move |b, _, _| lb.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            };
            field_box.into_any_element()
        } else if editable && let Some(ed) = editor.clone() {
            let st_open = state.clone();
            let p_open = path.clone();
            let params_open = params.clone();
            let btn = div()
                .id((state_id.clone(), "lang"))
                .relative()
                .max_w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .rounded(px(4.0))
                .px(px(4.0))
                .py(px(1.0))
                .ml(px(-4.0))
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_lang_hover_fg))
                .active(move |s| s.bg(p.code_toolbar_press_bg))
                .tooltip(Tooltip::text(t("点击修改代码语言")))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    open_picker(&st_open, &ed, p_open.clone(), params_open.clone(), window, cx);
                })
                .child(lang_label.clone());
            #[cfg(feature = "shot")]
            let btn = {
                let lb = lang_bounds_cell.clone();
                btn.child(
                    canvas(move |b, _, _| lb.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            };
            btn.into_any_element()
        } else {
            let lbl = div()
                .id((state_id.clone(), "lang"))
                .relative()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(lang_label.clone());
            #[cfg(feature = "shot")]
            let lbl = {
                let lb = lang_bounds_cell.clone();
                lbl.child(
                    canvas(move |b, _, _| lb.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            };
            lbl.into_any_element()
        };

        // Right actions: `换行` (unless mermaid) + `展开/收起` (Read-mode long blocks) + `复制`.
        #[cfg(feature = "shot")]
        let wrap_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let fold_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let copy_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));

        let mut actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m.btn_gap));

        if !is_mermaid {
            let st_wrap = state.clone();
            let ed_wrap = editor.clone();
            let peek_wrap = peek.clone();
            let path_wrap = path.clone();
            let block_ix = path.block;
            let wrap_label = t("换行");
            #[cfg(feature = "shot")]
            crate::script::i18n::record_chrome("code:wrap", wrap_label);
            let wrap_btn = div()
                .id((state_id.clone(), "wrap"))
                .relative()
                .min_h(px(m.btn_min_h))
                .px(px(m.btn_pad_x))
                .py(px(m.btn_pad_y))
                .rounded(px(m.btn_radius))
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::PointingHand)
                .tooltip(Tooltip::text(t("自动换行")))
                .when(wrap, |d| {
                    d.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_active_fg)
                })
                .when(!wrap, |d| {
                    d.hover(move |s| s.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_active_fg))
                })
                .active(move |s| s.bg(p.code_toolbar_press_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    st_wrap.update(cx, |st, _| {
                        st.wrap = !wrap;
                        if st.wrap {
                            st.hscroll.set_offset(point(px(0.0), px(0.0)));
                        }
                    });
                    if let Some(ed) = &ed_wrap {
                        let key = crate::motion::FoldKey::Code(path_wrap.clone());
                        ed.update(cx, |e, cx| {
                            e.set_code_wrapped(&path_wrap, !wrap);
                            crate::motion::fold_cancel(cx.entity_id(), &key);
                            crate::motion::fold_clear_open_height(cx.entity_id(), &key);
                            e.note_height_row(block_ix, true);
                            cx.notify();
                        });
                    } else if let Some(pk) = peek_wrap.as_ref().and_then(gpui::WeakEntity::upgrade) {
                        pk.update(cx, |p, cx| {
                            p.set_code_wrapped(&path_wrap, !wrap, cx);
                        });
                    } else {
                        window.refresh();
                    }
                })
                .whitespace_nowrap()
                .child(wrap_label);
            #[cfg(feature = "shot")]
            let wrap_btn = {
                let wb = wrap_bounds_cell.clone();
                wrap_btn.child(
                    canvas(move |b, _, _| wb.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            };
            actions = actions.child(wrap_btn);
        }

        if let Some(lines) = fold_lines {
            let st_fold = state.clone();
            let ed_fold = editor.clone();
            let peek_fold = peek.clone();
            let path_fold = path.clone();
            let block_ix = path.block;
            let fold_label = if is_collapsed {
                t_plural(lines, "展开 · {n} 行", "Expand · {n} line", "Expand · {n} lines")
            } else {
                t("收起").to_string()
            };
            let fold_tip = if is_collapsed {
                t("展开完整代码")
            } else {
                t("收起长代码")
            };
            let fold_btn = div()
                .id((state_id.clone(), "fold"))
                .relative()
                .min_h(px(m.btn_min_h))
                .px(px(m.btn_pad_x))
                .py(px(m.btn_pad_y))
                .rounded(px(m.btn_radius))
                .flex()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::PointingHand)
                .tooltip(Tooltip::text(fold_tip))
                .hover(move |s| s.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_active_fg))
                .active(move |s| s.bg(p.code_toolbar_press_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    if let Some(ed) = &ed_fold {
                        let fold_path = path_fold.clone();
                        ed.update(cx, |e, cx| {
                            let target_expanded = !e.is_code_open(&fold_path);
                            e.set_code_open(&fold_path, target_expanded);
                            let owner = cx.entity_id();
                            let viewport_h = e
                                .viewport_h
                                .max(f32::from(e.list.viewport_bounds().size.height))
                                .max(crate::motion::FOLD_SHORT_PX);
                            let max_fold_h = folded_code_h(f32::from(e.style.size));
                            crate::motion::fold_set_anchor(owner, block_ix);
                            crate::motion::fold_start(
                                owner,
                                e.doc_rev(),
                                e.modes.mode as u8,
                                crate::motion::FoldKey::Code(fold_path),
                                target_expanded,
                                block_ix,
                                block_ix..block_ix + 1,
                                max_fold_h,
                                None,
                                viewport_h,
                                crate::motion::enabled(cx),
                            );
                            e.note_height_row(block_ix, false);
                            cx.notify();
                        });
                    } else if let Some(pk) = peek_fold.as_ref().and_then(gpui::WeakEntity::upgrade) {
                        pk.update(cx, |p, cx| {
                            p.toggle_code_open(&path_fold, cx);
                        });
                    } else {
                        st_fold.update(cx, |st, _| st.collapsed = !st.collapsed);
                        window.refresh();
                    }
                })
                .whitespace_nowrap()
                .child(fold_label);
            #[cfg(feature = "shot")]
            let fold_btn = {
                let fb = fold_bounds_cell.clone();
                fold_btn.child(
                    canvas(move |b, _, _| fb.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
            };
            actions = actions.child(fold_btn);
        }

        let copy_flat = Rc::clone(&flat);
        let copy_btn = build_copy_button(
            (state_id.clone(), "copy"),
            copied,
            m,
            move |cx| crate::editor::copy_text_or_test(&copy_flat.text, cx),
            copy_state,
            editor.clone(),
            #[cfg(feature = "shot")]
            copy_bounds_cell.clone(),
        );
        actions = actions.child(copy_btn);

        let toolbar = build_toolbar_bar(m, left_slot, actions.into_any_element(), cx);

        // Body: wrapped vs horizontal scroll, with Read-mode long-block fold.
        let max_fold_h = folded_code_h(f32::from(style.size));
        let fold_fade_h = f32::from(style.size) * CODE_SIZE * FOLD_FADE_EM;
        let hscroll_key = format!("code:{ed_id:?}:{path:?}");
        let code_style = crate::codeedit::readonly_code_style(&style);
        let scroll_box = editor.as_ref().filter(|_| !effective_wrap).map(|ed| {
            (ed.read(cx).table_hits.clone(), path.clone(), hscroll.clone())
        });
        // The editor whose carets and selections go into this text.
        let selects = editor.clone().filter(|_| read_text.is_none());
        let text = match &selects {
            Some(ed) => Some(
                TextBlock::new(ed.clone(), path.clone(), code_style.clone())
                    .with_flat(Rc::clone(&flat))
                    .as_code(highlights.clone())
                    .no_wrap(!effective_wrap)
                    .into_any_element(),
            ),
            None => read_text.map(|text| text(effective_wrap)),
        };
        let mut inner = code_padding(div().relative(), &style)
            .map(|d| if effective_wrap { d.w_full() } else { d.flex().flex_row().min_w_full().flex_none() });
        if is_diff {
            inner = inner.child(diff_bg_canvas(
                diff_bg_cache,
                flat,
                highlights,
                code_style,
                effective_wrap,
                m.pre_pad_x,
                m.pre_pad_t,
            ));
        }
        inner = inner.children(text);
        if let Some(ed) = selects.clone() {
            let path = path.clone();
            inner = inner.on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                ed.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.click_code_padding(&path, ev, window, cx);
                    }
                });
            });
        }
        let inner = inner.into_any_element();
        let body = match (effective_wrap, fold_anim) {
            (true, Some((eid, frame))) => fold_wrapped_body_anim(eid, fold_key.clone(), frame, inner),
            (true, None) => fold_wrapped_body(inner, is_collapsed, max_fold_h, fold_fade_h, p.code_paper),
            (false, Some((eid, frame))) => fold_unwrapped_body_anim(
                eid,
                fold_key.clone(),
                frame,
                state_id.clone(),
                inner,
                hscroll,
                hscroll_key.clone(),
                p.code_ink,
                m.hscroll,
            ),
            (false, None) => fold_unwrapped_body(
                state_id.clone(),
                inner,
                hscroll,
                hscroll_key.clone(),
                is_collapsed,
                max_fold_h,
                fold_fade_h,
                p.code_paper,
                p.code_ink,
                m.hscroll,
            ),
        };
        let body_el = if let Some(ed) = &editor {
            // Where the body shows, for a right click in its padding, for drags
            // beside an unwrapped line and below the cut-off of a folded one.
            let folded = fold_anim.is_some() || is_collapsed;
            let (clips, path) = (ed.read(cx).code_clips_sink(), path.clone());
            div()
                .relative()
                .w_full()
                .child(body)
                .child(crate::mathedit::bounds_recorder(move |b| {
                    let clip = match (effective_wrap, folded) {
                        (false, _) => CodeClip::Scroll(b),
                        (true, true) => CodeClip::Folded(b),
                        (true, false) => CodeClip::Body(b),
                    };
                    clips.borrow_mut().insert(path.clone(), (paint_rev, clip));
                }))
                .into_any_element()
        } else {
            body
        };
        let body_el = if fold_anim.is_none()
            && !is_collapsed
            && fold_lines.is_some()
            && let Some(eid) = ed_id
        {
            div()
                .relative()
                .w_full()
                .child(body_el)
                .child(
                    canvas(
                        move |b, _, _| {
                            crate::motion::fold_record_open_height(
                                eid,
                                paint_rev,
                                fold_key.clone(),
                                f32::from(b.size.height),
                            );
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        } else {
            body_el
        };

        #[cfg(feature = "shot")]
        let body_height_cell: Rc<Cell<f32>> = Rc::new(Cell::new(0.0));
        #[cfg(feature = "shot")]
        let body_el = {
            let bh = body_height_cell.clone();
            div()
                .relative()
                .w_full()
                .child(body_el)
                .child(
                    canvas(
                        move |b, _, _| bh.set(f32::from(b.size.height)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        };

        #[cfg(feature = "shot")]
        let record_shot = {
            let path_shot = path;
            let lang_shot = lang_label;
            let params_shot = params;
            let key_shot = hscroll_key;
            let lb = lang_bounds_cell;
            let wb = wrap_bounds_cell;
            let fb_s = fold_bounds_cell;
            let cb_b = copy_bounds_cell;
            let bh_s = body_height_cell;
            let foldable = fold_lines.is_some();
            canvas(
                |_, _, _| (),
                move |_, _, _, _| {
                    SHOT_TOOLBARS.with(|m| {
                        m.borrow_mut().insert(
                            (ed_id, path_shot.clone()),
                            CodeToolbarSnapshot {
                                lang: lang_shot.clone(),
                                params: params_shot.clone(),
                                wrap: effective_wrap,
                                copied,
                                picker_open,
                                hscroll_key: key_shot.clone(),
                                copy_bounds: cb_b.get(),
                                wrap_bounds: wb.get(),
                                lang_bounds: lb.get(),
                                foldable,
                                collapsed: is_collapsed,
                                fold_lines,
                                fold_bounds: fb_s.get(),
                                body_height: bh_s.get(),
                            },
                        );
                    });
                },
            )
            .absolute()
            .size_0()
        };

        let mut card = div()
            .w_full()
            .rounded(px(m.card_radius))
            .border_1()
            .border_color(p.code_border)
            .bg(p.code_paper)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(body_el);

        // The row clears its old geometry at the start of prepaint, after render.
        if let Some((hits, path, handle)) = scroll_box {
            card = card.on_children_prepainted(move |_, _, _| {
                let painted_x = handle.offset().x;
                hits.register_scroll_box(path.clone(), ScrollBox {
                    handle: handle.clone(),
                    inner_w: None,
                    view: None,
                    painted_x,
                });
            });
        }

        #[cfg(feature = "shot")]
        {
            card = card.child(record_shot);
        }

        if let Some(menu) = menu_overlay {
            card = card.child(menu);
        }

        card.into_any_element()
    }
}

fn fold_fade_overlay(fade_h: f32, code_paper: Hsla) -> gpui::Div {
    let fade = linear_gradient(
        180.0,
        linear_color_stop(code_paper.opacity(0.0), 0.0),
        linear_color_stop(code_paper, 1.0),
    );
    div().absolute().left_0().right_0().bottom_0().h(px(fade_h)).bg(fade)
}

fn fold_wrapped_body_anim(
    owner: gpui::EntityId,
    key: crate::motion::FoldKey,
    frame: crate::motion::FoldFrame,
    body: AnyElement,
) -> AnyElement {
    crate::motion::FoldClip::new_opaque(owner, key, frame, body).into_any_element()
}

fn fold_unwrapped_body_anim(
    owner: gpui::EntityId,
    key: crate::motion::FoldKey,
    frame: crate::motion::FoldFrame,
    state_id: ElementId,
    inner: AnyElement,
    hscroll: ScrollHandle,
    hscroll_key: String,
    code_ink: Hsla,
    bar: BarSizes,
) -> AnyElement {
    let scroll_el = div()
        .id((state_id.clone(), "scroll"))
        .w_full()
        .flex()
        .flex_row()
        .overflow_hidden()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&hscroll)
        .child(inner)
        .into_any_element();
    let clip = crate::motion::FoldClip::new_opaque(owner, key, frame, scroll_el);
    div()
        .relative()
        .w_full()
        .child(clip)
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(bar.lane))
                .child(HScrollbar {
                    id: (state_id, "hscroll").into(),
                    handle: hscroll,
                    ink: code_ink,
                    sizes: bar,
                    content_w_hint: None,
                    shot_key: Some(hscroll_key),
                }),
        )
        .into_any_element()
}

fn fold_wrapped_body(
    body: AnyElement,
    is_collapsed: bool,
    max_fold_h: f32,
    fold_fade_h: f32,
    code_paper: Hsla,
) -> AnyElement {
    if !is_collapsed {
        return body;
    }
    div()
        .relative()
        .w_full()
        .max_h(px(max_fold_h))
        .overflow_hidden()
        .child(body)
        .child(fold_fade_overlay(fold_fade_h, code_paper))
        .into_any_element()
}

fn fold_unwrapped_body(
    state_id: ElementId,
    inner: AnyElement,
    hscroll: ScrollHandle,
    hscroll_key: String,
    is_collapsed: bool,
    max_fold_h: f32,
    fold_fade_h: f32,
    code_paper: Hsla,
    code_ink: Hsla,
    bar: BarSizes,
) -> AnyElement {
    div()
        .relative()
        .w_full()
        .child(
            div()
                .id((state_id.clone(), "scroll"))
                .w_full()
                .flex()
                .flex_row()
                .overflow_hidden()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .when(is_collapsed, |d| d.max_h(px(max_fold_h)))
                .track_scroll(&hscroll)
                .child(inner),
        )
        .when(is_collapsed, |d| d.child(fold_fade_overlay(fold_fade_h, code_paper)))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(bar.lane))
                .child(HScrollbar {
                    id: (state_id, "hscroll").into(),
                    handle: hscroll,
                    ink: code_ink,
                    sizes: bar,
                    content_w_hint: None,
                    shot_key: Some(hscroll_key),
                }),
        )
        .into_any_element()
}

fn refresh_card(editor: &Option<Entity<Editor>>, window: &mut Window, cx: &mut App) {
    if let Some(ed) = editor {
        ed.update(cx, |_, cx| cx.notify());
    } else {
        window.refresh();
    }
}

fn build_copy_button(
    btn_id: impl Into<ElementId>,
    copied: bool,
    m: ToolbarMetrics,
    copy: impl Fn(&mut App) + 'static,
    copy_state: Entity<CopyFeedbackState>,
    editor: Option<Entity<Editor>>,
    #[cfg(feature = "shot")] bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> AnyElement {
    let p = crate::theme::palette();
    let copy_fg = if copied {
        p.code_toolbar_copied_fg
    } else {
        p.code_toolbar_fg
    };
    let copy_icon = if copied { Icon::Check } else { Icon::Copy };
    let copy_label = if copied { t("已复制") } else { t("复制") };
    #[cfg(feature = "shot")]
    crate::script::i18n::record_chrome("code:copy", copy_label);
    let copy_tip = if copied { t("已复制代码") } else { t("复制代码") };

    let copy_btn = div()
        .id(btn_id)
        .relative()
        .min_h(px(m.btn_min_h))
        .px(px(m.btn_pad_x))
        .py(px(m.btn_pad_y))
        .rounded(px(m.btn_radius))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(m.icon_gap))
        .text_color(copy_fg)
        .tooltip(Tooltip::text(copy_tip))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!copied, |d| {
            d.cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_active_fg))
                .active(move |s| s.bg(p.code_toolbar_press_bg))
                .on_click(move |_, window, cx| {
                    copy(cx);
                    let copy_gen = copy_state.update(cx, |st, _| {
                        st.copied = true;
                        st.copy_gen = st.copy_gen.wrapping_add(1);
                        st.copy_gen
                    });
                    refresh_card(&editor, window, cx);
                    let st_reset = copy_state.clone();
                    let ed_reset = editor.clone();
                    window
                        .spawn(cx, async move |cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(COPY_RESET_MS))
                                .await;
                            let _ = cx.update(|window, cx| {
                                let changed = st_reset.update(cx, |st, _| {
                                    if st.copy_gen == copy_gen && st.copied {
                                        st.copied = false;
                                        true
                                    } else {
                                        false
                                    }
                                });
                                if changed {
                                    refresh_card(&ed_reset, window, cx);
                                }
                            });
                        })
                        .detach();
                })
        })
        .child(icon(copy_icon, m.icon, copy_fg))
        .whitespace_nowrap()
        .child(copy_label);
    #[cfg(feature = "shot")]
    let copy_btn = {
        let cb_bounds = bounds_cell;
        copy_btn.child(
            canvas(move |b, _, _| cb_bounds.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0(),
        )
    };
    copy_btn.into_any_element()
}

fn build_toolbar_bar(m: ToolbarMetrics, left_slot: AnyElement, actions: AnyElement, cx: &App) -> AnyElement {
    let p = crate::theme::palette();
    div()
        .relative()
        .w_full()
        .min_h(px(m.min_h))
        .pt(px(m.pad_t))
        .pr(px(m.pad_r))
        .pb(px(m.pad_b))
        .pl(px(m.pad_l))
        .bg(p.code_toolbar_bg)
        .border_b_1()
        .border_color(p.code_toolbar_line)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(m.gap))
        .font(ui_font(cx))
        .text_size(px(m.text))
        .line_height(relative(m.line_h))
        .text_color(p.code_toolbar_fg)
        .child(div().min_w_0().flex_1().child(left_slot))
        .child(actions)
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("code-toolbar"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .into_any_element()
}

actions!(diagram_toolbar, [DiagramZoomTab, DiagramZoomShiftTab]);

struct DiagramToolbarKeysBound;
impl gpui::Global for DiagramToolbarKeysBound {}

pub(crate) fn ensure_zoom_keys_bound(cx: &mut App) {
    if cx.has_global::<DiagramToolbarKeysBound>() {
        return;
    }
    cx.set_global(DiagramToolbarKeysBound);
    let ctx = Some("DiagramToolbar");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", DiagramZoomTab, ctx),
        KeyBinding::new("shift-tab", DiagramZoomShiftTab, ctx),
    ]);
}

pub(crate) struct DiagramZoomControls {
    pub label: String,
    pub is_fit: bool,
    pub can_zoom_out: bool,
    pub can_zoom_in: bool,
    pub on_zoom_out: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_reset: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_zoom_in: Rc<dyn Fn(&mut Window, &mut App)>,
}

fn build_diagram_zoom_button(
    btn_id: impl Into<ElementId>,
    focus: FocusHandle,
    m: ToolbarMetrics,
    enabled: bool,
    highlighted: bool,
    tip: &'static str,
    content: AnyElement,
    min_w: Option<f32>,
    tabular: bool,
    on_press: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &Window,
    #[cfg(feature = "shot")] bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> AnyElement {
    let p = crate::theme::palette();
    let fg = if highlighted {
        p.code_toolbar_active_fg
    } else {
        p.code_toolbar_fg
    };
    let focused_vis = enabled && focus.is_focused(window) && window.last_input_was_keyboard();
    let fh = focus.tab_stop(enabled).tab_index(0);
    let btn = div()
        .id(btn_id)
        .relative()
        .track_focus(&fh)
        .min_h(px(m.btn_min_h))
        .when_some(min_w, |d, w| d.min_w(px(w)))
        .px(px(m.btn_pad_x))
        .py(px(m.btn_pad_y))
        .rounded(px(crate::shell_style::radius::SM))
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .when(tabular, |d| d.font_features(crate::shell_style::tabular_nums()))
        .tooltip(Tooltip::text(tip))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            let press_click = on_press.clone();
            let press_key = on_press;
            d.cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(p.code_toolbar_hover_bg).text_color(p.code_toolbar_active_fg))
                .active(move |s| s.bg(p.code_toolbar_press_bg))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    press_click(window, cx);
                })
                .on_key_down(move |ev: &gpui::KeyDownEvent, window, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        press_key(window, cx);
                    }
                })
        })
        .when(focused_vis, |d| {
            d.child(
                crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button),
            )
        })
        .child(content);
    #[cfg(feature = "shot")]
    let btn = btn.child(
        canvas(move |b, _, _| bounds_cell.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .inset_0(),
    );
    btn.into_any_element()
}

#[derive(IntoElement)]
struct DiagramCodeCard {
    id: ElementId,
    editor: Option<Entity<Editor>>,
    #[cfg(feature = "shot")]
    path: Option<TextPath>,
    lang: String,
    copy_source: Option<String>,
    zoom: Option<DiagramZoomControls>,
    metrics: ToolbarMetrics,
    body: AnyElement,
}

impl RenderOnce for DiagramCodeCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = crate::theme::palette();
        let m = self.metrics;
        let copy_state = window.use_keyed_state((self.id.clone(), "copy-state"), cx, |_, _| {
            CopyFeedbackState::default()
        });
        let copied = copy_state.read(cx).copied;

        let left_slot = div()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(self.lang)
            .into_any_element();

        #[cfg(feature = "shot")]
        let copy_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let zoom_out_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let zoom_reset_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let zoom_in_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        #[cfg(feature = "shot")]
        let mut snap_zoom_label = String::new();
        #[cfg(feature = "shot")]
        let mut snap_can_out = false;
        #[cfg(feature = "shot")]
        let mut snap_can_in = false;
        #[cfg(feature = "shot")]
        let mut snap_out_focused = false;
        #[cfg(feature = "shot")]
        let mut snap_reset_focused = false;
        #[cfg(feature = "shot")]
        let mut snap_in_focused = false;

        let mut actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m.btn_gap));

        if let Some(z) = self.zoom {
            ensure_zoom_keys_bound(cx);
            let zoom_focus = window.use_keyed_state((self.id.clone(), "zoom-focus"), cx, |_, cx| {
                [cx.focus_handle(), cx.focus_handle(), cx.focus_handle()]
            });
            let [fh_out, fh_reset, fh_in] = zoom_focus.read(cx).clone();
            #[cfg(feature = "shot")]
            {
                snap_zoom_label = z.label.clone();
                snap_can_out = z.can_zoom_out;
                snap_can_in = z.can_zoom_in;
                snap_out_focused = fh_out.is_focused(window);
                snap_reset_focused = fh_reset.is_focused(window);
                snap_in_focused = fh_in.is_focused(window);
            }
            let zoom_group = div()
                .key_context("DiagramToolbar")
                .on_action(|_: &DiagramZoomTab, window, cx| {
                    window.focus_next(cx);
                })
                .on_action(|_: &DiagramZoomShiftTab, window, cx| {
                    window.focus_prev(cx);
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .child(build_diagram_zoom_button(
                    (self.id.clone(), "zoom-out"),
                    fh_out,
                    m,
                    z.can_zoom_out,
                    false,
                    t("缩小图表"),
                    icon(Icon::Minus, crate::icons::COMPACT_GLYPH, p.code_toolbar_fg).into_any_element(),
                    Some(24.0),
                    false,
                    z.on_zoom_out,
                    window,
                    #[cfg(feature = "shot")]
                    zoom_out_bounds.clone(),
                ))
                .child(build_diagram_zoom_button(
                    (self.id.clone(), "zoom-reset"),
                    fh_reset,
                    m,
                    true,
                    !z.is_fit,
                    t("重置图表缩放以适应宽度"),
                    div().child(z.label).into_any_element(),
                    Some(44.0),
                    true,
                    z.on_reset,
                    window,
                    #[cfg(feature = "shot")]
                    zoom_reset_bounds.clone(),
                ))
                .child(build_diagram_zoom_button(
                    (self.id.clone(), "zoom-in"),
                    fh_in,
                    m,
                    z.can_zoom_in,
                    false,
                    t("放大图表"),
                    icon(Icon::Plus, crate::icons::COMPACT_GLYPH, p.code_toolbar_fg).into_any_element(),
                    Some(24.0),
                    false,
                    z.on_zoom_in,
                    window,
                    #[cfg(feature = "shot")]
                    zoom_in_bounds.clone(),
                ));
            actions = actions.child(zoom_group);
        }

        if let Some(copy_text) = self.copy_source {
            actions = actions.child(build_copy_button(
                (self.id.clone(), "copy"),
                copied,
                m,
                move |cx| crate::editor::copy_text_or_test(&copy_text, cx),
                copy_state,
                self.editor.clone(),
                #[cfg(feature = "shot")]
                copy_bounds_cell.clone(),
            ));
        }

        let toolbar = build_toolbar_bar(m, left_slot, actions.into_any_element(), cx);

        let card = div()
            .w_full()
            .rounded(px(m.card_radius))
            .border_1()
            .border_color(p.code_border)
            .bg(p.code_paper)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(self.body);

        #[cfg(feature = "shot")]
        let card = if let Some(path) = self.path {
            let ed_id = self.editor.as_ref().map(Entity::entity_id);
            let cb_b = copy_bounds_cell;
            let zob = zoom_out_bounds;
            let zrb = zoom_reset_bounds;
            let zib = zoom_in_bounds;
            card.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, _, _| {
                        SHOT_DIAGRAM_COPY.with(|map| {
                            map.borrow_mut().insert(
                                (ed_id, path.clone()),
                                DiagramCopySnapshot {
                                    copied,
                                    copy_bounds: cb_b.get(),
                                    zoom_label: snap_zoom_label.clone(),
                                    can_zoom_out: snap_can_out,
                                    can_zoom_in: snap_can_in,
                                    zoom_out_bounds: zob.get(),
                                    zoom_reset_bounds: zrb.get(),
                                    zoom_in_bounds: zib.get(),
                                    zoom_out_focused: snap_out_focused,
                                    zoom_reset_focused: snap_reset_focused,
                                    zoom_in_focused: snap_in_focused,
                                },
                            );
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
        } else {
            card
        };

        card
    }
}

/// Code card used for Mermaid diagrams in `diagram_view.rs`, including the `复制` control.
pub(crate) fn render_code_card(
    id: ElementId,
    editor: Option<Entity<Editor>>,
    #[cfg(feature = "shot")] path: Option<TextPath>,
    lang: Option<&str>,
    copy_source: Option<String>,
    zoom: Option<DiagramZoomControls>,
    body: AnyElement,
    style: &TextStyle,
) -> AnyElement {
    DiagramCodeCard {
        id,
        editor,
        #[cfg(feature = "shot")]
        path,
        lang: lang.unwrap_or("text").to_string(),
        copy_source,
        zoom,
        metrics: toolbar_metrics(style.page_scale),
        body,
    }
    .into_any_element()
}

pub(crate) fn diagram_hscroll_frame(
    scroll_id: ElementId,
    hscroll: ScrollHandle,
    hscroll_key: String,
    drawn_w: f32,
    ink: Hsla,
    page_scale: f32,
    child: AnyElement,
) -> AnyElement {
    let bar = bar_sizes(page_scale);
    div()
        .relative()
        .w_full()
        .min_w_0()
        .child(
            div()
                .id(scroll_id.clone())
                .w_full()
                .flex()
                .flex_row()
                .overflow_hidden()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .pb(px(bar.lane))
                .track_scroll(&hscroll)
                .child(child),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(bar.lane))
                .child(HScrollbar {
                    id: (scroll_id, "hscroll").into(),
                    handle: hscroll,
                    ink,
                    sizes: bar,
                    content_w_hint: Some(px(drawn_w)),
                    shot_key: Some(hscroll_key),
                }),
        )
        .into_any_element()
}

#[cfg(feature = "shot")]
fn click_window_pt(any: gpui::AnyWindowHandle, pos: gpui::Point<Pixels>, cx: &mut App) -> Result<(), String> {
    let modifiers = gpui::Modifiers::default();
    let button = MouseButton::Left;
    any.update(cx, |_, window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(MouseDownEvent { button, position: pos, modifiers, click_count: 1, first_mouse: false }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent { button, position: pos, modifiers, click_count: 1 }),
            cx,
        );
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(feature = "shot")]
fn nth_diagram_path(ed: &Editor, arg: &str) -> Result<TextPath, String> {
    let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
    ed.diagram_paths().get(n.wrapping_sub(1)).cloned().ok_or_else(|| format!("no diagram {n}"))
}

#[cfg(feature = "shot")]
pub(crate) fn try_diagram_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: gpui::AnyWindowHandle = (*handle).into();
    match cmd {
        "diagram-zoom-state" => Some((|| {
            let ent = handle.entity(cx)?;
            let ed = ent.read(cx);
            let path = nth_diagram_path(ed, arg)?;
            let snap = shot_diagram_copy(Some(ent.entity_id()), &path)
                .ok_or_else(|| "diagram toolbar not painted".to_string())?;
            let explicit = ed.doc.node(&path).and_then(marklore_core::Block::id).and_then(|id| crate::diagram_view::inline_zoom(ent.entity_id(), id));
            let hscroll_key = format!("diagram:{:?}:{path:?}", ent.entity_id());
            let hs_str = match crate::rawdraw::hscroll::snapshot(&hscroll_key) {
                Some(h) if h.shown => format!("hscroll=shown({:.1}/{:.1})", h.offset_x, h.max_x),
                _ => "hscroll=none".to_string(),
            };
            Ok(format!(
                "label={:?} explicit={explicit:?} out={} in={} focused={}/{}/{} {hs_str}",
                snap.zoom_label, snap.can_zoom_out, snap.can_zoom_in,
                snap.zoom_out_focused, snap.zoom_reset_focused, snap.zoom_in_focused
            ))
        })()),
        "click-diagram-zoom" => Some((|| {
            let mut parts = arg.split_whitespace();
            let n_str = parts.next().ok_or("expected <n> <out|reset|in>")?;
            let which = parts.next().ok_or("expected <n> <out|reset|in>")?;
            let ent = handle.entity(cx)?;
            let path = nth_diagram_path(ent.read(cx), n_str)?;
            let snap = shot_diagram_copy(Some(ent.entity_id()), &path)
                .ok_or_else(|| "diagram toolbar not painted".to_string())?;
            let b = match which {
                "out" => snap.zoom_out_bounds,
                "reset" => snap.zoom_reset_bounds,
                "in" => snap.zoom_in_bounds,
                other => return Err(format!("unknown zoom target {other:?}")),
            }
            .ok_or_else(|| format!("zoom {which} button not painted"))?;
            click_window_pt(any, b.center(), cx)?;
            Ok(String::new())
        })()),
        "diagram-ctrl-wheel" => Some((|| {
            let mut parts = arg.split_whitespace();
            let n_str = parts.next().ok_or("expected <n> <in|out>")?;
            let dir = match parts.next() {
                Some("in") => 1,
                Some("out") => -1,
                _ => return Err("expected <n> <in|out>".into()),
            };
            let ent = handle.entity(cx)?.clone();
            let path = nth_diagram_path(ent.read(cx), n_str)?;
            crate::diagram_view::diagram_ctrl_wheel_step(&ent, &path, n_str.parse().unwrap_or(1), dir, cx)
        })()),
        "viewer-click-zoom" => Some((|| {
            let ix = match arg.trim() {
                "out" => 0,
                "reset" => 1,
                "in" => 2,
                "close" => 3,
                other => return Err(format!("unknown viewer button {other:?}")),
            };
            let b = crate::diagram_view::viewer_shot_bounds(ix)
                .ok_or_else(|| format!("viewer button {arg} not painted"))?;
            click_window_pt(any, b.center(), cx)?;
            Ok(String::new())
        })()),
        _ => None,
    }
}

#[cfg(all(test, feature = "shot"))]
#[path = "codefold_drag_tests.rs"]
mod codefold_drag_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_ranking_filtering_and_picking_match_electron() {
        // Initial open (not typed): sorted alphabetically by title, active = current lang.
        let (items, active) = filter_languages("py title=\"demo\"", false);
        assert_eq!(items.len(), LANGUAGES.len());
        assert!(active >= 0);
        assert_eq!(LANGUAGES[items[active as usize]].name, "python");

        // Typed query ranks exact name/alias first, then prefix, then title/substring.
        let (items, active) = filter_languages("py", true);
        assert_eq!(active, 0);
        assert_eq!(LANGUAGES[items[0]].name, "python");
        assert!(items.iter().any(|&i| LANGUAGES[i].name == "python-repl"));

        // Exact alias stays as typed (`js` stays `js`, `rs` stays `rs`), trailing info preserved.
        let js = LANGUAGES.iter().find(|e| e.name == "javascript").unwrap();
        assert_eq!(apply_pick("js title=\"x\"", js), "js title=\"x\"");
        assert_eq!(apply_pick("javasc title=\"x\"", js), "javascript title=\"x\"");

        // `text` and `mermaid` are present.
        assert!(LANGUAGES.iter().any(|e| e.name == "text" && e.aliases.contains(&"txt")));
        assert!(LANGUAGES.iter().any(|e| e.name == "mermaid"));
    }

    #[test]
    fn code_fold_threshold_matches_electron() {
        assert_eq!(code_line_count(""), 1);
        assert_eq!(code_line_count("a\nb\n"), 2);
        assert_eq!(code_line_count("a\r\nb\r\n"), 2);

        let lines_30 = (1..=30).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(code_line_count(&lines_30), 30);
        assert_eq!(code_fold_lines(&lines_30), None);
        assert_eq!(code_fold_lines(&format!("{lines_30}\n")), None);

        let lines_31 = (1..=31).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(code_line_count(&lines_31), 31);
        assert_eq!(code_fold_lines(&lines_31), Some(31));

        assert_eq!(code_fold_lines(&"x".repeat(4000)), None);
        assert_eq!(code_fold_lines(&"x".repeat(4001)), Some(1));
        assert_eq!(code_fold_lines(&"😀".repeat(2000)), None);
        assert_eq!(code_fold_lines(&"😀".repeat(2001)), Some(1));
    }

    #[test]
    fn diff_visual_bands_cover_wrapped_add_del_and_hunk_lines() {
        let text = "@@ -1,2 +1,2 @@\n- old\n+ new wrapped line\n  context\n";
        let hunk_end = text.find('\n').unwrap() + 1;
        let del_end = hunk_end + "- old\n".len();
        let add_mid = del_end + 8;
        let add_end = text.find("  context").unwrap();
        let spans = [
            (0..hunk_end - 1, px(0.0), px(20.0)),
            (hunk_end..del_end - 1, px(20.0), px(40.0)),
            (del_end..add_mid, px(40.0), px(60.0)),
            (add_mid..add_end - 1, px(60.0), px(80.0)),
            (add_end..text.len() - 1, px(80.0), px(100.0)),
        ];
        let hl = crate::theme::code_highlight();
        let bands = diff_visual_bands_from_spans(text, spans);
        assert_eq!(
            bands,
            vec![
                (px(0.0), px(20.0), hl.diff_hunk_bg),
                (px(20.0), px(40.0), hl.diff_del_bg),
                (px(40.0), px(80.0), hl.diff_add_bg),
            ]
        );
    }

    #[test]
    fn characterize_lang_picker_placement_and_stepping() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Unmeasured fallback, room below, no room below (no flip: relies on GPUI window snapping),
        // and near left/right edges.
        assert_eq!(place_lang_menu(None, vp), point(px(16.0), px(64.0)));
        assert_eq!(place_lang_menu(Some(b(120.0, 100.0, 132.0, 22.0)), vp), point(px(120.0), px(126.0)));
        assert_eq!(place_lang_menu(Some(b(120.0, 740.0, 132.0, 22.0)), vp), point(px(120.0), px(766.0)));
        assert_eq!(place_lang_menu(Some(b(2.0, 100.0, 132.0, 22.0)), vp), point(px(2.0), px(126.0)));
        assert_eq!(place_lang_menu(Some(b(880.0, 100.0, 132.0, 22.0)), vp), point(px(880.0), px(126.0)));

        // Stepping: empty, single, unselected (-1), and wrapping at both ends of the 47-item list.
        assert_eq!(step_lang_picker(0, -1, true), -1);
        assert_eq!(step_lang_picker(0, -1, false), -1);
        assert_eq!(step_lang_picker(1, -1, true), 0);
        assert_eq!(step_lang_picker(1, -1, false), 0);
        assert_eq!(step_lang_picker(1, 0, true), 0);
        assert_eq!(step_lang_picker(1, 0, false), 0);
        let n = LANGUAGES.len();
        assert_eq!(step_lang_picker(n, -1, true), 0);
        assert_eq!(step_lang_picker(n, -1, false), (n - 1) as isize);
        assert_eq!(step_lang_picker(n, 0, false), (n - 1) as isize);
        assert_eq!(step_lang_picker(n, (n - 1) as isize, true), 0);
        assert_eq!(step_lang_picker(n, 3, true), 4);
        assert_eq!(step_lang_picker(n, 3, false), 2);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_lang_picker_window_geometry_keys_and_focus() {
        use std::path::PathBuf;
        use gpui::Modifiers;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("Code.md"),
                "```bash\nlet x = 1;\n```\n".into(),
                None,
                style,
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
        });
        vcx.run_until_parked();

        let eid = Some(ed.entity_id());
        let path = TextPath::top(0);
        let lang_pt = shot_toolbar(eid, &path).expect("code toolbar painted").lang_bounds.unwrap().center();
        vcx.simulate_click(lang_pt, Modifiers::default());
        vcx.run_until_parked();

        // First paint uses unmeasured fallback (16, 64) (+ 4 px pad -> (20, 68)); next paint uses field_bounds.
        let first_snap = shot_menu().expect("language menu open");
        assert_eq!(first_snap.count, LANGUAGES.len());
        assert_eq!(first_snap.active, 0);
        assert_eq!(first_snap.row_bounds[0].origin, point(px(20.0), px(68.0)));

        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let (field_b, snap) = vcx.update(|w, cx| {
            let inp = focused_lang_input(w, cx).expect("code-lang-input keeps focus");
            assert!(inp.read(cx).focus_handle(cx).is_focused(w));
            (
                shot_toolbar(eid, &path).unwrap().lang_bounds.unwrap(),
                shot_menu().expect("language menu open"),
            )
        });
        let round_px = |v: Pixels| px(f32::from(v).round());
        assert_eq!(
            snap.row_bounds[0].origin,
            point(round_px(field_b.left() + px(4.0)), round_px(field_b.bottom() + px(8.0)))
        );

        // Short and narrow windows rely on GPUI 8 px window-edge snapping (no flip above input).
        vcx.simulate_resize(size(px(280.0), px(220.0)));
        vcx.run_until_parked();
        let snapped = shot_menu().unwrap();
        assert!(snapped.row_bounds[0].left() >= px(12.0));
        assert!(snapped.row_bounds[0].right() <= px(280.0 - 12.0));

        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        // Wrapping Up/Down arrows while input keeps focus; Home/End stay in input caret.
        let last = (LANGUAGES.len() - 1) as isize;
        vcx.simulate_keystrokes("up");
        assert_eq!(shot_menu().unwrap().active, last);
        vcx.simulate_keystrokes("down");
        assert_eq!(shot_menu().unwrap().active, 0);
        vcx.simulate_keystrokes("home");
        assert_eq!(shot_menu().unwrap().active, 0);
        vcx.simulate_keystrokes("end");
        assert_eq!(shot_menu().unwrap().active, 0);
        assert!(vcx.update(|w, cx| focused_lang_input(w, cx).is_some()));

        // Escape cancels without changing fence language and restores focus to Editor.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shot_menu().is_none());
            let e = ed.read(cx);
            assert!(e.focus.is_focused(w));
            assert!(e.note_text().starts_with("```bash\n"));
        });

        // Reopen, type to filter, and press Enter to commit picked language and return focus to Editor.
        let lang_pt = shot_toolbar(eid, &path).unwrap().lang_bounds.unwrap().center();
        vcx.simulate_click(lang_pt, Modifiers::default());
        vcx.run_until_parked();
        vcx.simulate_input("pyt");
        vcx.run_until_parked();
        assert_eq!(shot_menu().unwrap().items[0], "python");
        vcx.simulate_keystrokes("down");
        vcx.simulate_keystrokes("up");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shot_menu().is_none());
            let e = ed.read(cx);
            assert!(e.focus.is_focused(w));
            assert!(e.note_text().starts_with("```python\n"));
        });
    }

    #[test]
    fn pin_lang_picker_matching_order_mixed_case_and_unicode() {
        // Mixed-case exact query ranks exact match (0) before prefix match (1).
        let (py_items, py_active) = filter_languages("PyThOn", true);
        assert_eq!(py_active, 0);
        assert_eq!(
            py_items.iter().take(2).map(|&i| LANGUAGES[i].name).collect::<Vec<_>>(),
            vec!["python", "python-repl"]
        );

        // Mixed-case prefix query ranks prefix before substring matches.
        let (ts_items, ts_active) = filter_languages("TyPe", true);
        assert_eq!(ts_active, 0);
        assert_eq!(LANGUAGES[ts_items[0]].name, "typescript");

        // Mixed-case alias with Unicode trailing metadata: first_word_lower extracts "rs",
        // matching "rust" at rank 0, and apply_pick preserves the Unicode trailing words.
        let (rs_items, rs_active) = filter_languages("RS 标题=\"示例\"", true);
        assert_eq!(rs_active, 0);
        assert_eq!(LANGUAGES[rs_items[0]].name, "rust");
        assert_eq!(
            apply_pick("RS 标题=\"示例\"", &LANGUAGES[rs_items[0]]),
            "rs 标题=\"示例\""
        );

        // Non-matching Unicode first word returns empty list and active = -1.
        let (cjk_items, cjk_active) = filter_languages("中文", true);
        assert!(cjk_items.is_empty());
        assert_eq!(cjk_active, -1);

        // Empty typed query returns all languages sorted by lowercase title with active = -1.
        let (empty_items, empty_active) = filter_languages("   ", true);
        assert_eq!(empty_items.len(), LANGUAGES.len());
        assert_eq!(empty_active, -1);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_lang_picker_ime_clear_and_escape() {
        use gpui::{EntityInputHandler as _, Modifiers};
        use std::path::PathBuf;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("CodePin.md"),
                "```bash\nlet x = 1;\n```\n".into(),
                None,
                style,
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
        });
        vcx.run_until_parked();

        let eid = Some(ed.entity_id());
        let path = TextPath::top(0);
        let lang_pt = shot_toolbar(eid, &path).unwrap().lang_bounds.unwrap().center();
        vcx.simulate_click(lang_pt, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        let initial_active = shot_menu().unwrap().active;
        assert_eq!(shot_menu().unwrap().count, LANGUAGES.len());

        // 1. IME composition: active preedit leaves menu unfiltered, blocks Down/Enter,
        // and Escape cancels preedit only while keeping picker open and input focused.
        vcx.update(|w, cx| {
            let inp = focused_lang_input(w, cx).expect("lang input focused");
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "py", None, w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(shot_menu().unwrap().count, LANGUAGES.len());
        assert_eq!(shot_menu().unwrap().active, initial_active);

        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(shot_menu().unwrap().active, initial_active);

        // Re-mark preedit and press Escape -> cancels preedit only, picker stays open.
        vcx.update(|w, cx| {
            let inp = focused_lang_input(w, cx).unwrap();
            inp.update(cx, |f, cx| {
                f.set_text("bash", cx);
                f.select_all_text(cx);
                f.replace_and_mark_text_in_range(None, "py", None, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let inp = focused_lang_input(w, cx).expect("picker stays open after preedit escape");
            assert!(inp.read(cx).marked.is_none());
            assert_eq!(inp.read(cx).text, "");
        });

        // Commit mixed-case query "PyTh" -> narrows to python & python-repl at active = 0.
        vcx.update(|w, cx| {
            let inp = focused_lang_input(w, cx).unwrap();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "PyTh", w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(shot_menu().unwrap().items, vec!["python".to_string(), "python-repl".to_string()]);
        assert_eq!(shot_menu().unwrap().active, 0);

        // 2. Clear text -> full catalog with active = -1; Escape cancels edit back to "bash" and focuses Editor.
        vcx.simulate_keystrokes("ctrl-a backspace");
        vcx.run_until_parked();
        assert_eq!(shot_menu().unwrap().count, LANGUAGES.len());
        assert_eq!(shot_menu().unwrap().active, -1);

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shot_menu().is_none());
            let e = ed.read(cx);
            assert!(e.focus.is_focused(w));
            assert!(e.note_text().starts_with("```bash\n"));
        });
    }
}
