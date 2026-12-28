use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, App, CursorStyle, Entity, MouseButton, ScrollHandle, Window, canvas, div, px};
use marklore_core::breadcrumb::IndexEntry;
use marklore_core::doc::Document;
use marklore_core::edit::TextPath;
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::i18n::{Lang, lang, t};
use marklore_core::model::{Block, RawKind};
use marklore_core::outline::OutlineItem;
use marklore_core::showcase::ShowcaseLang;

use crate::blockdraw::{DrawCtx, render_block};
use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::images::{ImageContext, ImageStore};
use crate::linkpreview::PreviewHost;
use crate::modes::Mode;
use crate::settings::{ColumnWidth, Settings};
use crate::shell_style::{
    UiScale, breadcrumb, layout, outline, radius, sidebar, space, tabs, ui_font, ui_scale_for,
};
use crate::smooth_scroll::{OnScrollHook, wheel_for_handle};
use crate::textblock::{Formulas, TextStyle};

use super::PageId;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReadingPreviewTarget {
    #[default]
    Prose,
    Table,
    Code,
    ColumnWidth,
}

#[derive(Clone, Debug)]
struct TreeRowSample {
    depth: usize,
    label: String,
    folder: bool,
    expanded: bool,
    active: bool,
}

struct PreviewSample {
    note_rel: &'static str,
    doc: Document,
    footnotes: Arc<FootnoteIndex>,
    outline: Vec<OutlineItem>,
    formulas: Formulas,
    prose_blocks: Vec<usize>,
    table_blocks: Vec<usize>,
    code_blocks: Vec<usize>,
    table_block_ix: Option<usize>,
    code_block_ix: Option<usize>,
    active_outline_ix: Option<usize>,
    tree_rows: Vec<TreeRowSample>,
    breadcrumb: Vec<String>,
    tab_titles: [String; 2],
}

thread_local! {
    static SAMPLES: RefCell<[Option<Rc<PreviewSample>>; 2]> = const { RefCell::new([None, None]) };
    #[cfg(all(test, feature = "shot"))]
    static LAST_TEXT_SIZE: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
}

pub(super) fn has_preview(page: PageId) -> bool {
    matches!(
        page,
        PageId::Appearance | PageId::Reading | PageId::Editing | PageId::Navigation
    )
}

pub(super) fn preview_fits(modal_h: f32, ui: UiScale) -> bool {
    let pic_h = layout::SETTINGS_PREVIEW_H;
    let header_chrome = ui.settings_header_h
        + space::S5
        + ui.md.line_height
        + space::S2
        + space::S3;
    modal_h - header_chrome - pic_h >= pic_h
}

/// What the change from `prev` to `next` shows best.
pub(super) fn target_for_diff(prev: &Settings, next: &Settings) -> Option<ReadingPreviewTarget> {
    if prev.code_font != next.code_font || prev.code_family != next.code_family {
        return Some(ReadingPreviewTarget::Code);
    }
    if prev.table_style != next.table_style || prev.table_width != next.table_width {
        return Some(ReadingPreviewTarget::Table);
    }
    let prose_changed = prev.typeface != next.typeface
        || prev.reading_cjk != next.reading_cjk
        || prev.reading_latin != next.reading_latin
        || prev.body_size != next.body_size
        || prev.weight != next.weight
        || prev.reading_style != next.reading_style;
    let col_changed = prev.column_width != next.column_width || prev.wide != next.wide;
    if col_changed && !prose_changed {
        Some(ReadingPreviewTarget::ColumnWidth)
    } else if prose_changed {
        Some(ReadingPreviewTarget::Prose)
    } else {
        None
    }
}

pub(super) fn column_width_virtual_w(s: &Settings) -> f32 {
    let note_size = s.body_size as f32;
    let max_col = ColumnWidth::ALL
        .into_iter()
        .map(|cw| {
            Settings {
                column_width: cw,
                wide: false,
                ..s.clone()
            }
            .narrow_column_width_px(note_size)
        })
        .fold(0.0_f32, f32::max);
    (2.0 * sidebar::WIDTH_DEFAULT + max_col + 2.0 * layout::NOTE_PAD_X)
        .max(layout::SIDEBAR_BREAK_WIDE)
}

fn asset_text<'a>(assets: &[(&str, &'a [u8])], rel: &str) -> &'a str {
    assets
        .iter()
        .find(|(path, _)| *path == rel)
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .unwrap_or("")
}

fn entry_depth(entries: &[IndexEntry], mut ix: usize) -> usize {
    let mut depth = 0usize;
    while let Some(entry) = entries.get(ix) {
        if entry.parent < 0 {
            break;
        }
        let parent_ix = entry.parent as usize;
        if parent_ix >= ix {
            break;
        }
        depth += 1;
        ix = parent_ix;
    }
    depth
}

fn sample_paths(sl: ShowcaseLang) -> (&'static str, &'static str, &'static str) {
    match sl {
        ShowcaseLang::Zh => (
            "_目录.md",
            "02-理工与排版/_目录.md", // i18n-ignore
            "02-理工与排版/傅里叶分析.md", // i18n-ignore
        ),
        ShowcaseLang::En => (
            "_目录.md",
            "02-Science and Typesetting/_目录.md", // i18n-ignore
            "02-Science and Typesetting/Fourier Analysis.md",
        ),
    }
}

/// The sample note with its pictures written into it: it has no folder to read them from.
fn note_with_pictures(assets: &[(&str, &[u8])], note_rel: &str) -> String {
    let folder = note_rel.rsplit_once('/').map_or("", |(folder, _)| folder);
    let mut text = asset_text(assets, note_rel).to_string();
    for (path, bytes) in assets.iter().filter(|(path, _)| path.ends_with(".svg")) {
        if let Some(rel) = path.strip_prefix(folder).and_then(|rel| rel.strip_prefix('/')) {
            let data = marklore_core::export::base64_encode(bytes);
            text = text.replace(&format!("]({rel})"), &format!("](data:image/svg+xml;base64,{data})"));
        }
    }
    text
}

