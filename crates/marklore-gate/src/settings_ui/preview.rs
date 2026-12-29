use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, CursorStyle, Entity, MouseButton, Window, canvas, container_query, div, px};
use marklore_core::breadcrumb::{BreadcrumbData, ChildInput, FolderInput, IndexEntry, RootInput, SegmentKind};
use marklore_core::doc::Document;
use marklore_core::edit::TextPath;
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::i18n::{Lang, lang, t};
use marklore_core::model::{Block, RawKind};
use marklore_core::showcase::{SHOWCASE_ROOT_INDEX, ShowcaseLang};

use crate::blockdraw::{DrawCtx, render_block};
use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::images::{ImageContext, ImageStore};
use crate::linkpreview::PreviewHost;
use crate::modes::Mode;
use crate::settings::{ColumnWidth, LayoutChange, Settings, wide_column_in};
use crate::shell_style::{
    UiScale, breadcrumb, layout, outline, radius, sidebar, space, tabs, ui_font, ui_scale_for,
};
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

impl ReadingPreviewTarget {
    /// What shows `change` best; `None` when it changes nothing the reading page draws.
    fn for_change(change: LayoutChange) -> Option<Self> {
        if change.code {
            Some(Self::Code)
        } else if change.table {
            Some(Self::Table)
        } else if change.text {
            Some(Self::Prose)
        } else if change.column {
            Some(Self::ColumnWidth)
        } else {
            None
        }
    }
}

/// The picture above the rows of a settings page. A view of its own, drawn
/// `cached`: the rows scroll under it without drawing it anew.
pub(super) struct SettingsPicture {
    /// The pictures of the sample note; loading one wakes this view.
    images: Entity<ImageStore>,
    /// The shell's text style, which `set_style` keeps in step.
    style: TextStyle,
    page: PageId,
    target: ReadingPreviewTarget,
    #[cfg(all(test, feature = "shot"))]
    draws: usize,
}

impl SettingsPicture {
    pub(super) fn new(page: PageId, style: TextStyle, cx: &mut Context<Self>) -> Self {
        let view = cx.entity_id();
        Self {
            images: ImageStore::new_for_preview_view(view, cx),
            style,
            page,
            target: ReadingPreviewTarget::default(),
            #[cfg(all(test, feature = "shot"))]
            draws: 0,
        }
    }

    /// Opening a page shows its start.
    pub(super) fn show_page(&mut self, page: PageId, cx: &mut Context<Self>) {
        self.page = page;
        self.show_text(cx);
    }

    pub(super) fn show_text(&mut self, cx: &mut Context<Self>) {
        self.target = ReadingPreviewTarget::default();
        cx.notify();
    }

    /// The settings changed, in a note's layout by `change`: shows what that acts on.
    pub(super) fn show_change(&mut self, change: LayoutChange, cx: &mut Context<Self>) {
        self.target = ReadingPreviewTarget::for_change(change).unwrap_or(self.target);
        cx.notify();
    }

    pub(super) fn set_style(&mut self, style: TextStyle, cx: &mut Context<Self>) {
        self.style = style;
        cx.notify();
    }
}