fn build_sample(sl: ShowcaseLang) -> PreviewSample {
    let assets = sl.assets();
    let (root_rel, folder_idx_rel, note_rel) = sample_paths(sl);
    let root_src = asset_text(assets, root_rel);
    let folder_src = asset_text(assets, folder_idx_rel);
    let note_src = note_with_pictures(assets, note_rel);

    let root_title = marklore_core::treeops::leading_heading(root_src)
        .map(|h| h.title)
        .unwrap_or_else(|| sl.folder_name().to_string());
    let folder_title = marklore_core::treeops::leading_heading(folder_src)
        .map(|h| h.title)
        .unwrap_or_default();
    let note_title = marklore_core::treeops::leading_heading(&note_src)
        .map(|h| h.title)
        .unwrap_or_default();

    let root_entries = marklore_core::breadcrumb::parse_folder_index(root_src);
    let folder_entries = marklore_core::breadcrumb::parse_folder_index(folder_src);
    let second_tab_title = folder_entries
        .iter()
        .find(|e| e.text != note_title)
        .map(|e| e.text.clone())
        .unwrap_or_else(|| note_title.clone());

    let mut tree_rows = Vec::new();
    tree_rows.push(TreeRowSample {
        depth: 0,
        label: root_title.clone(),
        folder: true,
        expanded: true,
        active: false,
    });
    for entry in &root_entries {
        let is_active_folder = entry.text == folder_title;
        tree_rows.push(TreeRowSample {
            depth: 1,
            label: entry.text.clone(),
            folder: true,
            expanded: is_active_folder,
            active: false,
        });
        if is_active_folder {
            for (ix, child) in folder_entries.iter().enumerate() {
                tree_rows.push(TreeRowSample {
                    depth: 2 + entry_depth(&folder_entries, ix),
                    label: child.text.clone(),
                    folder: false,
                    expanded: false,
                    active: child.text == note_title,
                });
            }
        }
    }

    let doc = Document::open(&note_src);
    let footnotes = Arc::new(FootnoteIndex::build(&doc));
    let outline = marklore_core::outline::extract_outline(&doc);

    let table_ix = doc
        .blocks
        .iter()
        .position(|e| matches!(e.block, Block::Raw { kind: RawKind::Table, .. }));
    let heading_ix = table_ix.and_then(|ti| {
        (0..ti)
            .rev()
            .find(|&i| matches!(doc.blocks[i].block, Block::Heading { .. }))
    });
    let para_ix = match (heading_ix, table_ix) {
        (Some(hi), Some(ti)) => (hi + 1..ti).find(|&i| matches!(doc.blocks[i].block, Block::Paragraph(_))),
        _ => None,
    };
    let code_start = table_ix.map_or(0, |ti| ti + 1);
    let code_ix = (code_start..doc.blocks.len()).find(|&i| {
        matches!(doc.blocks[i].block, Block::Raw { kind: RawKind::Code, .. })
            && doc
                .code_at(&TextPath::top(i))
                .is_some_and(|cb| cb.lang().is_none_or(|l| !l.eq_ignore_ascii_case("mermaid")))
    });

    let mut prose_blocks = Vec::new();
    for ix in [heading_ix, para_ix, table_ix, code_ix].into_iter().flatten() {
        prose_blocks.push(ix);
    }
    let mut table_blocks = Vec::new();
    for ix in [table_ix, code_ix].into_iter().flatten() {
        table_blocks.push(ix);
    }
    let mut code_blocks = Vec::new();
    if let Some(ix) = code_ix {
        code_blocks.push(ix);
    }

    let active_outline_ix =
        heading_ix.and_then(|hi| outline.iter().position(|it| it.path == TextPath::top(hi)));

    PreviewSample {
        note_rel,
        doc,
        footnotes,
        outline,
        formulas: Formulas::default(),
        prose_blocks,
        table_blocks,
        code_blocks,
        table_block_ix: table_ix,
        code_block_ix: code_ix,
        active_outline_ix,
        tree_rows,
        breadcrumb: vec![root_title, folder_title, note_title.clone()],
        tab_titles: [note_title, second_tab_title],
    }
}

fn sample_for(ui_lang: Lang) -> Rc<PreviewSample> {
    let sl = ShowcaseLang::for_ui(ui_lang);
    let slot = match sl {
        ShowcaseLang::Zh => 0,
        ShowcaseLang::En => 1,
    };
    SAMPLES.with(|cache| {
        let mut slots = cache.borrow_mut();
        if let Some(existing) = &slots[slot] {
            return Rc::clone(existing);
        }
        let built = Rc::new(build_sample(sl));
        slots[slot] = Some(Rc::clone(&built));
        built
    })
}