impl Render for SettingsPicture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "shot"))]
        {
            self.draws += 1;
        }
        let p = crate::theme::palette();
        let images = self.images.clone();
        let painted = self.images.clone();
        let style = self.style.clone();
        let (page, target) = (self.page, self.target);
        div()
            .relative()
            .w_full()
            .h(px(layout::SETTINGS_PREVIEW_H))
            .rounded(px(radius::MD))
            .overflow_hidden()
            .bg(p.bg)
            .debug_selector(|| "settings-preview".into())
            .child(container_query(move |size, window, cx| {
                images.read(cx).begin_paint_frame(u64::from(window.scale_factor().to_bits()));
                let sample = sample_for(lang());
                let s = crate::settings::current();
                let pic_w = f32::from(size.width);
                if page != PageId::Reading {
                    render_scaled_window(&sample, &s, &style, &images, pic_w, layout::SIDEBAR_BREAK_WIDE, window, cx)
                } else if target == ReadingPreviewTarget::ColumnWidth {
                    // The setting is the width of the narrow column.
                    let narrow = Settings { wide: false, ..s };
                    let virtual_w = column_width_virtual_w(&narrow);
                    render_scaled_window(&sample, &narrow, &style, &images, pic_w, virtual_w, window, cx)
                } else {
                    render_corner(&sample, target, &style, &images, pic_w, window)
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, _, cx| {
                        let dropped = painted.read(cx).finish_paint_frame(0, None);
                        crate::images::defer_drop_images(dropped, cx);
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
    }
}

#[derive(Clone, Debug)]
struct TreeRowSample {
    depth: usize,
    label: String,
    /// Whether the entries under it are shown; `None` for a row without an arrow.
    open: Option<bool>,
    active: bool,
}

struct PreviewSample {
    note_rel: String,
    doc: Document,
    footnotes: Arc<FootnoteIndex>,
    formulas: Formulas,
    prose_blocks: Vec<usize>,
    /// Every table of the note, then the code. The first table is a narrow one:
    /// it lies in the corner whole, and its width shows.
    table_blocks: Vec<usize>,
    code_blocks: Vec<usize>,
    table_block_ix: Option<usize>,
    code_block_ix: Option<usize>,
    /// The heading the picture starts at.
    active_heading: Option<TextPath>,
    tree_rows: Vec<TreeRowSample>,
    breadcrumb: Option<BreadcrumbData>,
    /// The tabs of the sample note and of a second note in its folder.
    tab_names: [String; 2],
}

thread_local! {
    static SAMPLES: RefCell<[Option<Rc<PreviewSample>>; 2]> = const { RefCell::new([None, None]) };
}

pub(super) fn has_preview(page: PageId) -> bool {
    matches!(
        page,
        PageId::Appearance | PageId::Reading | PageId::Editing | PageId::Navigation
    )
}

/// Whether a dialog `inner_h` high inside its border has as much room for the
/// rows as the picture above them takes.
pub(super) fn preview_fits(inner_h: f32, ui: UiScale) -> bool {
    let pic_h = layout::SETTINGS_PREVIEW_H;
    let header_chrome = ui.settings_header_h
        + space::S5
        + ui.md.line_height
        + space::S2
        + space::S3;
    inner_h - header_chrome - pic_h >= pic_h
}

pub(super) fn column_width_virtual_w(s: &Settings) -> f32 {
    let note_size = s.body_size as f32;
    let max_col = ColumnWidth::ALL
        .into_iter()
        .map(|cw| {
            Settings {
                column_width: cw,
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

fn heading_title(text: &str) -> Option<String> {
    marklore_core::treeops::leading_heading(text).map(|h| h.title)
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

/// The folder and the name of the sample note.
fn sample_note(sl: ShowcaseLang) -> (&'static str, &'static str) {
    match sl {
        ShowcaseLang::Zh => ("02-理工与排版", "傅里叶分析.md"), // i18n-ignore
        ShowcaseLang::En => ("02-Science and Typesetting", "Fourier Analysis.md"),
    }
}

/// What of the shipped path `rel` lies under `folder`; the root is "".
fn below<'a>(rel: &'a str, folder: &str) -> Option<&'a str> {
    if folder.is_empty() {
        Some(rel)
    } else {
        rel.strip_prefix(folder)?.strip_prefix('/')
    }
}

fn index_rel(folder: &str) -> String {
    if folder.is_empty() {
        SHOWCASE_ROOT_INDEX.to_string()
    } else {
        format!("{folder}/{SHOWCASE_ROOT_INDEX}")
    }
}

/// The sample note with its pictures written into it: it has no folder to read them from.
fn note_with_pictures(assets: &[(&str, &[u8])], folder: &str, name: &str) -> String {
    let mut text = asset_text(assets, &format!("{folder}/{name}")).to_string();
    for (path, bytes) in assets.iter().filter(|(path, _)| path.ends_with(".svg")) {
        if let Some(rel) = below(path, folder) {
            let data = marklore_core::export::base64_encode(bytes);
            text = text.replace(&format!("]({rel})"), &format!("](data:image/svg+xml;base64,{data})"));
        }
    }
    text
}

/// A shipped folder as the path line reads one from the disk; the notes lie in `base`.
fn sample_folder(base: &Path, assets: &[(&str, &[u8])], folder: &str) -> FolderInput {
    let path = if folder.is_empty() { base.to_path_buf() } else { base.join(folder) };
    let index_of = |folder: &str| asset_text(assets, &index_rel(folder)).to_string();
    let mut children: Vec<ChildInput> = Vec::new();
    for (rel, bytes) in assets {
        let Some(inner) = below(rel, folder) else {
            continue;
        };
        let (name, directory) = match inner.split_once('/') {
            Some((name, _)) => (name, true),
            None => (inner, false),
        };
        if children.iter().any(|c| c.name == name)
            || !(directory || marklore_core::library::is_note_path(Path::new(name)))
        {
            continue;
        }
        let (title, index_text) = if directory {
            let dir_rel = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
            let index = Some(index_of(&dir_rel)).filter(|text| !text.is_empty());
            (index.as_deref().and_then(heading_title), index)
        } else {
            (std::str::from_utf8(bytes).ok().and_then(heading_title), None)
        };
        children.push(ChildInput {
            name: name.to_string(),
            path: path.join(name),
            directory,
            title,
            index_name: index_text.is_some().then(|| SHOWCASE_ROOT_INDEX.to_string()),
            index_text,
        });
    }
    let index_text = index_of(folder);
    FolderInput {
        name: marklore_core::library::path_display_name(&path),
        path,
        title: heading_title(&index_text),
        index_name: Some(SHOWCASE_ROOT_INDEX.to_string()),
        index_text: Some(index_text),
        children,
    }
}

fn build_sample(sl: ShowcaseLang) -> PreviewSample {
    let assets = sl.assets();
    let (folder, note_name) = sample_note(sl);
    let note_src = note_with_pictures(assets, folder, note_name);

    let base = Path::new(sl.folder_name());
    let chain = [sample_folder(base, assets, ""), sample_folder(base, assets, folder)];
    let title_of = |folder: &FolderInput| folder.title.clone().unwrap_or_else(|| folder.name.clone());
    let entries_of = |folder: &FolderInput| {
        marklore_core::breadcrumb::parse_folder_index(folder.index_text.as_deref().unwrap_or(""))
    };
    let folder_title = title_of(&chain[1]);
    let note_title = heading_title(&note_src).unwrap_or_default();
    let folder_entries = entries_of(&chain[1]);

    let mut tree_rows = vec![TreeRowSample {
        depth: 0,
        label: title_of(&chain[0]),
        open: Some(true),
        active: false,
    }];
    let arrow = |directory: bool, has_pages: bool, open: bool| {
        crate::indexrow::entry_expandable(directory, has_pages).then_some(open)
    };
    for entry in entries_of(&chain[0]) {
        let is_active_folder = entry.text == folder_title;
        tree_rows.push(TreeRowSample {
            depth: 1,
            open: arrow(entry.href.ends_with(SHOWCASE_ROOT_INDEX), false, is_active_folder),
            label: entry.text,
            active: false,
        });
        if is_active_folder {
            for (ix, child) in folder_entries.iter().enumerate() {
                let depth = entry_depth(&folder_entries, ix);
                let next = (ix + 1 < folder_entries.len()).then(|| entry_depth(&folder_entries, ix + 1));
                tree_rows.push(TreeRowSample {
                    depth: 2 + depth,
                    label: child.text.clone(),
                    open: arrow(false, crate::indexrow::has_pages(depth, next), true),
                    active: child.text == note_title,
                });
            }
        }
    }

    let second_note = chain[1]
        .children
        .iter()
        .find(|c| !c.directory && c.name != SHOWCASE_ROOT_INDEX && c.name != note_name)
        .map_or(note_name, |c| c.name.as_str());
    let tab_names = [note_name, second_note].map(|name| crate::tabbar_ext::note_tab_name(Path::new(name)));

    let root = RootInput {
        name: chain[0].name.clone(),
        path: chain[0].path.clone(),
        title: chain[0].title.clone(),
        index_name: chain[0].index_name.clone(),
        index_text: chain[0].index_text.clone(),
    };
    let breadcrumb = marklore_core::breadcrumb::build_breadcrumb(
        SegmentKind::Note,
        &chain[1].path.join(note_name),
        Some(&note_title),
        None,
        &[root],
        &chain,
    );

    let doc = Document::open(&note_src);
    let footnotes = Arc::new(FootnoteIndex::build(&doc));

    let tables: Vec<usize> = (0..doc.blocks.len())
        .filter(|&i| matches!(doc.blocks[i].block, Block::Raw { kind: RawKind::Table, .. }))
        .collect();
    // The picture of the note starts at the section of the last table, the one with pictures.
    let table_ix = tables.last().copied();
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

    PreviewSample {
        note_rel: format!("{folder}/{note_name}"),
        doc,
        footnotes,
        formulas: Formulas::default(),
        prose_blocks: [heading_ix, para_ix, table_ix, code_ix].into_iter().flatten().collect(),
        table_blocks: tables.iter().copied().chain(code_ix).collect(),
        code_blocks: code_ix.into_iter().collect(),
        table_block_ix: tables.first().copied(),
        code_block_ix: code_ix,
        active_heading: heading_ix.map(TextPath::top),
        tree_rows,
        breadcrumb,
        tab_names,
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
    images: &Entity<ImageStore>,
    col_w: f32,
    window: &mut Window,
) -> AnyElement {
    let ed_weak = gpui::WeakEntity::<Editor>::new_invalid();
    let note_path = Path::new(&sample.note_rel);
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
        let images =
            ImageContext::for_note(images.clone(), note_path.into(), None, block_ix, layout::SETTINGS_PREVIEW_H);
        let host = PreviewHost::new(
            &sample.doc,
            &sample.formulas,
            note_path,
            &ed_weak,
            Some(&images),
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
    images: &Entity<ImageStore>,
    pic_w: f32,
    virtual_w: f32,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let k = (pic_w / virtual_w.max(1.0)).max(0.01);
    let sc = move |v: f32| px(v * k);
    let note_style = TextStyle { size: style.size * k, page_scale: k, ..style.clone() };
    let ui = ui_scale_for(s.ui_size);
    let p = crate::theme::palette();
    let nc = crate::theme::nav_chrome();
    let bar_gap = tabs::bar_gap(virtual_w);
    let bar_pad = tabs::bar_padding(virtual_w);

    let icon_btn = |ic: Icon, color: gpui::Hsla| {
        div()
            .size(sc(ui.row_h))
            .flex_none()
            .rounded(sc(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .child(icons::icon(ic, icons::STANDARD_GLYPH * k, color).flex_none())
    };
    let bar_btn = |ic: Icon, on: bool| {
        let (ink, ground) = icons::topbar_look(ic, on);
        icon_btn(ic, ink)
            .when_some(ground, |d, ground| d.bg(ground))
            .when(ic == Icon::Width, |d| d.debug_selector(|| "settings-preview-width".into()))
    };

    let tab_item = |name: &str, active: bool| {
        let name = name.to_string();
        div()
            .w(sc(tabs::BASIS))
            .min_w(sc(tabs::min_width(active, virtual_w)))
            .flex_initial()
            .h(sc(ui.control_h))
            .rounded(sc(tabs::RADIUS))
            .overflow_hidden()
            .border_1()
            .border_color(if active { p.line } else { p.ink.opacity(0.) })
            .bg(if active { p.tab_active } else { p.tab_inactive })
            .text_color(if active { p.ink } else { p.muted })
            .text_size(sc(ui.sm.size))
            .line_height(sc(ui.sm.line_height))
            .font_weight(if active { tabs::ACTIVE_WEIGHT } else { tabs::LABEL_WEIGHT })
            .child(container_query(move |size, _, _| {
                let width = f32::from(size.width) / k;
                let narrow = width <= tabs::NARROW;
                let (left, right) = crate::tabs::label_pads(width);
                let face = crate::tabs::tab_face_spec(None, &name, false, false, width);
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .pl(sc(left))
                            .pr(sc(right))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .when(!narrow, |d| d.text_ellipsis())
                                    .children(face.text),
                            ),
                    )
                    // The room of the close button, which the picture leaves out.
                    .when(!narrow, |d| {
                        d.child(div().size(sc(tabs::CLOSE)).mr(sc(tabs::CLOSE_MARGIN)).flex_none())
                    })
            }))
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
                .child(bar_btn(Icon::Open, false))
                .child(bar_btn(Icon::Save, false))
                .child(bar_btn(Icon::Export, false)),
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
                .child(tab_item(&sample.tab_names[0], true))
                .child(tab_item(&sample.tab_names[1], false))
                .child(icon_btn(Icon::Plus, p.muted))
                .child(div().flex_1().min_w(sc(tabs::SPACER_MIN))),
        )
        .child(mode_switch)
        .child(
            div()
                .w(px(tabs::BORDER))
                .h(sc(tabs::RULE_HEIGHT))
                .mx(sc(tabs::RULE_MARGIN))
                .flex_none()
                .bg(p.line),
        )
        .child(bar_btn(Icon::Width, s.wide))
        .child(bar_btn(Icon::Theme, false))
        .child(bar_btn(Icon::Settings, false));

    let sides = crate::shell::dock_sides(s.library_placement, true, s.outline_placement, true);
    let dock_w = sidebar::width(virtual_w);

    let dock_panel = |title: &'static str, right_side: bool| {
        // The picture leaves the panel buttons in the window's corners out.
        let (left, right) = crate::shell_style::sidebar_header_insets(right_side, 0, ui);
        div()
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
                    .pl(sc(left))
                    .pr(sc(right))
                    .gap(sc(ui.header_tracking))
                    .text_size(sc(ui.xs.size))
                    .line_height(sc(ui.xs.line_height))
                    .font_weight(sidebar::HEADER_WEIGHT)
                    .text_color(p.muted)
                    .children(crate::shell_style::header_pieces(title)),
            )
    };
    let row_label = |label: String, ink: gpui::Hsla| {
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(sc(ui.sm.size))
            .line_height(sc(ui.sm.line_height))
            .font_weight(sidebar::ROW_WEIGHT)
            .text_color(ink)
            .child(label)
    };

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
            let mut list = div().flex_1().min_h_0().w_full().overflow_hidden().flex().flex_col();
            for row in &sample.tree_rows {
                let chevron = row.open.map(|open| if open { Icon::ChevronDown } else { Icon::ChevronRight });
                list = list.child(
                    div()
                        .w_full()
                        .h(sc(ui.row_h))
                        .flex_none()
                        .pl(sc(crate::indexrow::indent_px(row.depth) + sidebar::ROW_LEFT))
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
                        .child(row_label(row.label.clone(), if row.active { p.accent } else { p.ink })),
                );
            }
            dock = dock.child(
                dock_panel(t("笔记库"), right_side)
                    .debug_selector(|| "settings-preview-library".into())
                    .child(list),
            );
        }

        if side.outline {
            let items = marklore_core::outline::extract_outline_with_anchors(
                &sample.doc,
                s.outline_anchors.to_core(),
                &HashMap::new(),
            );
            let nested = crate::outline::is_nested(&items);
            let mut list = div().flex_1().min_h_0().w_full().overflow_hidden().flex().flex_col();
            for item in items {
                let active = !item.is_anchor && Some(&item.path) == sample.active_heading.as_ref();
                let ink = crate::outline::row_ink(&item, active, nested);
                let indent = crate::indexrow::indent_steps_px(
                    item.depth,
                    outline::INDENT_BASE,
                    outline::INDENT_STEP,
                    outline::INDENT_STEP,
                );
                list = list.child(
                    div()
                        .w_full()
                        .h(sc(ui.row_h))
                        .flex_none()
                        .pl(sc(indent))
                        .pr(sc(outline::ROW_RIGHT))
                        .rounded(sc(sidebar::RADIUS))
                        .flex()
                        .items_center()
                        .gap(sc(space::S1))
                        .when(active, |d| d.bg(p.hover))
                        .when(item.is_anchor, |d| {
                            d.child(crate::outline::anchor_mark(ui.xs.size * k).text_color(ink))
                        })
                        .child(row_label(item.label, ink)),
                );
            }
            dock = dock.child(
                dock_panel(t("大纲"), right_side)
                    .debug_selector(|| "settings-preview-outline".into())
                    .when(side.library, |d| d.border_t_1().border_color(p.line))
                    .child(list),
            );
        }

        Some(dock.into_any_element())
    };

    let left_w = if sides[0].is_empty() { 0.0 } else { dock_w };
    let right_w = if sides[1].is_empty() { 0.0 } else { dock_w };
    let pane_col_w = wide_column_in(virtual_w - left_w - right_w);
    let real_col_w = s.column_width_in(s.body_size as f32, pane_col_w).min(pane_col_w);
    let scaled_col_w = real_col_w * k;

    let path_line = sample.breadcrumb.as_ref().filter(|_| s.show_breadcrumb);
    let breadcrumb_bar = path_line.map(|data| {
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
        let seps = crate::breadcrumb::segment_separators(&data.segments);
        for (ix, (seg, sep)) in data.segments.iter().zip(seps).enumerate() {
            let (left, right, ink) = crate::breadcrumb::segment_look(ix, seg.clickable);
            row = row.child(
                div()
                    .flex_initial()
                    .min_w_0()
                    .max_w(sc(breadcrumb::ITEM_MAX_W))
                    .pl(sc(left))
                    .pr(sc(right))
                    .when(ix == 0 && seg.clickable, |d| d.ml(sc(-left)))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(ink)
                    .child(seg.name.clone()),
            );
            if sep != crate::breadcrumb::SeparatorKind::None {
                let look = sep.look();
                row = row.child(
                    div()
                        .w(sc(look.width))
                        .mx(sc(look.margin))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(look.opacity)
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
    images: &Entity<ImageStore>,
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
        .child(render_note_blocks(sample, indices, style, images, col_w, window))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{CodeFont, LibraryPlacement, OutlinePlacement, TableStyle, TableWidth};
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
            for wide in [false, true] {
                let s = Settings { body_size, wide, ..Settings::default() };
                let vw = column_width_virtual_w(&s);
                let inner = vw - 2.0 * sidebar::WIDTH_DEFAULT - 2.0 * layout::NOTE_PAD_X;
                let widths = ColumnWidth::ALL.map(|column_width| {
                    Settings { column_width, ..s.clone() }.narrow_column_width_px(body_size as f32)
                });
                assert!(vw >= layout::SIDEBAR_BREAK_WIDE);
                assert!(widths.iter().all(|&w| w <= inner), "body={body_size}: {widths:?} in {inner}");
                assert!(
                    widths[0] != widths[1] && widths[1] != widths[2] && widths[0] != widths[2],
                    "body={body_size}: {widths:?}"
                );
            }
        }
    }

    fn outline_labels(doc: &Document) -> Vec<String> {
        let anchors = Settings::default().outline_anchors.to_core();
        marklore_core::outline::extract_outline_with_anchors(doc, anchors, &HashMap::new())
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    #[test]
    fn the_sample_shows_the_shipped_note_of_its_language_in_its_place() {
        use crate::breadcrumb::{SeparatorKind, segment_separators};
        let mut titles = Vec::new();
        for (ui_lang, sl) in [(Lang::Zh, ShowcaseLang::Zh), (Lang::En, ShowcaseLang::En)] {
            let sample = sample_for(ui_lang);
            let assets = sl.assets();
            let (folder, name) = sample_note(sl);
            let title_at = |rel: &str| heading_title(asset_text(assets, rel)).expect("a title");

            // The note.
            assert_eq!(sample.note_rel, format!("{folder}/{name}"));
            let source = asset_text(assets, &sample.note_rel);
            assert!(!source.is_empty(), "{} is not shipped", sample.note_rel);
            assert_eq!(outline_labels(&sample.doc), outline_labels(&Document::open(source)));
            let block = |ix: Option<usize>| &sample.doc.blocks[ix.expect("a block")].block;
            assert!(matches!(block(sample.table_block_ix), Block::Raw { kind: RawKind::Table, .. }));
            assert!(matches!(block(sample.code_block_ix), Block::Raw { kind: RawKind::Code, .. }));
            assert_eq!(sample.active_heading, sample.prose_blocks.first().map(|&ix| TextPath::top(ix)));
            assert!(matches!(block(sample.prose_blocks.first().copied()), Block::Heading { .. }));

            // The tree: every entry has an arrow just when something lies under it.
            let root_title = title_at(SHOWCASE_ROOT_INDEX);
            let folder_title = title_at(&index_rel(folder));
            let note_title = title_at(&sample.note_rel);
            let rows = &sample.tree_rows;
            assert_eq!((rows[0].depth, &rows[0].label), (0, &root_title));
            for (ix, row) in rows.iter().enumerate() {
                let shows_more = rows.get(ix + 1).is_some_and(|next| next.depth > row.depth);
                assert_eq!(row.open == Some(true), shows_more, "{row:?}");
                assert!(ix == 0 || row.depth <= rows[ix - 1].depth + 1, "{row:?}");
            }
            let folders: Vec<String> = assets
                .iter()
                .filter(|(rel, _)| rel.matches('/').count() == 1 && rel.ends_with(&format!("/{SHOWCASE_ROOT_INDEX}")))
                .map(|(rel, _)| title_at(rel))
                .collect();
            assert!(folders.len() > 1);
            for title in &folders {
                let row = rows.iter().find(|r| r.depth == 1 && &r.label == title).expect("a folder");
                assert_eq!(row.open, Some(title == &folder_title), "{row:?}");
            }
            let at = rows.iter().position(|r| r.active).expect("the note in the tree");
            assert_eq!((rows[at].depth, &rows[at].label, rows[at].open), (2, &note_title, Some(true)));
            let parent = rows[..at].iter().rfind(|r| r.depth < rows[at].depth).expect("its folder");
            assert_eq!(parent.label, folder_title);
            assert_eq!(rows[at + 1].depth, rows[at].depth + 1);
            assert!(rows.iter().any(|r| r.depth == 2 && r.open.is_none()), "a note without pages has no arrow");

            // The path line: one library, other folders beside this one, other notes beside this one.
            let data = sample.breadcrumb.as_ref().expect("a path line");
            let names: Vec<&str> = data.segments.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(names, [&root_title, &folder_title, &note_title]);
            assert_eq!(
                segment_separators(&data.segments),
                [SeparatorKind::Static, SeparatorKind::Button(1), SeparatorKind::Button(2)]
            );

            assert_eq!(sample.tab_names[0], crate::tabbar_ext::note_tab_name(Path::new(name)));
            assert_ne!(sample.tab_names[0], sample.tab_names[1]);
            titles.push((root_title, folder_title, note_title));
        }
        assert!(titles[0].0 != titles[1].0 && titles[0].1 != titles[1].1 && titles[0].2 != titles[1].2, "{titles:?}");
    }

    #[test]
    fn the_sample_note_carries_its_own_pictures() {
        fn targets(text: &str) -> Vec<&str> {
            text.split("](").skip(1).filter_map(|rest| rest.split(')').next()).collect()
        }
        for sl in [ShowcaseLang::Zh, ShowcaseLang::En] {
            let assets = sl.assets();
            let (folder, name) = sample_note(sl);
            let source = asset_text(assets, &format!("{folder}/{name}"));
            let text = note_with_pictures(assets, folder, name);
            let (before, after) = (targets(source), targets(&text));
            assert_eq!(before.len(), after.len());
            let mut pictures = 0;
            for (was, is) in before.into_iter().zip(after) {
                if !was.ends_with(".svg") {
                    assert_eq!(was, is);
                    continue;
                }
                let rel = format!("{folder}/{was}");
                let (_, bytes) = assets.iter().find(|(path, _)| *path == rel).expect("a shipped picture");
                let data = marklore_core::export::base64_encode(bytes);
                assert_eq!(is, format!("data:image/svg+xml;base64,{data}"), "{rel}");
                pictures += 1;
            }
            assert!(pictures > 1, "{name}");
        }
    }

    #[test]
    fn a_change_is_shown_where_it_acts() {
        let target = |edit: &dyn Fn(&mut Settings)| {
            let base = Settings::default();
            let mut next = base.clone();
            edit(&mut next);
            assert_ne!(base, next);
            ReadingPreviewTarget::for_change(LayoutChange::between(&base, &next))
        };
        assert_eq!(target(&|s| s.code_font = CodeFont::Maple), Some(ReadingPreviewTarget::Code));
        assert_eq!(target(&|s| s.table_style = TableStyle::Grid), Some(ReadingPreviewTarget::Table));
        assert_eq!(target(&|s| s.table_width = TableWidth::Full), Some(ReadingPreviewTarget::Table));
        assert_eq!(target(&|s| s.body_size = 24), Some(ReadingPreviewTarget::Prose));
        assert_eq!(target(&|s| s.column_width = ColumnWidth::Measure), Some(ReadingPreviewTarget::ColumnWidth));
        assert_eq!(target(&|s| s.ui_size = 16), None);
        assert_eq!(target(&|s| s.wide = true), None);
        assert_eq!(target(&|s| s.theme = crate::theme::Theme::Dark), None);
    }

    #[cfg(feature = "shot")]
    mod drawn {
        use super::*;
        use crate::blockdraw::painted::{self, PaintedText};
        use crate::settings_ui::focus::{FocusTarget, apply_focus_target};
        use crate::shell::Shell;
        use crate::shell_style::elevation;
        use crate::theme::Theme;
        use gpui::{Bounds, Modifiers, Pixels, Point, ScrollDelta, ScrollEvent, VisualTestContext, point, size};
        use marklore_core::i18n::set_lang;
        use marklore_core::model::Inline;

        fn with_test_shell(name: &str, f: impl FnOnce(Entity<Shell>, &mut VisualTestContext)) {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| {
                cx.set_reduce_motion(true);
                crate::settings::set(Settings::default());
                crate::theme::set(Theme::Light);
                set_lang(Lang::Zh);
                crate::editor::bind_keys(cx);
                crate::find::bind_keys(cx);
            });
            let style = crate::initial_text_style(&crate::settings::current());
            let settings_path = std::env::temp_dir().join(format!(
                "marklore-settings-preview-{name}-{}.cfg",
                std::process::id()
            ));
            let (shell, vcx) = cx.add_window_view(move |window, cx| {
                Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
            });
            vcx.simulate_resize(size(px(1280.0), px(800.0)));
            vcx.run_until_parked();
            f(shell, vcx);
        }

        fn settle(vcx: &mut VisualTestContext) {
            for _ in 0..3 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
        }

        fn open(shell: &Entity<Shell>, page: PageId, vcx: &mut VisualTestContext) {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_settings(Some(page), w, cx)));
            settle(vcx);
        }

        fn select(shell: &Entity<Shell>, page: PageId, vcx: &mut VisualTestContext) {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.select_settings_page(page, w, cx)));
            settle(vcx);
        }

        fn change(shell: &Entity<Shell>, vcx: &mut VisualTestContext, edit: impl FnOnce(&mut Settings)) {
            let mut next = crate::settings::current();
            edit(&mut next);
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.apply_settings(next, w, cx)));
            settle(vcx);
        }

        fn search(shell: &Entity<Shell>, text: &str, vcx: &mut VisualTestContext) {
            vcx.update(|_, cx| {
                shell.update(cx, |s, cx| {
                    s.settings_search.update(cx, |f, cx| f.set_text(text, cx));
                    s.on_settings_search_change(cx);
                });
            });
            settle(vcx);
        }

        fn picture(shell: &Entity<Shell>, cx: &App) -> Entity<SettingsPicture> {
            shell.read(cx).settings_panel.as_ref().unwrap().picture.clone().unwrap()
        }

        fn bounds(selector: &'static str, vcx: &mut VisualTestContext) -> Bounds<Pixels> {
            vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn"))
        }

        /// The texts of the sample note as they are painted now.
        fn texts(vcx: &mut VisualTestContext) -> HashMap<TextPath, PaintedText> {
            painted::take();
            settle(vcx);
            painted::take()
        }

        fn top_text(texts: &HashMap<TextPath, PaintedText>, block: Option<usize>) -> &PaintedText {
            &texts[&TextPath::top(block.expect("a block"))]
        }

        fn near(a: f32, b: f32) -> bool {
            (a - b).abs() <= 1.0
        }

        /// What the picture of the reading page shows first.
        fn shown(vcx: &mut VisualTestContext) -> ReadingPreviewTarget {
            let texts = texts(vcx);
            if vcx.debug_bounds("settings-preview-window").is_some() {
                return ReadingPreviewTarget::ColumnWidth;
            }
            let corner = bounds("settings-preview-corner", vcx);
            let (first, _) = texts
                .iter()
                .filter(|(_, text)| text.bounds.intersects(&corner))
                .min_by(|(_, a), (_, b)| f32::from(a.bounds.top()).total_cmp(&f32::from(b.bounds.top())))
                .expect("a text in the corner");
            let sample = sample_for(lang());
            let first = Some(first.block);
            if first == sample.table_block_ix {
                ReadingPreviewTarget::Table
            } else if first == sample.code_block_ix {
                ReadingPreviewTarget::Code
            } else {
                assert_eq!(first, sample.prose_blocks.first().copied());
                ReadingPreviewTarget::Prose
            }
        }

        #[test]
        fn preview_presence_and_absence_across_pages_and_search() {
            with_test_shell("presence", |shell, vcx| {
                for page in [PageId::Appearance, PageId::Reading, PageId::Editing, PageId::Navigation] {
                    open(&shell, page, vcx);
                    let b = bounds("settings-preview", vcx);
                    assert!((f32::from(b.size.height) - layout::SETTINGS_PREVIEW_H).abs() <= 0.5, "{page:?}: {b:?}");
                }
                for page in [PageId::Ai, PageId::System, PageId::Shortcuts] {
                    select(&shell, page, vcx);
                    assert!(vcx.debug_bounds("settings-preview").is_none(), "{page:?}");
                }
                select(&shell, PageId::Appearance, vcx);
                search(&shell, "theme", vcx);
                assert!(vcx.debug_bounds("settings-preview").is_none(), "search hides preview");
            });
        }

        #[test]
        fn the_picture_has_the_room_inside_the_border_of_the_dialog() {
            with_test_shell("border", |shell, vcx| {
                open(&shell, PageId::Appearance, vcx);
                for theme in [Theme::Light, Theme::Dark] {
                    change(&shell, vcx, |s| s.theme = theme);
                    let border = elevation::depth(elevation::Elevation::L3, theme).border_px;
                    assert_eq!(border > 0.0, theme == Theme::Dark);
                    let ui = ui_scale_for(crate::settings::current().ui_size);
                    // The lowest dialog that would have room for the picture without a border.
                    let low = (layout::SETTINGS_MIN_H as u32..=layout::SETTINGS_H as u32)
                        .map(|h| h as f32)
                        .find(|&h| preview_fits(h, ui))
                        .expect("a height with room for the picture");
                    for (dialog_h, fits) in [(low - 1.0, false), (low, border == 0.0), (low + 2.0 * border, true)] {
                        vcx.simulate_resize(size(px(1280.0), px(dialog_h + 2.0 * space::S6)));
                        settle(vcx);
                        let dialog = bounds("settings-dialog", vcx);
                        assert_eq!(dialog.size.height, px(dialog_h));
                        let pic = vcx.debug_bounds("settings-preview");
                        assert_eq!(pic.is_some(), fits, "{theme:?} {dialog_h}");
                        let Some(pic) = pic else {
                            continue;
                        };
                        let pane = vcx.update(|_, cx| {
                            shell.read(cx).settings_panel.as_ref().unwrap().pane_bounds.borrow().unwrap()
                        });
                        assert!(pane.size.height >= pic.size.height - px(0.5), "{theme:?}: {pane:?} under {pic:?}");
                        assert_eq!(pane.right(), dialog.right() - px(border));
                        assert_eq!(pic.right(), pane.right() - px(space::S5));
                        assert_eq!(pic.left(), pane.left() + px(space::S5));
                    }
                }
            });
        }

        #[test]
        fn preview_reflects_dock_positions_and_chrome_toggles() {
            with_test_shell("docks-toggles", |shell, vcx| {
                open(&shell, PageId::Appearance, vcx);

                // Both panels on the left: one column, library above outline.
                change(&shell, vcx, |s| {
                    s.library_placement = LibraryPlacement::Left;
                    s.outline_placement = OutlinePlacement::Left;
                });
                let left = bounds("settings-preview-dock-left", vcx);
                assert!(vcx.debug_bounds("settings-preview-dock-right").is_none());
                let lib = bounds("settings-preview-library", vcx);
                let out = bounds("settings-preview-outline", vcx);
                assert!((f32::from(lib.left() - left.left())).abs() <= 0.5);
                assert!((f32::from(out.left() - left.left())).abs() <= 0.5);
                assert!((f32::from(lib.size.width - out.size.width)).abs() <= 0.5);
                assert!(lib.bottom() <= out.top() + px(1.0));

                // Library hidden.
                change(&shell, vcx, |s| {
                    s.library_placement = LibraryPlacement::Hidden;
                    s.outline_placement = OutlinePlacement::Right;
                });
                assert!(vcx.debug_bounds("settings-preview-library").is_none());
                assert!(vcx.debug_bounds("settings-preview-outline").is_some());

                // Outline hidden.
                change(&shell, vcx, |s| {
                    s.library_placement = LibraryPlacement::Left;
                    s.outline_placement = OutlinePlacement::Hidden;
                });
                assert!(vcx.debug_bounds("settings-preview-library").is_some());
                assert!(vcx.debug_bounds("settings-preview-outline").is_none());

                // Both hidden.
                change(&shell, vcx, |s| {
                    s.library_placement = LibraryPlacement::Hidden;
                    s.outline_placement = OutlinePlacement::Hidden;
                });
                assert!(vcx.debug_bounds("settings-preview-dock-left").is_none());
                assert!(vcx.debug_bounds("settings-preview-dock-right").is_none());

                // Breadcrumb, source button, and history buttons follow their settings.
                assert!(vcx.debug_bounds("settings-preview-breadcrumb").is_some());
                assert!(vcx.debug_bounds("settings-preview-mode-source").is_none());
                assert!(vcx.debug_bounds("settings-preview-history").is_none());
                change(&shell, vcx, |s| {
                    s.show_breadcrumb = false;
                    s.show_source_button = true;
                    s.show_history_buttons = true;
                });
                assert!(vcx.debug_bounds("settings-preview-breadcrumb").is_none());
                assert!(vcx.debug_bounds("settings-preview-mode-source").is_some());
                assert!(vcx.debug_bounds("settings-preview-history").is_some());
            });
        }

        #[test]
        fn preview_scales_match_real_window_functions_and_ui_size() {
            with_test_shell("scales", |shell, vcx| {
                open(&shell, PageId::Appearance, vcx);
                let k = f32::from(bounds("settings-preview", vcx).size.width) / layout::SIDEBAR_BREAK_WIDE;
                let ui12 = ui_scale_for(12);
                let top12 = bounds("settings-preview-topbar", vcx);
                let left12 = bounds("settings-preview-dock-left", vcx);
                let bc12 = bounds("settings-preview-breadcrumb", vcx);
                assert!(near(top12.size.height.into(), ui12.topbar_h * k));
                assert!(near(left12.size.width.into(), sidebar::width(layout::SIDEBAR_BREAK_WIDE) * k));
                assert!(near(bc12.size.height.into(), Editor::breadcrumb_bar_height_for(ui12) * k));

                // Changing ui_size scales topbar height by the same share as the real topbar.
                change(&shell, vcx, |s| s.ui_size = 16);
                let top16 = bounds("settings-preview-topbar", vcx);
                let actual_ratio = f32::from(top16.size.height) / f32::from(top12.size.height);
                let real_ratio = ui_scale_for(16).topbar_h / ui12.topbar_h;
                assert!((actual_ratio - real_ratio).abs() <= 0.03, "{actual_ratio} vs {real_ratio}");
            });
        }

        #[test]
        fn the_picture_of_a_window_shows_the_wide_setting() {
            with_test_shell("wide", |shell, vcx| {
                open(&shell, PageId::Appearance, vcx);
                // One panel: with both, the note is too narrow in this window for the setting to show.
                change(&shell, vcx, |s| s.outline_placement = OutlinePlacement::Hidden);
                let virtual_w = layout::SIDEBAR_BREAK_WIDE;
                let filled = wide_column_in(virtual_w - sidebar::width(virtual_w));
                for ui_lang in [Lang::Zh, Lang::En] {
                    set_lang(ui_lang);
                    let mut widths = Vec::new();
                    for wide in [false, true] {
                        change(&shell, vcx, |s| s.wide = wide);
                        let s = crate::settings::current();
                        let k = f32::from(bounds("settings-preview", vcx).size.width) / virtual_w;
                        let col = f32::from(bounds("settings-preview-column", vcx).size.width);
                        let expected = s.column_width_in(s.body_size as f32, filled).min(filled) * k;
                        assert!(near(col, expected), "{ui_lang:?} {wide}: {col} vs {expected}");
                        widths.push(col);

                        // The button is pressed in as in the real window. A rounded ground is
                        // painted in several pieces, none of them outside the button.
                        let button = bounds("settings-preview-width", vcx);
                        let ground = icons::topbar_look(Icon::Width, true).1;
                        assert!(ground.is_some());
                        let pressed = vcx.update(|w, _| {
                            let sf = w.scale_factor();
                            w.painted_quads()
                                .into_iter()
                                .filter(|q| q.background.as_solid() == ground)
                                .map(|q| q.bounds.map(|v| px(v.as_f32() / sf)))
                                .filter(|b| button.contains(&b.center()))
                                .reduce(|a, b| a.union(&b))
                                .is_some_and(|all| {
                                    near(all.size.width.into(), button.size.width.into())
                                        && near(all.size.height.into(), button.size.height.into())
                                })
                        });
                        assert_eq!(pressed, wide, "{ui_lang:?}");
                    }
                    assert!(widths[1] > widths[0], "{ui_lang:?}: {widths:?}");
                }
            });
        }

        #[test]
        fn the_picture_of_the_column_width_shows_the_narrow_widths() {
            with_test_shell("columns", |shell, vcx| {
                for wide in [false, true] {
                    change(&shell, vcx, |s| s.wide = wide);
                    for ui_lang in [Lang::Zh, Lang::En] {
                        set_lang(ui_lang);
                        open(&shell, PageId::Reading, vcx);
                        // Each differs from the one before (the default is `Fixed`): a change is what brings the window up.
                        let mut widths = Vec::new();
                        for cw in [ColumnWidth::Window, ColumnWidth::Measure, ColumnWidth::Fixed] {
                            change(&shell, vcx, |s| s.column_width = cw);
                            assert!(vcx.debug_bounds("settings-preview-window").is_some());
                            let s = crate::settings::current();
                            let k = f32::from(bounds("settings-preview", vcx).size.width) / column_width_virtual_w(&s);
                            let col = f32::from(bounds("settings-preview-column", vcx).size.width);
                            let expected = s.narrow_column_width_px(s.body_size as f32) * k;
                            assert!(near(col, expected), "wide={wide} {ui_lang:?} {cw:?}: {col} vs {expected}");
                            widths.push(col);
                        }
                        assert!(widths[0] > widths[1], "{widths:?}");
                        assert!(widths[0] != widths[2] && widths[1] != widths[2], "{widths:?}");
                    }
                }
            });
        }

        #[test]
        fn the_reading_page_shows_what_was_changed_last() {
            use ReadingPreviewTarget as T;
            with_test_shell("targets", |shell, vcx| {
                open(&shell, PageId::Reading, vcx);
                assert_eq!(shown(vcx), T::Prose);
                change(&shell, vcx, |s| s.code_font = CodeFont::Maple);
                assert_eq!(shown(vcx), T::Code);
                // What the page does not show leaves the picture where it is.
                change(&shell, vcx, |s| s.ui_size = 16);
                assert_eq!(shown(vcx), T::Code);
                change(&shell, vcx, |s| s.table_style = TableStyle::Grid);
                assert_eq!(shown(vcx), T::Table);
                change(&shell, vcx, |s| {
                    s.code_font = CodeFont::JetBrains;
                    s.table_style = TableStyle::Plain;
                });
                assert_eq!(shown(vcx), T::Code);
                change(&shell, vcx, |s| s.body_size = 20);
                assert_eq!(shown(vcx), T::Prose);

                // The button that restores the layout shows the text, whatever it had to restore.
                let restore = |vcx: &mut VisualTestContext| {
                    vcx.update(|w, cx| {
                        shell.update(cx, |s, cx| {
                            let button = FocusTarget::Button("reset-typography".into());
                            apply_focus_target(s, button, Some("reset-typography"), w, cx);
                        });
                    });
                    vcx.run_until_parked();
                    vcx.simulate_keystrokes("enter");
                };
                restore(vcx);
                let restored = crate::settings::current();
                assert_eq!(restored.body_size, Settings::default().body_size);
                change(&shell, vcx, |s| s.column_width = ColumnWidth::Measure);
                assert_eq!(shown(vcx), T::ColumnWidth);
                restore(vcx);
                assert_eq!(crate::settings::current(), restored);
                assert_eq!(shown(vcx), T::Prose);
                change(&shell, vcx, |s| s.table_width = TableWidth::Full);
                assert_eq!(shown(vcx), T::Table);
                restore(vcx);
                assert_eq!(crate::settings::current(), Settings { table_width: TableWidth::Full, ..restored });
                assert_eq!(shown(vcx), T::Prose);

                // Opening the page shows its start, from another page and from a search hit.
                change(&shell, vcx, |s| s.table_style = TableStyle::Soft);
                assert_eq!(shown(vcx), T::Table);
                select(&shell, PageId::Appearance, vcx);
                select(&shell, PageId::Reading, vcx);
                assert_eq!(shown(vcx), T::Prose);
                change(&shell, vcx, |s| s.table_style = TableStyle::Grid);
                assert_eq!(shown(vcx), T::Table);
                search(&shell, "theme", vcx);
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| s.pick_settings_search_hit(PageId::Reading, "code-font", w, cx));
                });
                assert_eq!(shown(vcx), T::Prose);
            });
        }

        #[test]
        fn reading_corner_draws_the_text_code_and_table_in_their_own_type() {
            with_test_shell("corner", |shell, vcx| {
                open(&shell, PageId::Reading, vcx);
                let sample = sample_for(lang());
                let paragraph = sample.prose_blocks.get(1).copied();
                for sz in [14u16, 24] {
                    change(&shell, vcx, |s| s.body_size = sz);
                    let texts = texts(vcx);
                    let text = top_text(&texts, paragraph);
                    let line = sz as f32 * crate::settings::current().prose_line_height();
                    assert!((f32::from(text.lay.line_height_px) - line).abs() < 0.01, "{sz}");
                    assert_eq!(text.style.font, vcx.update(|_, cx| shell.read(cx).style.font.clone()));
                    assert!(text.bounds.intersects(&text.mask), "the text is out of view at {sz}");
                }

                // The code is drawn in the code font. No font is installed in a test, so another
                // one is given with the style.
                change(&shell, vcx, |s| s.code_font = CodeFont::Maple);
                let mut style = vcx.update(|_, cx| shell.read(cx).style.clone());
                for family in [style.mono.family.clone(), "Another Mono".into()] {
                    style.mono.family = family;
                    vcx.update(|_, cx| {
                        shell.update(cx, |s, cx| s.settings_panel.as_ref().unwrap().set_note_style(&style, cx));
                    });
                    let texts = texts(vcx);
                    let code = top_text(&texts, sample.code_block_ix);
                    let real = crate::codeedit::readonly_code_style(&style);
                    assert_eq!(code.style.font, real.font);
                    let line = f32::from(real.size) * real.line_height;
                    assert!((f32::from(code.lay.line_height_px) - line).abs() < 0.01);
                    assert!(code.bounds.intersects(&code.mask), "the code is out of view");
                }

                change(&shell, vcx, |s| s.table_style = TableStyle::Grid);
                let texts = texts(vcx);
                let head = TextPath { cell: Some((0, 0)), ..TextPath::top(sample.table_block_ix.unwrap()) };
                let cell = &texts[&head];
                assert_eq!(cell.lay.flat.text, sample.doc.flat(&head).unwrap().text);
                assert!(cell.bounds.intersects(&cell.mask), "the table is out of view");

                // The table is narrower than the corner, so its width is a thing one sees.
                for ui_lang in [Lang::Zh, Lang::En] {
                    set_lang(ui_lang);
                    let second = TextPath {
                        cell: Some((0, 1)),
                        ..TextPath::top(sample_for(ui_lang).table_block_ix.unwrap())
                    };
                    let at = [TableWidth::Auto, TableWidth::Full].map(|width| {
                        change(&shell, vcx, |s| s.table_width = width);
                        let texts = self::texts(vcx);
                        let cell = &texts[&second];
                        assert!(cell.bounds.right() <= cell.mask.right(), "{ui_lang:?} {width:?}: cut off");
                        cell.bounds.left()
                    });
                    assert!(at[1] > at[0] + px(20.0), "{ui_lang:?}: {at:?}");
                }
            });
        }

        #[test]
        fn pictures_of_the_sample_shrink_with_the_window_they_are_in() {
            with_test_shell("pictures", |shell, vcx| {
                let sl = ShowcaseLang::for_ui(lang());
                let (folder, _) = sample_note(sl);
                // The pictures of the table, each 72 x 28 in its file.
                let icons = ["window-icon-rect.svg", "window-icon-hann.svg"].map(|name| {
                    let rel = format!("{folder}/assets/{name}");
                    let (_, bytes) = sl.assets().iter().find(|(path, _)| *path == rel).expect("a shipped picture");
                    (name, marklore_core::export::base64_encode(bytes))
                });
                let check = |k: f32, vcx: &mut VisualTestContext| {
                    let texts = texts(vcx);
                    for (name, data) in &icons {
                        let boxes: Vec<_> = texts
                            .values()
                            .filter(|text| {
                                text.lay.flat.atoms.iter().any(
                                    |atom| matches!(atom, Inline::Raw { source } if source.contains(data.as_str())),
                                )
                            })
                            .flat_map(|text| text.lay.image_boxes(Point::default()))
                            .map(|(_, b)| b.size)
                            .collect();
                        assert_eq!(boxes.len(), 1, "{name}");
                        assert!(
                            near(boxes[0].width.into(), 72.0 * k) && near(boxes[0].height.into(), 28.0 * k),
                            "{name}: {boxes:?} at {k}"
                        );
                    }
                    // Both are painted, at that size.
                    vcx.update(|window, cx| {
                        let records = picture(&shell, cx).read(cx).images.read(cx).resolution_records();
                        assert_eq!(records.len(), icons.len());
                        let k = k * window.scale_factor();
                        for r in records {
                            let (w, h) = r.displayed_dev;
                            assert!(near(w as f32, 72.0 * k) && near(h as f32, 28.0 * k), "{r:?} at {k}");
                        }
                    });
                };
                open(&shell, PageId::Reading, vcx);
                change(&shell, vcx, |s| s.table_style = TableStyle::Grid);
                check(1.0, vcx);
                select(&shell, PageId::Appearance, vcx);
                let pic_w = f32::from(bounds("settings-preview", vcx).size.width);
                check(pic_w / layout::SIDEBAR_BREAK_WIDE, vcx);
            });
        }

        #[test]
        fn closing_the_settings_frees_the_pictures_and_opening_them_loads_them_anew() {
            with_test_shell("free", |shell, vcx| {
                let drawn = |vcx: &mut VisualTestContext| {
                    settle(vcx);
                    vcx.update(|_, cx| picture(&shell, cx).read(cx).images.read(cx).resolution_records().len())
                };
                open(&shell, PageId::Appearance, vcx);
                let count = drawn(vcx);
                assert!(count > 0, "no picture is drawn");
                let store = vcx.update(|_, cx| picture(&shell, cx).read(cx).images.downgrade());
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.close_settings(w, cx)));
                settle(vcx);
                assert!(store.upgrade().is_none(), "the pictures are still held");

                open(&shell, PageId::Appearance, vcx);
                assert_eq!(drawn(vcx), count);
            });
        }

        fn rows_offset(shell: &Entity<Shell>, vcx: &mut VisualTestContext) -> Pixels {
            vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().pane_scroll.offset().y)
        }

        fn turn_wheel(at: Point<Pixels>, delta: ScrollDelta, vcx: &mut VisualTestContext) {
            vcx.simulate_mouse_move(at, None, Modifiers::none());
            vcx.simulate_event(ScrollEvent { position: at, delta, ..Default::default() });
            vcx.run_until_parked();
        }

        /// A point in the title, in the picture, in the gap under it and in the rows.
        fn wheel_places(shell: &Entity<Shell>, vcx: &mut VisualTestContext) -> [Point<Pixels>; 4] {
            let pic = bounds("settings-preview", vcx);
            let title = ui_scale_for(crate::settings::current().ui_size).md.line_height;
            let pane = vcx
                .update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().pane_bounds.borrow().unwrap());
            [
                point(pic.left() + px(space::S2), pic.top() - px(space::S2 + title / 2.0)),
                pic.center(),
                point(pic.center().x, pic.bottom() + px(space::S3 / 2.0)),
                pane.center(),
            ]
        }

        #[test]
        fn preview_stays_pinned_while_scrolling_and_hides_on_low_dialog() {
            with_test_shell("pin-scroll", |shell, vcx| {
                open(&shell, PageId::Reading, vcx);
                let pic_before = bounds("settings-preview", vcx);
                let places = wheel_places(&shell, vcx);

                // The wheel scrolls the rows by what it turns, wherever the pointer is.
                for (turns, at) in (1..).zip(places) {
                    turn_wheel(at, ScrollDelta::Pixels(point(px(0.0), px(-40.0))), vcx);
                    assert_eq!(rows_offset(&shell, vcx), px(-40.0 * turns as f32), "at {at:?}");
                }

                // Scrolling the rows to the end leaves the picture where it is.
                turn_wheel(places[1], ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))), vcx);
                settle(vcx);
                let end = vcx.update(|_, cx| {
                    shell.read(cx).settings_panel.as_ref().unwrap().pane_scroll.max_offset().y
                });
                assert!(end > px(200.0), "{end:?}");
                assert_eq!(rows_offset(&shell, vcx), -end);
                assert_eq!(bounds("settings-preview", vcx), pic_before);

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

        #[test]
        fn a_wheel_that_moves_from_the_picture_to_the_rows_loses_no_distance() {
            with_test_shell("one-motion", |shell, vcx| {
                open(&shell, PageId::Reading, vcx);
                let [_, on_picture, _, on_rows] = wheel_places(&shell, vcx);
                vcx.update(|_, cx| cx.set_reduce_motion(false));
                let frame = |vcx: &mut VisualTestContext| {
                    let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
                    vcx.run_until_parked();
                    ran
                };
                let notch = ScrollDelta::Lines(point(0.0, -3.0));
                let (step, _) = crate::smooth_scroll::wheel_dy(notch, size(px(1.0), px(1.0))).unwrap();
                crate::smooth_scroll::with_refresh_period_ms(1000.0 / 60.0, || {
                    turn_wheel(on_picture, notch, vcx);
                    frame(vcx);
                    let under_way = rows_offset(&shell, vcx);
                    assert!(under_way < px(0.0) && under_way > px(-step), "{under_way:?} of {step}");
                    turn_wheel(on_rows, notch, vcx);
                    for _ in 0..240 {
                        if frame(vcx) == 0 {
                            break;
                        }
                    }
                });
                let offset = rows_offset(&shell, vcx);
                assert!(near(offset.into(), -2.0 * step), "{offset:?} after two notches of {step}");
            });
        }

        #[test]
        fn only_what_the_picture_shows_draws_it_anew() {
            with_test_shell("draws", |shell, vcx| {
                open(&shell, PageId::Reading, vcx);
                let draws = |vcx: &mut VisualTestContext| {
                    vcx.run_until_parked();
                    vcx.update(|_, cx| picture(&shell, cx).read(cx).draws)
                };
                let [_, _, _, on_rows] = wheel_places(&shell, vcx);
                turn_wheel(on_rows, ScrollDelta::Pixels(point(px(0.0), px(-10.0))), vcx);
                let before = draws(vcx);
                for _ in 0..3 {
                    turn_wheel(on_rows, ScrollDelta::Pixels(point(px(0.0), px(-10.0))), vcx);
                }
                assert_eq!(rows_offset(&shell, vcx), px(-40.0));
                assert_eq!(draws(vcx), before, "scrolling the rows draws the picture");

                let mut last = before;
                let edits: [fn(&mut Settings); 4] = [
                    |s| s.body_size = 20,
                    |s| s.table_style = TableStyle::Grid,
                    |s| s.theme = Theme::Dark,
                    |s| s.language = crate::settings::Language::En,
                ];
                for (ix, edit) in edits.into_iter().enumerate() {
                    let mut next = crate::settings::current();
                    edit(&mut next);
                    vcx.update(|w, cx| shell.update(cx, |s, cx| s.apply_settings(next, w, cx)));
                    let now = draws(vcx);
                    assert!(now > last, "edit {ix} does not draw the picture");
                    last = now;
                }

                // A change of the docks alone, on a page that shows them.
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.select_settings_page(PageId::Appearance, w, cx)));
                let last = draws(vcx);
                let mut next = crate::settings::current();
                next.outline_placement = OutlinePlacement::Hidden;
                vcx.update(|w, cx| shell.update(cx, |s, cx| s.apply_settings(next, w, cx)));
                assert!(draws(vcx) > last);
                assert!(vcx.debug_bounds("settings-preview-outline").is_none());
            });
        }
    }
}