fn render_note_blocks(
    sample: &PreviewSample,
    indices: &[usize],
    style: &TextStyle,
    images: Option<&Entity<ImageStore>>,
    page_scale: f32,
    col_w: f32,
    window: &mut Window,
) -> AnyElement {
    #[cfg(all(test, feature = "shot"))]
    LAST_TEXT_SIZE.with(|cell| cell.set(Some(f32::from(style.size))));

    let ed_weak = gpui::WeakEntity::<Editor>::new_invalid();
    let note_path = Path::new(sample.note_rel);
    let blocks: Vec<&Block> = indices
        .iter()
        .filter_map(|&ix| sample.doc.blocks.get(ix).map(|e| &e.block))
        .collect();
    let places = crate::sections::places(&blocks, f32::from(style.size));

    let mut col = div().w_full().flex().flex_col();
    for (slot, &block_ix) in indices.iter().enumerate() {
        let Some(entry) = sample.doc.blocks.get(block_ix) else {
            continue;
        };
        let images = images.map(|store| ImageContext {
            page_scale,
            ..ImageContext::for_note(store.clone(), note_path.into(), None, block_ix, layout::SETTINGS_PREVIEW_H)
        });
        let host = PreviewHost::new(
            &sample.doc,
            &sample.formulas,
            note_path,
            &ed_weak,
            images.as_ref(),
            Some(&sample.footnotes),
        );
        let ctx = DrawCtx {
            style,
            max_width: px(col_w),
            wrap: places[slot].wrap_align,
            room: None,
        };
        let el = render_block(&host, &entry.block, &TextPath::top(block_ix), ctx, window);
        let is_table = Some(block_ix) == sample.table_block_ix;
        let is_code = Some(block_ix) == sample.code_block_ix;
        let row = div()
            .w_full()
            .pt(px(places[slot].space_above))
            .when(is_table, |d| d.debug_selector(|| "settings-preview-table".into()))
            .when(is_code, |d| d.debug_selector(|| "settings-preview-code".into()))
            .child(el);
        col = col.child(row);
    }
    col.into_any_element()
}

fn render_scaled_window(
    sample: &PreviewSample,
    s: &Settings,
    style: &TextStyle,
    images: Option<&Entity<ImageStore>>,
    pic_w: f32,
    virtual_w: f32,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let k = (pic_w / virtual_w.max(1.0)).max(0.01);
    let sc = |v: f32| px(v * k);
    let note_style = TextStyle { size: style.size * k, ..style.clone() };
    let ui = ui_scale_for(s.ui_size);
    let p = crate::theme::palette();
    let nc = crate::theme::nav_chrome();
    let bar_gap = tabs::bar_gap(virtual_w);
    let bar_pad = tabs::bar_padding(virtual_w);

    let icon_btn = |ic: Icon, color: gpui::Hsla| {
        div()
            .size(sc(ui.row_h))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(icons::icon(ic, icons::STANDARD_GLYPH * k, color).flex_none())
    };

    let tab_item = |title: &str, active: bool| {
        div()
            .w(sc(tabs::BASIS))
            .min_w(sc(tabs::min_width(active, virtual_w)))
            .flex_initial()
            .h(sc(ui.control_h))
            .rounded(sc(tabs::RADIUS))
            .pl(sc(tabs::LABEL_LEFT))
            .pr(sc(tabs::LABEL_RIGHT))
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(if active { p.tab_active } else { p.tab_inactive })
            .when(active, |d| d.border_1().border_color(p.line))
            .text_color(if active { p.ink } else { p.muted })
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(sc(ui.sm.size))
                    .line_height(sc(ui.sm.line_height))
                    .font_weight(if active { tabs::ACTIVE_WEIGHT } else { tabs::LABEL_WEIGHT })
                    .child(title.to_string()),
            )
    };

    let (modes, widths) =
        crate::modes::mode_switch_segments(false, false, s.show_source_button, ui, window, cx);
    let mode_switch = div()
        .flex_none()
        .h(sc(ui.row_h))
        .p(sc(space::INSET_HAIR))
        .rounded(sc(radius::SM))
        .bg(p.bg)
        .border_1()
        .border_color(p.line)
        .flex()
        .items_center()
        .children(modes.into_iter().zip(widths).map(|(m, seg_w)| {
            let on = m == Mode::Read;
            let is_source = m == Mode::Source;
            div()
                .h_full()
                .w(sc(seg_w))
                .rounded(sc(radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .text_size(sc(ui.sm.size))
                .line_height(sc(ui.sm.line_height))
                .font_weight(ui.sm.weight)
                .text_color(if on { p.accent } else { p.muted })
                .when(on, |d| d.bg(p.hover))
                .when(is_source, |d| d.debug_selector(|| "settings-preview-mode-source".into()))
                .child(m.label())
        }));

    let topbar = div()
        .debug_selector(|| "settings-preview-topbar".into())
        .w_full()
        .h(sc(ui.topbar_h))
        .flex_none()
        .px(sc(bar_pad))
        .flex()
        .items_center()
        .gap(sc(bar_gap))
        .bg(p.panel)
        .border_b_1()
        .border_color(p.line)
        .font(ui_font(cx))
        .when(s.show_history_buttons, |d| {
            d.child(
                div()
                    .debug_selector(|| "settings-preview-history".into())
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(icon_btn(Icon::ChevronLeft, p.ink))
                    .child(
                        icon_btn(Icon::ChevronRight, p.ink).opacity(tabs::DISABLED_OPACITY),
                    ),
            )
        })
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(sc(tabs::GAP))
                .child(icon_btn(Icon::Open, p.muted))
                .child(icon_btn(Icon::Save, p.muted))
                .child(icon_btn(Icon::Export, p.muted)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .gap(sc(tabs::GAP))
                .overflow_hidden()
                .child(tab_item(&sample.tab_titles[0], true))
                .child(tab_item(&sample.tab_titles[1], false))
                .child(icon_btn(Icon::Plus, p.muted))
                .child(div().flex_1().min_w(sc(tabs::SPACER_MIN))),
        )
        .child(mode_switch)
        .child(
            div()
                .w(px((tabs::BORDER * k).max(1.0)))
                .h(sc(tabs::RULE_HEIGHT))
                .mx(sc(tabs::RULE_MARGIN))
                .flex_none()
                .bg(p.line),
        )
        .child(icon_btn(Icon::Width, p.muted))
        .child(icon_btn(Icon::Theme, p.muted))
        .child(icon_btn(Icon::Settings, p.muted));

    let sides = crate::shell::dock_sides(s.library_placement, true, s.outline_placement, true);
    let dock_w = sidebar::width(virtual_w);

    let render_dock = |side: crate::shell::DockPanels, right_side: bool| -> Option<AnyElement> {
        if side.is_empty() {
            return None;
        }
        let mut dock = div()
            .debug_selector(move || {
                if right_side {
                    "settings-preview-dock-right".into()
                } else {
                    "settings-preview-dock-left".into()
                }
            })
            .w(sc(dock_w))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.panel)
            .font(ui_font(cx))
            .when(!right_side, |d| d.border_r_1().border_color(p.line))
            .when(right_side, |d| d.border_l_1().border_color(p.line));

        // Library stands above outline when both share one dock (`shell.rs::render_dock`).
        if side.library {
            let lib = div()
                .debug_selector(|| "settings-preview-library".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .px(sc(sidebar::PANEL_X))
                .pt(sc(sidebar::PANEL_TOP))
                .pb(sc(sidebar::PANEL_BOTTOM))
                .gap(sc(sidebar::GAP))
                .child(
                    div()
                        .h(sc(ui.control_h))
                        .flex_none()
                        .flex()
                        .items_center()
                        .text_size(sc(ui.xs.size))
                        .line_height(sc(ui.xs.line_height))
                        .font_weight(sidebar::HEADER_WEIGHT)
                        .text_color(p.muted)
                        .child(t("笔记库")),
                );
            let mut list = div().flex_1().min_h_0().w_full().overflow_hidden().flex().flex_col();
            for row in &sample.tree_rows {
                let indent = row.depth as f32 * (sidebar::STEP + sidebar::GUIDE);
                let chevron = if row.folder {
                    if row.expanded {
                        Some(Icon::ChevronDown)
                    } else {
                        Some(Icon::ChevronRight)
                    }
                } else {
                    None
                };
                list = list.child(
                    div()
                        .w_full()
                        .h(sc(ui.row_h))
                        .flex_none()
                        .pl(sc(indent + sidebar::ROW_LEFT))
                        .pr(sc(sidebar::NOTE_RIGHT))
                        .rounded(sc(sidebar::RADIUS))
                        .flex()
                        .items_center()
                        .gap(sc(sidebar::ARROW_GAP))
                        .when(row.active, |d| d.bg(p.hover))
                        .child(
                            div()
                                .w(sc(sidebar::ARROW_COL))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when_some(chevron, |d, ic| {
                                    d.child(icons::icon(ic, sidebar::ARROW_SIZE * k, p.muted))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(sc(ui.sm.size))
                                .line_height(sc(ui.sm.line_height))
                                .font_weight(sidebar::ROW_WEIGHT)
                                .text_color(if row.active { p.accent } else { p.ink })
                                .child(row.label.clone()),
                        ),
                );
            }
            dock = dock.child(lib.child(list));
        }

        if side.outline {
            let out = div()
                .debug_selector(|| "settings-preview-outline".into())
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .px(sc(sidebar::PANEL_X))
                .pt(sc(sidebar::PANEL_TOP))
                .pb(sc(sidebar::PANEL_BOTTOM))
                .gap(sc(sidebar::GAP))
                .when(side.library, |d| d.border_t_1().border_color(p.line))
                .child(
                    div()
                        .h(sc(ui.control_h))
                        .flex_none()
                        .flex()
                        .items_center()
                        .text_size(sc(ui.xs.size))
                        .line_height(sc(ui.xs.line_height))
                        .font_weight(sidebar::HEADER_WEIGHT)
                        .text_color(p.muted)
                        .child(t("大纲")),
                );
            let mut list = div().flex_1().min_h_0().w_full().overflow_hidden().flex().flex_col();
            for (ix, item) in sample.outline.iter().enumerate() {
                let active = sample.active_outline_ix == Some(ix);
                let color = if active {
                    p.accent
                } else if item.depth == 0 {
                    nc.outline_top
                } else if item.depth >= 2 {
                    nc.outline_deep
                } else {
                    p.muted
                };
                list = list.child(
                    div()
                        .w_full()
                        .h(sc(ui.row_h))
                        .flex_none()
                        .pl(sc(outline::INDENT_BASE + item.depth as f32 * outline::INDENT_STEP))
                        .pr(sc(outline::ROW_RIGHT))
                        .rounded(sc(sidebar::RADIUS))
                        .flex()
                        .items_center()
                        .when(active, |d| d.bg(p.hover))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(sc(ui.sm.size))
                                .line_height(sc(ui.sm.line_height))
                                .font_weight(sidebar::ROW_WEIGHT)
                                .text_color(color)
                                .child(item.label.clone()),
                        ),
                );
            }
            dock = dock.child(out.child(list));
        }

        Some(dock.into_any_element())
    };

    let left_w = if sides[0].is_empty() { 0.0 } else { dock_w };
    let right_w = if sides[1].is_empty() { 0.0 } else { dock_w };
    let note_inner_w = (virtual_w - left_w - right_w - 2.0 * layout::NOTE_PAD_X).max(layout::NOTE_MIN_COL_W);
    let real_col_w = s.column_width_px(s.body_size as f32).min(note_inner_w);
    let scaled_col_w = real_col_w * k;

    let breadcrumb_bar = s.show_breadcrumb.then(|| {
        let mut row = div()
            .debug_selector(|| "settings-preview-breadcrumb".into())
            .w_full()
            .h(sc(Editor::breadcrumb_bar_height_for(ui)))
            .flex_none()
            .pt(sc(space::S3))
            .pb(sc(space::S2))
            .flex()
            .items_center()
            .flex_nowrap()
            .overflow_hidden()
            .font(ui_font(cx))
            .text_size(sc(ui.xs.size))
            .line_height(sc(ui.xs.line_height));
        let last_ix = sample.breadcrumb.len().saturating_sub(1);
        for (ix, seg) in sample.breadcrumb.iter().enumerate() {
            row = row.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if ix == last_ix { nc.bc_current } else { nc.bc_ink })
                    .child(seg.clone()),
            );
            if ix < last_ix {
                row = row.child(
                    div()
                        .w(sc(breadcrumb::SEP_W))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(breadcrumb::STATIC_OPACITY)
                        .child(icons::icon(
                            Icon::ChevronRight,
                            icons::COMPACT_GLYPH * k,
                            nc.bc_ink,
                        )),
                );
            }
        }
        row
    });

    let note_pane = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .bg(p.reading_paper)
        .px(sc(layout::NOTE_PAD_X))
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .debug_selector(|| "settings-preview-column".into())
                .w(px(scaled_col_w))
                .max_w_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .children(breadcrumb_bar)
                .child(render_note_blocks(
                    sample,
                    &sample.prose_blocks,
                    &note_style,
                    images,
                    k,
                    scaled_col_w,
                    window,
                )),
        );

    div()
        .debug_selector(|| "settings-preview-window".into())
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(p.reading_paper)
        .child(topbar)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_row()
                .overflow_hidden()
                .children(render_dock(sides[0], false))
                .child(note_pane)
                .children(render_dock(sides[1], true)),
        )
        .into_any_element()
}

fn render_corner(
    sample: &PreviewSample,
    target: ReadingPreviewTarget,
    style: &TextStyle,
    images: Option<&Entity<ImageStore>>,
    pic_w: f32,
    window: &mut Window,
) -> AnyElement {
    let p = crate::theme::palette();
    let indices = match target {
        ReadingPreviewTarget::Code => &sample.code_blocks,
        ReadingPreviewTarget::Table => &sample.table_blocks,
        ReadingPreviewTarget::Prose | ReadingPreviewTarget::ColumnWidth => &sample.prose_blocks,
    };
    let col_w = (pic_w - 2.0 * space::S4).max(layout::NOTE_MIN_COL_W);
    div()
        .debug_selector(|| "settings-preview-corner".into())
        .size_full()
        .overflow_hidden()
        .bg(p.reading_paper)
        .px(px(space::S4))
        .pt(px(space::S3))
        .flex()
        .flex_col()
        .child(render_note_blocks(sample, indices, style, images, 1.0, col_w, window))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_preview(
    page: PageId,
    target: ReadingPreviewTarget,
    s: &Settings,
    style: &TextStyle,
    images: Option<&Entity<ImageStore>>,
    pic_w: f32,
    pane_scroll: ScrollHandle,
    hide_info_hook: OnScrollHook,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let p = crate::theme::palette();
    let sample = sample_for(lang());
    if let Some(store) = images {
        store.read(cx).begin_paint_frame(u64::from(window.scale_factor().to_bits()));
    }
    let painted = images.cloned();
    let inner = if page == PageId::Reading {
        match target {
            ReadingPreviewTarget::ColumnWidth => render_scaled_window(
                &sample,
                s,
                style,
                images,
                pic_w,
                column_width_virtual_w(s),
                window,
                cx,
            ),
            _ => render_corner(&sample, target, style, images, pic_w, window),
        }
    } else {
        render_scaled_window(&sample, s, style, images, pic_w, layout::SIDEBAR_BREAK_WIDE, window, cx)
    };

    div()
        .relative()
        .w_full()
        .h(px(layout::SETTINGS_PREVIEW_H))
        .rounded(px(radius::MD))
        .overflow_hidden()
        .bg(p.bg)
        .debug_selector(|| "settings-preview".into())
        .child(inner)
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, _, cx| {
                    if let Some(store) = &painted {
                        let dropped = store.read(cx).finish_paint_frame(0, None);
                        crate::images::defer_drop_images(dropped, cx);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .id("settings-preview-shield")
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::Arrow)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation()),
        )
        .child(
            wheel_for_handle("settings-preview-wheel", pane_scroll, Some(hide_info_hook))
                .over_element(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{LibraryPlacement, OutlinePlacement};
    use crate::shell::{DockPanels, dock_sides};

    #[test]
    fn dock_sides_matches_placement_and_visibility() {
        let cases = [
            (
                LibraryPlacement::Left,
                true,
                OutlinePlacement::Right,
                true,
                [
                    DockPanels { library: true, outline: false },
                    DockPanels { library: false, outline: true },
                ],
            ),
            (
                LibraryPlacement::Left,
                true,
                OutlinePlacement::Left,
                true,
                [
                    DockPanels { library: true, outline: true },
                    DockPanels { library: false, outline: false },
                ],
            ),
            (
                LibraryPlacement::Right,
                true,
                OutlinePlacement::Right,
                true,
                [
                    DockPanels { library: false, outline: false },
                    DockPanels { library: true, outline: true },
                ],
            ),
            (
                LibraryPlacement::Right,
                true,
                OutlinePlacement::Left,
                true,
                [
                    DockPanels { library: false, outline: true },
                    DockPanels { library: true, outline: false },
                ],
            ),
            (
                LibraryPlacement::Hidden,
                true,
                OutlinePlacement::Right,
                true,
                [
                    DockPanels { library: false, outline: false },
                    DockPanels { library: false, outline: true },
                ],
            ),
            (
                LibraryPlacement::Left,
                true,
                OutlinePlacement::Hidden,
                true,
                [
                    DockPanels { library: true, outline: false },
                    DockPanels { library: false, outline: false },
                ],
            ),
            (
                LibraryPlacement::Hidden,
                true,
                OutlinePlacement::Hidden,
                true,
                [
                    DockPanels { library: false, outline: false },
                    DockPanels { library: false, outline: false },
                ],
            ),
            (
                LibraryPlacement::Left,
                false,
                OutlinePlacement::Right,
                false,
                [
                    DockPanels { library: false, outline: false },
                    DockPanels { library: false, outline: false },
                ],
            ),
            (
                LibraryPlacement::Right,
                true,
                OutlinePlacement::Hidden,
                false,
                [
                    DockPanels { library: false, outline: false },
                    DockPanels { library: true, outline: false },
                ],
            ),
        ];
        for (lib, show_lib, out, show_out, expected) in cases {
            assert_eq!(dock_sides(lib, show_lib, out, show_out), expected);
        }
    }

    #[test]
    fn preview_fits_checks_rows_height_against_preview_height() {
        for ui_size in [10u16, 12, 16] {
            let ui = ui_scale_for(ui_size);
            assert!(preview_fits(layout::SETTINGS_H, ui), "ui={ui_size}");
            assert!(!preview_fits(372.0, ui), "low modal ui={ui_size}");
            assert!(!preview_fits(layout::SETTINGS_MIN_H, ui), "min modal ui={ui_size}");
        }
    }

    #[test]
    fn column_width_virtual_w_separates_all_three_widths() {
        for body_size in [10u16, 18, 24] {
            let s = Settings {
                body_size,
                wide: false,
                ..Settings::default()
            };
            let vw = column_width_virtual_w(&s);
            let inner = vw - 2.0 * sidebar::WIDTH_DEFAULT - 2.0 * layout::NOTE_PAD_X;
            let fixed = Settings { column_width: ColumnWidth::Fixed, ..s.clone() }
                .column_width_px(body_size as f32)
                .min(inner);
            let measure = Settings { column_width: ColumnWidth::Measure, ..s.clone() }
                .column_width_px(body_size as f32)
                .min(inner);
            let window = Settings { column_width: ColumnWidth::Window, ..s.clone() }
                .column_width_px(body_size as f32)
                .min(inner);
            assert!(vw >= layout::SIDEBAR_BREAK_WIDE);
            assert_ne!(fixed, measure, "body={body_size}");
            assert_ne!(measure, window, "body={body_size}");
            assert_ne!(fixed, window, "body={body_size}");
        }
    }

    #[test]
    fn showcase_sample_loads_real_note_outline_tree_and_breadcrumb_in_zh_and_en() {
        for ui_lang in [Lang::Zh, Lang::En] {
            let sample = sample_for(ui_lang);
            assert!(sample.table_block_ix.is_some(), "{ui_lang:?}: table");
            assert!(sample.code_block_ix.is_some(), "{ui_lang:?}: code");
            assert!(sample.prose_blocks.len() == 4, "{ui_lang:?}: prose_blocks");
            assert!(sample.active_outline_ix.is_some(), "{ui_lang:?}: active outline");
            assert!(!sample.outline.is_empty(), "{ui_lang:?}: outline");
            assert_eq!(sample.breadcrumb.len(), 3, "{ui_lang:?}: breadcrumb");
            assert!(sample.tree_rows.iter().any(|r| r.active), "{ui_lang:?}: active tree row");
            assert_ne!(sample.tab_titles[0], sample.tab_titles[1], "{ui_lang:?}: tab titles");
        }
    }

    #[test]
    fn the_sample_note_carries_its_own_pictures() {
        for sl in [ShowcaseLang::Zh, ShowcaseLang::En] {
            let (_, _, note_rel) = sample_paths(sl);
            let text = note_with_pictures(sl.assets(), note_rel);
            assert!(text.contains("](data:image/svg+xml;base64,"), "{note_rel}");
            assert!(!text.contains(".svg)"), "{note_rel}: a picture is left as a file");
        }
    }

    #[test]
    fn reading_target_tracks_code_table_column_width_and_prose_changes() {
        let base = Settings::default();
        let mut s = base.clone();
        s.code_font = crate::settings::CodeFont::Maple;
        assert_eq!(target_for_diff(&base, &s), Some(ReadingPreviewTarget::Code));

        let mut s = base.clone();
        s.table_style = crate::settings::TableStyle::Grid;
        assert_eq!(target_for_diff(&base, &s), Some(ReadingPreviewTarget::Table));

        let mut s = base.clone();
        s.column_width = ColumnWidth::Measure;
        assert_eq!(target_for_diff(&base, &s), Some(ReadingPreviewTarget::ColumnWidth));

        // Resetting typography changes both column_width and prose fields -> Prose.
        let mut reset_from = base.clone();
        reset_from.column_width = ColumnWidth::Window;
        reset_from.body_size = 24;
        assert_eq!(target_for_diff(&reset_from, &base), Some(ReadingPreviewTarget::Prose));

        let mut s = base.clone();
        s.ui_size = 16;
        assert_eq!(target_for_diff(&base, &s), None);
    }

    #[cfg(feature = "shot")]
    fn with_test_shell(
        name: &str,
        f: impl FnOnce(gpui::Entity<crate::shell::Shell>, &mut gpui::VisualTestContext),
    ) {
        use gpui::size;
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::settings::set(Settings::default());
            crate::theme::set(crate::theme::Theme::Light);
            marklore_core::i18n::set_lang(Lang::Zh);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-settings-preview-{name}-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        f(shell, vcx);
    }

    #[cfg(feature = "shot")]
    fn settle(vcx: &mut gpui::VisualTestContext) {
        for _ in 0..3 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_presence_and_absence_across_pages_and_search() {
        with_test_shell("presence", |shell, vcx| {
            let mut heights = Vec::new();
            for page in [PageId::Appearance, PageId::Reading, PageId::Editing, PageId::Navigation] {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| s.open_settings(Some(page), w, cx));
                });
                settle(vcx);
                let b = vcx.debug_bounds("settings-preview").expect("preview shown");
                heights.push(f32::from(b.size.height));
            }
            assert!(heights.iter().all(|&h| (h - layout::SETTINGS_PREVIEW_H).abs() <= 0.5));

            for page in [PageId::Ai, PageId::System, PageId::Shortcuts] {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| s.select_settings_page(page, w, cx));
                });
                settle(vcx);
                assert!(vcx.debug_bounds("settings-preview").is_none(), "{page:?}");
            }

            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    s.select_settings_page(PageId::Appearance, w, cx);
                    s.settings_search.update(cx, |f, cx| f.set_text("theme", cx));
                    s.on_settings_search_change(cx);
                });
            });
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview").is_none(), "search hides preview");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_reflects_dock_positions_and_chrome_toggles() {
        with_test_shell("docks-toggles", |shell, vcx| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
            });
            settle(vcx);

            // Both panels on the left: one column, library above outline.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.library_placement = LibraryPlacement::Left;
                    next.outline_placement = OutlinePlacement::Left;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            let left = vcx.debug_bounds("settings-preview-dock-left").expect("left dock");
            assert!(vcx.debug_bounds("settings-preview-dock-right").is_none());
            let lib = vcx.debug_bounds("settings-preview-library").expect("library");
            let out = vcx.debug_bounds("settings-preview-outline").expect("outline");
            assert!((f32::from(lib.left() - left.left())).abs() <= 0.5);
            assert!((f32::from(out.left() - left.left())).abs() <= 0.5);
            assert!((f32::from(lib.size.width - out.size.width)).abs() <= 0.5);
            assert!(lib.bottom() <= out.top() + px(1.0));

            // Library hidden.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.library_placement = LibraryPlacement::Hidden;
                    next.outline_placement = OutlinePlacement::Right;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview-library").is_none());
            assert!(vcx.debug_bounds("settings-preview-outline").is_some());

            // Outline hidden.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.library_placement = LibraryPlacement::Left;
                    next.outline_placement = OutlinePlacement::Hidden;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview-library").is_some());
            assert!(vcx.debug_bounds("settings-preview-outline").is_none());

            // Both hidden.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.library_placement = LibraryPlacement::Hidden;
                    next.outline_placement = OutlinePlacement::Hidden;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview-dock-left").is_none());
            assert!(vcx.debug_bounds("settings-preview-dock-right").is_none());

            // Breadcrumb, source button, and history buttons follow their settings.
            assert!(vcx.debug_bounds("settings-preview-breadcrumb").is_some());
            assert!(vcx.debug_bounds("settings-preview-mode-source").is_none());
            assert!(vcx.debug_bounds("settings-preview-history").is_none());
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.show_breadcrumb = false;
                    next.show_source_button = true;
                    next.show_history_buttons = true;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview-breadcrumb").is_none());
            assert!(vcx.debug_bounds("settings-preview-mode-source").is_some());
            assert!(vcx.debug_bounds("settings-preview-history").is_some());
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_scales_match_real_window_functions_and_ui_size() {
        with_test_shell("scales", |shell, vcx| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
            });
            settle(vcx);
            let pic = vcx.debug_bounds("settings-preview").expect("preview");
            let pic_w = f32::from(pic.size.width);
            let k = pic_w / layout::SIDEBAR_BREAK_WIDE;
            let ui12 = ui_scale_for(12);
            let top12 = vcx.debug_bounds("settings-preview-topbar").expect("topbar 12");
            let left12 = vcx.debug_bounds("settings-preview-dock-left").expect("left dock");
            let bc12 = vcx.debug_bounds("settings-preview-breadcrumb").expect("breadcrumb");
            assert!((f32::from(top12.size.height) - ui12.topbar_h * k).abs() <= 1.0);
            assert!((f32::from(left12.size.width) - sidebar::width(layout::SIDEBAR_BREAK_WIDE) * k).abs() <= 1.0);
            assert!((f32::from(bc12.size.height) - Editor::breadcrumb_bar_height_for(ui12) * k).abs() <= 1.0);

            // Changing ui_size scales topbar height by the same share as the real topbar.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.ui_size = 16;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            let ui16 = ui_scale_for(16);
            let top16 = vcx.debug_bounds("settings-preview-topbar").expect("topbar 16");
            let actual_ratio = f32::from(top16.size.height) / f32::from(top12.size.height);
            let real_ratio = ui16.topbar_h / ui12.topbar_h;
            assert!((actual_ratio - real_ratio).abs() <= 0.03, "{actual_ratio} vs {real_ratio}");

            // Column width on Reading shows the wide scaled window and distinguishes all 3 widths.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.ui_size = 12;
                    s.apply_settings(next, w, cx);
                    s.select_settings_page(PageId::Reading, w, cx);
                });
            });
            settle(vcx);
            // Each differs from the one before (the default is `Fixed`): a change is what brings the window up.
            let mut widths = Vec::new();
            for cw in [ColumnWidth::Window, ColumnWidth::Measure, ColumnWidth::Fixed] {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        let mut next = crate::settings::current();
                        next.column_width = cw;
                        s.apply_settings(next, w, cx);
                    });
                });
                settle(vcx);
                assert!(vcx.debug_bounds("settings-preview-window").is_some());
                let col = vcx.debug_bounds("settings-preview-column").expect("column");
                let s = crate::settings::current();
                let col_k = pic_w / column_width_virtual_w(&s);
                let exp_w = s.column_width_px(s.body_size as f32) * col_k;
                assert!((f32::from(col.size.width) - exp_w).abs() <= 1.0, "{cw:?}: {col:?} vs {exp_w}");
                widths.push(f32::from(col.size.width));
            }
            assert!(widths[0] > widths[1] && widths[1] > widths[2], "{widths:?}");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn reading_corner_uses_body_size_and_jumps_to_code_and_table() {
        with_test_shell("corner", |shell, vcx| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.open_settings(Some(PageId::Reading), w, cx));
            });
            settle(vcx);
            for sz in [14u16, 24u16] {
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| {
                        let mut next = crate::settings::current();
                        next.body_size = sz;
                        s.apply_settings(next, w, cx);
                    });
                });
                settle(vcx);
                assert!(vcx.debug_bounds("settings-preview-corner").is_some());
                assert_eq!(LAST_TEXT_SIZE.with(|c| c.get()), Some(sz as f32));
            }

            // Changing code font puts the code block in view.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.code_font = crate::settings::CodeFont::Maple;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            let corner = vcx.debug_bounds("settings-preview-corner").expect("corner");
            let code = vcx.debug_bounds("settings-preview-code").expect("code");
            assert!(code.top() >= corner.top() - px(0.5) && code.top() < corner.bottom());

            // Changing table style puts the table in view.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.table_style = crate::settings::TableStyle::Grid;
                    s.apply_settings(next, w, cx);
                });
            });
            settle(vcx);
            let table = vcx.debug_bounds("settings-preview-table").expect("table");
            assert!(table.top() >= corner.top() - px(0.5) && table.top() < corner.bottom());
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pictures_of_the_sample_shrink_with_the_window_they_are_in() {
        with_test_shell("pictures", |shell, vcx| {
            let widths = |vcx: &mut gpui::VisualTestContext| {
                settle(vcx);
                vcx.update(|window, cx| {
                    let panel = shell.read(cx).settings_panel.as_ref().unwrap();
                    let records = panel.preview_images.as_ref().unwrap().read(cx).resolution_records();
                    let scale = window.scale_factor();
                    records.iter().map(|r| r.displayed_dev.0 as f32 / scale).collect::<Vec<_>>()
                })
            };
            let close = |widths: &[f32], expected: f32| {
                assert!(!widths.is_empty(), "no picture drawn");
                assert!(widths.iter().all(|w| (w - expected).abs() <= 1.0), "{widths:?} vs {expected}");
            };
            // The window icons of the sample's table are 72 px wide.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    let mut next = crate::settings::current();
                    next.table_style = crate::settings::TableStyle::Grid;
                    s.open_settings(Some(PageId::Reading), w, cx);
                    s.apply_settings(next, w, cx);
                });
            });
            close(&widths(vcx), 72.0);

            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.select_settings_page(PageId::Appearance, w, cx));
            });
            let widths = widths(vcx);
            let pic_w = f32::from(vcx.debug_bounds("settings-preview").expect("preview").size.width);
            close(&widths, 72.0 * pic_w / layout::SIDEBAR_BREAK_WIDE);
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn preview_stays_pinned_while_scrolling_and_hides_on_low_dialog() {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, size};
        with_test_shell("pin-scroll", |shell, vcx| {
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| s.open_settings(Some(PageId::Reading), w, cx));
            });
            settle(vcx);
            let pic_before = vcx.debug_bounds("settings-preview").expect("preview before");

            // Scrolling rows to the end leaves the preview where it is.
            vcx.update(|_, cx| {
                let panel = shell.read(cx).settings_panel.as_ref().unwrap();
                let max_y = panel.pane_scroll.max_offset().y;
                panel.pane_scroll.set_offset(point(px(0.0), -max_y));
            });
            settle(vcx);
            assert_eq!(vcx.debug_bounds("settings-preview"), Some(pic_before));

            // Reset scroll to top and verify wheel over the preview scrolls the rows.
            vcx.update(|_, cx| {
                let panel = shell.read(cx).settings_panel.as_ref().unwrap();
                panel.pane_scroll.set_offset(point(px(0.0), px(0.0)));
            });
            settle(vcx);
            vcx.simulate_mouse_move(pic_before.center(), None, Modifiers::none());
            vcx.simulate_event(ScrollEvent {
                position: pic_before.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
                ..Default::default()
            });
            settle(vcx);
            let scrolled_y = vcx.update(|_, cx| {
                shell.read(cx).settings_panel.as_ref().unwrap().pane_scroll.offset().y
            });
            assert!(scrolled_y < px(0.0), "wheel over preview should scroll rows: {scrolled_y:?}");

            // Focused row below the fold scrolls into view strictly under the preview.
            vcx.update(|w, cx| {
                shell.update(cx, |s, cx| {
                    s.pick_settings_search_hit(PageId::Reading, "smooth-scroll", w, cx);
                });
            });
            settle(vcx);
            vcx.update(|_, cx| {
                let panel = shell.read(cx).settings_panel.as_ref().unwrap();
                let pane = panel.pane_bounds.borrow().unwrap();
                let row = panel.row_bounds.borrow()["smooth-scroll"];
                assert!(row.top() >= pic_before.bottom() - px(0.5), "{row:?} vs {pic_before:?}");
                assert!(row.top() >= pane.top() && row.bottom() <= pane.bottom(), "{row:?} in {pane:?}");
            });

            // Low dialog omits the preview; restoring height brings it back.
            vcx.simulate_resize(size(px(800.0), px(420.0)));
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview").is_none());

            vcx.simulate_resize(size(px(1280.0), px(800.0)));
            settle(vcx);
            assert!(vcx.debug_bounds("settings-preview").is_some());
        });
    }
}
