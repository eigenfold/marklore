//! Inserting local images via paste, file drop, and the context menu's
//! `插入图片` file dialog, matching Electron's `src/image-insertion.js`,
//! `src/file-drop.js`, `desktop/main.mjs`, and `desktop/files.mjs`.
//!
//! Adapted patterns:
//! - Quiet.md (`src/editor/image.rs`, `src/clipboard.rs`, `src/local_files.rs`,
//!   MIT): clipboard image validation, `ExternalPaths` drop target handling,
//!   and `prompt_for_paths` file picker flow.
//! - Ely-GPUI-Components (`crates/ely-core/src/forms/files.rs`, MIT):
//!   partitioning dropped paths and guarding drop target hover state.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardEntry, ClipboardItem, Context, DragMoveEvent, ExternalPaths, Image,
    ImageFormat, Pixels, Point, Task, Window, deferred, div, point, px,
};
use marklore_core::Block;
use marklore_core::edit::{Caret, TextPath};
use marklore_core::i18n::{t, tf};
use marklore_core::imginsert::{
    ImportedImage, MAX_CLIPBOARD_PIXELS, MAX_DROPPED_FILES, MAX_IMAGE_BYTES, import_image_bytes,
    import_image_files, is_image_path,
};
use marklore_core::treeops::{CaseTwins, is_markdown_path};

use crate::ctxmenu::{CtxAction, MenuEntry};
use crate::editor::Editor;

enum ImageJobKind {
    ClipboardBitmap { img: Image, ext: &'static str },
    Files { paths: Vec<PathBuf>, read_drop_block: Option<usize> },
    DetachedFiles { paths: Vec<PathBuf> },
}

struct PendingImageJob {
    note_path: PathBuf,
    kind: ImageJobKind,
}

enum JobOutcomeKind {
    Insert { read_drop_block: Option<usize> },
    Detached,
}

#[derive(Default)]
pub struct ImageInsertState {
    #[cfg(feature = "shot")]
    pub(crate) script_pick: Option<PathBuf>,
    pub busy: bool,
    picking: bool,
    status: Option<String>,
    queue: VecDeque<PendingImageJob>,
    /// A job is out on the tree write queue; its apply starts the next one.
    running: bool,
    pub drop_pos: Option<Point<Pixels>>,
    pub toast: Option<String>,
    toast_task: Option<Task<()>>,
}

impl ImageInsertState {
    #[cfg(any(feature = "shot", test))]
    pub(crate) fn pending_count(&self) -> usize {
        self.queue.len()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn status_text(&self) -> Option<&str> {
        self.status.as_deref()
    }

    fn refresh_busy(&mut self) {
        self.busy = self.picking || self.running;
    }

    fn enqueue(&mut self, job: PendingImageJob) {
        self.queue.push_back(job);
    }
}

/// Inserts `插入图片` right after `插入表格` (when not inside a table)
/// before the edit entries (`剪切`, `复制`, `粘贴`).
pub fn with_image_entry(
    mut items: Vec<MenuEntry>,
    in_table: bool,
    editable: bool,
) -> Vec<MenuEntry> {
    if in_table {
        return items;
    }
    let entry = MenuEntry::Item {
        id: "ctx-insert-image",
        label: t("插入图片"),
        shortcut: "",
        action: CtxAction::InsertImage,
        disabled: !editable,
    };
    let at = items
        .iter()
        .position(|e| matches!(e, MenuEntry::Item { action: CtxAction::Table(_), .. }))
        .map(|i| i + 1)
        .or_else(|| {
            items
                .iter()
                .position(|e| matches!(e, MenuEntry::Item { action: CtxAction::Cut, .. }))
        })
        .unwrap_or(items.len());
    items.insert(at, entry);
    items
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ClipboardAction {
    ImageFiles(Vec<PathBuf>),
    Bitmap,
    Text,
    Empty,
}

/// What a paste takes from the clipboard. Image files come first. A bitmap
/// offered together with text that is not blank (cells of a spreadsheet)
/// gives way to the text and its HTML, unless that HTML shows nothing but
/// pictures (a browser's copied image).
pub(crate) fn classify_clipboard(item: &ClipboardItem, html: Option<&str>) -> ClipboardAction {
    let mut files = Vec::new();
    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(ep) = entry {
            for p in ep.paths() {
                if is_image_path(p) {
                    files.push(p.clone());
                }
            }
        }
    }
    if !files.is_empty() {
        return ClipboardAction::ImageFiles(files);
    }
    let has_text = item
        .entries()
        .iter()
        .any(|e| matches!(e, ClipboardEntry::String(s) if !s.text().trim().is_empty()));
    if item
        .entries()
        .iter()
        .any(|e| matches!(e, ClipboardEntry::Image(_)))
        && (!has_text || html.is_some_and(html_shows_only_images))
    {
        return ClipboardAction::Bitmap;
    }
    if item.text().is_some() {
        return ClipboardAction::Text;
    }
    ClipboardAction::Empty
}

/// True when an HTML fragment holds one or more `<img>` and no text.
fn html_shows_only_images(html: &str) -> bool {
    let mut images = 0;
    let mut text = String::new();
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        text.push_str(&rest[..lt]);
        let tag = &rest[lt..];
        let end = if tag.starts_with("<!--") {
            tag.find("-->").map(|e| e + 3)
        } else {
            // A `>` inside a quoted attribute value does not end the tag.
            let mut quote: Option<char> = None;
            tag.char_indices().find_map(|(i, c)| {
                match (quote, c) {
                    (Some(q), _) if q == c => quote = None,
                    (None, '"' | '\'') => quote = Some(c),
                    (None, '>') => return Some(i + 1),
                    _ => {}
                }
                None
            })
        };
        let Some(end) = end else { return false };
        let name: String = tag[1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if name.eq_ignore_ascii_case("img") {
            images += 1;
        }
        rest = &tag[end..];
    }
    text.push_str(rest);
    images > 0 && marklore_core::rawview::decode_entities(&text).trim().is_empty()
}

pub(crate) fn clipboard_format_ext(fmt: ImageFormat) -> Option<&'static str> {
    match fmt {
        ImageFormat::Png => Some(".png"),
        ImageFormat::Jpeg => Some(".jpg"),
        ImageFormat::Gif => Some(".gif"),
        ImageFormat::Webp => Some(".webp"),
        ImageFormat::Bmp => Some(".bmp"),
        ImageFormat::Svg => Some(".svg"),
        ImageFormat::Tiff | ImageFormat::Ico | ImageFormat::Pnm => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DropClassification {
    Empty,
    Images(Vec<PathBuf>),
    MixedError,
    NonImages(Vec<PathBuf>),
}

pub(crate) fn classify_drop(paths: &[PathBuf]) -> DropClassification {
    if paths.is_empty() {
        return DropClassification::Empty;
    }
    let images: Vec<PathBuf> = paths.iter().filter(|p| is_image_path(p)).cloned().collect();
    if !images.is_empty() {
        if images.len() != paths.len() {
            DropClassification::MixedError
        } else {
            DropClassification::Images(images)
        }
    } else {
        DropClassification::NonImages(paths.to_vec())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DropOpenPlan {
    pub to_open: Vec<PathBuf>,
    pub errors: Vec<String>,
}

pub(crate) fn plan_non_image_drop(
    files: &[PathBuf],
    other_formats: bool,
) -> Result<DropOpenPlan, &'static str> {
    if files.len() > MAX_DROPPED_FILES {
        return Err(t("每次最多拖入 100 个文件"));
    }
    let mut seen = HashSet::new();
    let mut to_open = Vec::new();
    let mut errors = Vec::new();
    for path in files {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let openable = is_markdown_path(path) || (other_formats && crate::diffview::is_diff(path));
        if !openable || path.is_dir() {
            errors.push(tf!("{name}：不支持的文件类型", name => name));
        } else {
            to_open.push(path.clone());
        }
    }
    Ok(DropOpenPlan { to_open, errors })
}

pub(crate) fn format_drop_errors(errors: &[String]) -> Option<String> {
    (!errors.is_empty()).then(|| errors.iter().take(3).cloned().collect::<Vec<_>>().join(t("；")))
}

pub(crate) fn window_drop_overlay_box() -> gpui::Div {
    use crate::shell_style::{radius, space};
    let d = crate::theme::drop_overlay();
    let lg = crate::shell_style::ui_scale().lg;
    div()
        .absolute()
        .top(px(crate::shell_style::ui_scale().topbar_h + space::S2))
        .left(px(space::S2))
        .right(px(space::S2))
        .bottom(px(space::S2))
        .border_2()
        .border_dashed()
        .border_color(d.border)
        .rounded(px(radius::MD))
        .bg(d.bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(lg.size))
        .line_height(px(lg.line_height))
        .text_color(d.text)
        .child(t("松开以打开笔记或插入图片"))
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("drop-overlay"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
}

fn check_saved_note_for_ui(path: &Path) -> Result<(), &'static str> {
    if path.as_os_str().is_empty() || !path.is_file() {
        Err(t("请先保存笔记，再插入本地图片。"))
    } else {
        Ok(())
    }
}

pub(crate) fn insert_images_into_source(
    text: &str,
    offset: usize,
    images: &[ImportedImage],
) -> String {
    let mut buf = crate::sourcebuf::Buffer::new(text.to_string());
    let at = offset.min(buf.text.len());
    buf.anchor = at;
    buf.head = at;
    let body = images
        .iter()
        .map(marklore_core::imginsert::format_image_markdown)
        .collect::<Vec<_>>()
        .join(&buf.eol.repeat(2));
    let ch = crate::editor::toolbar::markdown::block(&buf, &body, body.len(), 0);
    buf.text.replace_range(ch.range, &ch.insert);
    buf.text
}

impl Editor {
    pub(crate) fn show_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.img_insert.toast = Some(msg.into());
        self.img_insert.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(crate::shell_style::motion::TOAST_DURATION_MS))
                .await;
            let _ = this.update(cx, |e, cx| {
                e.img_insert.toast = None;
                e.img_insert.toast_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn render_toast(&self, cx: &App) -> Option<AnyElement> {
        if self.is_split_shown() {
            return None;
        }
        self.render_toast_inner(cx)
    }

    pub(crate) fn render_toast_overlay(&self, cx: &App) -> Option<AnyElement> {
        self.render_toast_inner(cx)
    }

    fn render_toast_inner(&self, cx: &App) -> Option<AnyElement> {
        use crate::shell_style::{elevation, layout, toast_frame};

        if self.has_l3_modal() {
            return None;
        }
        let msg = self.img_insert.toast.as_ref().or(self.img_insert.status.as_ref())?;
        let pill = toast_frame(crate::theme::current(), cx)
            .relative()
            .max_w(px(640.0))
            .child(msg.clone())
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("editor-toast"))
                }
                #[cfg(not(feature = "shot"))]
                d
            });
        Some(
            deferred(
                div()
                    .absolute()
                    .bottom(px(layout::TOAST_BOTTOM_INSET))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(pill),
            )
            .with_priority(elevation::z::TOAST)
            .into_any_element(),
        )
    }

    pub(crate) fn on_file_drag_move(
        &mut self,
        ev: &DragMoveEvent<ExternalPaths>,
        _cx: &mut Context<Self>,
    ) {
        self.img_insert.drop_pos = ev.bounds.contains(&ev.event.position).then_some(ev.event.position);
    }

    pub(crate) fn on_file_drag_exit(&mut self, cx: &mut Context<Self>) {
        self.clear_image_drop_state(cx);
    }

    pub(crate) fn clear_image_drop_state(&mut self, _cx: &mut Context<Self>) {
        self.img_insert.drop_pos = None;
    }

    pub(crate) fn caret_at_drop_point(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let mut best: Option<(marklore_core::edit::TextPath, gpui::Bounds<Pixels>, std::rc::Rc<crate::textblock::BlockLayout>, f32, f32)> = None;
        for (path, (bounds, lay)) in &self.painted {
            let dy = if pos.y < bounds.top() {
                f32::from(bounds.top() - pos.y)
            } else if pos.y > bounds.bottom() {
                f32::from(pos.y - bounds.bottom())
            } else {
                0.0
            };
            let dx = if pos.x < bounds.left() {
                f32::from(bounds.left() - pos.x)
            } else if pos.x > bounds.right() {
                f32::from(pos.x - bounds.right())
            } else {
                0.0
            };
            let replace = match &best {
                None => true,
                Some((_, _, _, best_dy, best_dx)) => dy < *best_dy || (dy == *best_dy && dx < *best_dx),
            };
            if replace {
                best = Some((path.clone(), *bounds, lay.clone(), dy, dx));
            }
        }
        let Some((path, bounds, lay, _, _)) = best else {
            return;
        };
        let local = pos - bounds.origin;
        let y = local
            .y
            .max(px(0.0))
            .min((bounds.size.height - px(1.0)).max(px(0.0)));
        let at = lay.index_for(point(local.x, y));
        self.move_to(Caret { path, at }, false, cx);
    }

    fn check_saved_note_for_insert(&self) -> Result<(), &'static str> {
        if self.is_generated_index() {
            return Err(t("请先保存笔记，再插入本地图片。"));
        }
        check_saved_note_for_ui(&self.file)
    }

    fn read_drop_block_at(&self, pos: Point<Pixels>) -> Option<usize> {
        if self.is_index_view() {
            return None;
        }
        for i in 0..self.doc.blocks.len() {
            let Some(bounds) = self.list.bounds_for_item(i) else {
                continue;
            };
            if bounds.size.height > px(0.0) && bounds.contains(&pos) {
                if matches!(
                    self.doc.blocks[i].block,
                    marklore_core::Block::Raw {
                        kind: marklore_core::RawKind::FrontMatter,
                        ..
                    }
                ) {
                    return None;
                }
                return Some(i);
            }
        }
        None
    }

    pub(crate) fn on_dropped_images(
        &mut self,
        images: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drop_pos = self.img_insert.drop_pos.take();
        if let Some(pos) = drop_pos
            && self.editable
            && self.toolbar_source().is_none()
        {
            self.caret_at_drop_point(pos, cx);
        }
        let read_drop_block = (!self.editable
            && self.toolbar_source().is_none()
            && self.modes.is_read())
        .then(|| drop_pos.and_then(|pos| self.read_drop_block_at(pos)))
        .flatten();
        self.insert_image_paths_at(images, read_drop_block, cx);
        if self.editable && self.toolbar_source().is_none() {
            window.focus(&self.focus, cx);
        }
    }

    /// A local source selection takes the plain representation in one edit,
    /// before any Markdown, rich HTML, link or table dispatch.
    pub(crate) fn paste_source_selection(&mut self, text: Option<&str>, cx: &mut Context<Self>) -> bool {
        let Some(r) = self.source_selection() else { return false };
        let Some(text) = text else { return true };
        let path = self.caret.path.clone();
        self.stored_marks = None;
        self.checkpoint(crate::undo::Kind::Other);
        self.anchor = None;
        *self.sel_edge_mut() = Default::default();
        self.caret = self.doc.mutate(|d| d.replace_raw_range(&path, r.start, r.end, text));
        self.edited_span(path.block, path.block + 1, cx);
        true
    }

    pub(crate) fn paste_clipboard(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let item = Self::read_clipboard_item(cx);
        // Only text that was copied as text: files are classified below.
        if self.source_selection().is_some()
            && let Some(text) = item.as_ref()
                .filter(|item| item.entries().iter().any(|e| matches!(e, ClipboardEntry::String(s) if !s.text().is_empty())))
                .and_then(|item| item.text())
        {
            return self.paste_text_with_mode(&text, false, cx);
        }
        let html = crate::htmlclip::read_clipboard_html();
        let Some(item) = item else {
            if let Some(html_str) = html {
                self.paste_html_or_text(Some(&html_str), None, cx);
            }
            return;
        };
        match classify_clipboard(&item, html.as_deref()) {
            ClipboardAction::ImageFiles(paths) => {
                self.insert_image_paths(&paths, cx);
            }
            ClipboardAction::Bitmap => {
                if let Some(img) = item.entries().iter().find_map(|e| match e {
                    ClipboardEntry::Image(im) => Some(im.clone()),
                    _ => None,
                }) {
                    self.insert_clipboard_image(&img, cx);
                }
            }
            ClipboardAction::Text => {
                let plain = item.text();
                self.paste_html_or_text(html.as_deref(), plain.as_deref(), cx);
            }
            ClipboardAction::Empty => {
                if let Some(html_str) = html {
                    self.paste_html_or_text(Some(&html_str), None, cx);
                }
            }
        }
    }

    pub(crate) fn paste_plain_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = Self::read_clipboard_item(cx).and_then(|item| item.text()) {
            self.paste_text_with_mode(&text, false, cx);
        }
    }

    pub(crate) fn try_paste_link_over_selection(
        &mut self,
        plain: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(text) = plain else { return false };
        if self.node_selection().is_some() || self.cells.sel.is_some() {
            return false;
        }
        let Some((s, e)) = self.sel() else { return false };
        if s.path != e.path
            || self.doc.is_code(&s.path)
            || self.doc.is_frontmatter(&s.path)
            || self.is_local_raw_block_cached(&s.path)
            || self.doc.is_math_display(&s.path)
            || !marklore_core::clipboard::is_paste_link_url(text)
        {
            return false;
        }
        self.stored_marks = None;
        self.checkpoint(crate::undo::Kind::Other);
        if self.doc.mutate_if(|d| d.set_link(&s.path, s.at, e.at, text.trim(), "")) {
            self.edited(s.path.block, cx);
            return true;
        }
        false
    }

    pub(crate) fn paste_html_or_text(&mut self, html: Option<&str>, plain: Option<&str>, cx: &mut Context<Self>) {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx)
            || self.touches_raw_html_slot()
            || self.paste_source_selection(plain, cx)
        {
            return;
        }
        if let Some(html_str) = html {
            if html_str.contains(crate::htmlclip::MARKLORE_MD_MARKER)
                && let Some(text) = plain
            {
                if let Some((checked, has_gap)) = marklore_core::clipboard::parse_task_box_fragment(html_str, text) {
                    if self.node_selection().is_none()
                        && self.cells.sel.is_none()
                        && self.selection_range().is_none_or(|r| {
                            r.start.path == r.end.path
                                && r.start.at == 0
                                && r.end.at == 0
                                && !r.start_before
                                && !r.end_after
                        })
                        && self.doc.can_paste_task_box(&self.caret)
                    {
                        self.checkpoint(crate::undo::Kind::Other);
                        let cur = self.caret.clone();
                        if let Some(c) = self.doc.mutate_opt(|d| d.paste_task_box(&cur, checked, has_gap)) {
                            self.anchor = None;
                            self.active = None;
                            *self.sel_edge_mut() = Default::default();
                            let block = self.caret.path.block;
                            self.caret = c;
                            self.edited_span(block, block + 1, cx);
                            return;
                        }
                    }
                }
                self.paste_text_with_mode(text, true, cx);
                return;
            }
            if marklore_core::rawview::parse_clipboard_html(html_str).is_some() {
                if self.try_paste_link_over_selection(plain, cx) {
                    return;
                }
                let markdown = crate::settings::current().type_markdown;
                let plain_str = plain.unwrap_or("");
                self.stored_marks = None;
                if self.node_selection().is_some() {
                    self.checkpoint_isolated();
                    let Some((lo, hi)) = self.take_node_selection(crate::editor::NodeEdit::ReplaceBlock) else { return };
                    let cur = self.caret.clone();
                    let (caret, rect) = self.doc.mutate(|d| d.paste_html(&cur, html_str, plain_str, markdown));
                    self.caret = caret;
                    self.edited_span(lo, hi, cx);
                    if let Some(rect) = rect {
                        self.select_cells(rect, cx);
                    }
                    return;
                }
                if self.paste_cells_with(plain_str, markdown, Some(html_str), cx) {
                    return;
                }
                let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
                if gap_block.is_none() {
                    if self.caret_in_closed_block() && self.selection_range().is_none() {
                        return;
                    }
                    self.checkpoint(crate::undo::Kind::Other);
                }
                let block = self.caret.path.block;
                let (mut lo, mut hi) = self.take_selection().unwrap_or((block, block + 1));
                if let Some(gb) = gap_block {
                    lo = lo.min(gb);
                    hi = hi.max(gb + 1);
                }
                let cur = self.caret.clone();
                let (caret, rect) = self.doc.mutate(|d| d.paste_html(&cur, html_str, plain_str, markdown));
                self.caret = caret;
                self.edited_span(lo, hi, cx);
                if let Some(rect) = rect {
                    self.select_cells(rect, cx);
                }
                return;
            }
        }
        if let Some(text) = plain {
            let in_code = self.node_selection().is_none()
                && self.cells.sel.is_none()
                && self.doc.is_code(&self.caret.path)
                && self.sel().is_none_or(|(s, e)| s.path == e.path);
            let rewritten = (!in_code)
                .then(|| marklore_core::ctxanchor::pasted_link(text, &self.file))
                .flatten();
            self.paste_text(rewritten.as_deref().unwrap_or(text), cx);
        }
    }

    fn can_insert_image_for_state(
        editable: bool,
        has_source_target: bool,
        source_blocked: bool,
        is_read: bool,
        is_diff: bool,
        is_index_view: bool,
        has_marked: bool,
        has_l3_modal: bool,
    ) -> bool {
        let read_target = is_read && !is_diff && !is_index_view;
        (editable || has_source_target || read_target)
            && !has_marked
            && !has_l3_modal
            && !source_blocked
    }

    fn can_insert_image(&self, cx: &App) -> bool {
        let src_target = self.toolbar_source();
        let source_blocked = src_target.as_ref().is_some_and(|src| {
            let view = src.read(cx);
            view.is_read_only() || view.marked.is_some()
        });
        Self::can_insert_image_for_state(
            self.editable,
            src_target.is_some(),
            source_blocked,
            self.modes.is_read(),
            self.is_diff(),
            self.is_index_view(),
            self.marked.is_some(),
            self.has_l3_modal(),
        )
    }

    pub(crate) fn insert_clipboard_image(&mut self, img: &Image, cx: &mut Context<Self>) {
        if !self.can_insert_image(cx) {
            return;
        }
        if let Err(msg) = self.check_saved_note_for_insert() {
            self.show_toast(msg, cx);
            return;
        }
        if img.bytes().is_empty() || img.bytes().len() > MAX_IMAGE_BYTES {
            self.show_toast(t("剪贴板图片无效或超过 32 MB"), cx);
            return;
        }
        let Some(ext) = clipboard_format_ext(img.format()) else {
            self.show_toast(t("图片类型不支持或超过 32 MB"), cx);
            return;
        };
        self.img_insert.enqueue(PendingImageJob {
            note_path: self.file.clone(),
            kind: ImageJobKind::ClipboardBitmap { img: img.clone(), ext },
        });
        self.ensure_image_import_worker(cx);
    }

    pub(crate) fn insert_image_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.insert_image_paths_at(paths, None, cx);
    }

    fn insert_image_paths_at(
        &mut self,
        paths: &[PathBuf],
        read_drop_block: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_insert_image(cx) {
            return;
        }
        if let Err(msg) = self.check_saved_note_for_insert() {
            self.show_toast(msg, cx);
            return;
        }
        self.img_insert.enqueue(PendingImageJob {
            note_path: self.file.clone(),
            kind: ImageJobKind::Files { paths: paths.to_vec(), read_drop_block },
        });
        self.ensure_image_import_worker(cx);
    }

    fn ensure_image_import_worker(&mut self, cx: &mut Context<Self>) {
        if self.img_insert.running {
            cx.notify();
            return;
        }
        self.img_insert.status = Some(t("正在插入图片…").to_string());
        self.img_insert.running = true;
        self.img_insert.refresh_busy();
        cx.notify();
        self.run_next_image_job(cx);
    }

    /// Copies the next queued image job into assets as an `ImportAssets` job
    /// on the tree write queue (in turn with moves and renames of the folders
    /// it writes into); finishing it starts the one after. The editor keeps
    /// its own order, busy state and status text.
    fn run_next_image_job(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.img_insert.queue.pop_front() else {
            self.img_insert.running = false;
            self.img_insert.status = None;
            self.img_insert.refresh_busy();
            cx.notify();
            return;
        };
        let svg_renderer = cx.svg_renderer();
        let kind_tag = match &job.kind {
            ImageJobKind::ClipboardBitmap { .. } => JobOutcomeKind::Insert { read_drop_block: None },
            ImageJobKind::Files { read_drop_block, .. } => JobOutcomeKind::Insert { read_drop_block: *read_drop_block },
            ImageJobKind::DetachedFiles { .. } => JobOutcomeKind::Detached,
        };
        // Run when the job's turn comes, for `note`: the note it was queued
        // for, remapped by any confirmed move applied meanwhile. The tab must
        // still show that note.
        let note = job.note_path.clone();
        let start = move |e: &Editor, note: PathBuf, open: bool| -> crate::treedialogs::EditorWrite {
            let target = if matches!(kind_tag, JobOutcomeKind::Detached) {
                // Copies for a note already left: where that note is now.
                ImageTarget::Note(note)
            } else {
                image_job_target(&note, &e.file, open)
            };
            Box::new(move || {
                let mut job = job;
                let outcome = match &target {
                    ImageTarget::Note(path) => {
                        job.note_path = path.clone();
                        Some(run_image_job(job, svg_renderer))
                    }
                    ImageTarget::Closed | ImageTarget::Retargeted => None,
                };
                Box::new(move |e: &mut Editor, cx: &mut Context<Editor>| {
                    match (target, outcome) {
                        (ImageTarget::Note(path), Some(outcome)) => {
                            e.finish_image_job(&path, kind_tag, outcome, cx);
                            e.run_next_image_job(cx);
                        }
                        (ImageTarget::Retargeted, _) => {
                            e.show_toast(t("笔记已变化，请重试"), cx);
                            e.run_next_image_job(cx);
                        }
                        // Closed: the rest of its queue goes with it.
                        _ => {
                            e.img_insert.queue.clear();
                            e.run_next_image_job(cx);
                        }
                    }
                }) as crate::treedialogs::EditorApply
            })
        };
        let editor = cx.weak_entity();
        if let Some(shell) = self.ai_marks.shell.clone() {
            crate::treedialogs::enqueue_tree_op_deferred(
                shell,
                move |_| {
                    Some(crate::treedialogs::TreeOpJob::ImportAssets { editor, note, start: Box::new(start) })
                },
                cx,
            );
        } else {
            let write = start(self, note, true);
            cx.spawn(async move |_, cx| {
                let apply = cx.background_executor().spawn(async move { write() }).await;
                let _ = editor.update(cx, |e, cx| apply(e, cx));
            })
            .detach();
        }
    }

    fn finish_image_job(
        &mut self,
        note_path: &Path,
        kind: JobOutcomeKind,
        outcome: Result<(Vec<ImportedImage>, Vec<String>), String>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok((images, errors)) => {
                let same_note = self.file == note_path;
                let detached = matches!(kind, JobOutcomeKind::Detached) || !same_note || !self.can_insert_image(cx);
                if detached {
                    if !images.is_empty() {
                        self.show_toast(
                            t("图片已复制到 assets；笔记已切换或修改，未插入到其他位置。请重新插入。"),
                            cx,
                        );
                    }
                } else if !images.is_empty() {
                    let read_drop_block = match kind {
                        JobOutcomeKind::Insert { read_drop_block } => read_drop_block,
                        JobOutcomeKind::Detached => None,
                    };
                    self.commit_inserted_images_at(&images, read_drop_block, cx);
                }
                if !errors.is_empty() {
                    let msg: Vec<String> = errors.into_iter().take(3).collect();
                    self.show_toast(msg.join(t("；")), cx);
                }
            }
            Err(e) => self.show_toast(e, cx),
        }
    }

    pub(crate) fn pick_and_insert_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_insert_image(cx) {
            return;
        }
        let src_target = self.toolbar_source();
        if self.img_insert.picking {
            self.show_toast(t("正在插入图片，请稍后。"), cx);
            return;
        }
        if let Err(msg) = self.check_saved_note_for_insert() {
            self.show_toast(msg, cx);
            return;
        }
        self.img_insert.picking = true;
        self.img_insert.refresh_busy();
        let expected_rev = self.doc_rev();
        let expected_source = src_target.as_ref().map(|src| {
            let view = src.read(cx);
            (src.entity_id(), view.edit_revision(), view.buf.sel())
        });
        let expected_caret = (self.caret.clone(), self.anchor.clone());
        let note_path = self.file.clone();
        let req = crate::pickers::insert_image_request(Some(note_path.as_path()));
        #[cfg(feature = "shot")]
        if crate::links::is_script_mode() {
            crate::pickers::record_open(&req);
            self.img_insert.picking = false;
            self.img_insert.refresh_busy();
            if let Some(path) = self.img_insert.script_pick.take() {
                self.insert_image_paths(&[path], cx);
            }
            return;
        }
        #[cfg(windows)]
        let owner = crate::open_dialog::active_window();
        #[cfg(not(windows))]
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(req.title.unwrap_or(t("插入图片")).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            #[cfg(windows)]
            let picked = match cx
                .background_executor()
                .spawn(async move { crate::open_dialog::choose_open(owner, req) })
                .await
            {
                Ok(res) => res,
                Err(e) => {
                    crate::log(&format!("image picker dialog failed: {e}"));
                    None
                }
            };
            #[cfg(not(windows))]
            let picked = rx.await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |e, cx| {
                e.img_insert.picking = false;
                e.img_insert.refresh_busy();
                let Some(paths) = picked else {
                    return;
                };
                if paths.is_empty() {
                    return;
                }
                let same_target = match (&e.toolbar_source(), &expected_source) {
                    (Some(src), Some((id, rev, range))) => {
                        let view = src.read(cx);
                        src.entity_id() == *id && view.edit_revision() == *rev && view.buf.sel() == *range
                    }
                    (None, None) => e.editable && e.doc_rev() == expected_rev && e.caret == expected_caret.0 && e.anchor == expected_caret.1,
                    _ => false,
                };
                if !same_target || e.file != note_path {
                    e.img_insert.enqueue(PendingImageJob {
                        note_path,
                        kind: ImageJobKind::DetachedFiles { paths },
                    });
                    e.ensure_image_import_worker(cx);
                    return;
                }
                e.insert_image_paths(&paths, cx);
            });
        })
        .detach();
    }

    pub(crate) fn commit_inserted_images_at(
        &mut self,
        images: &[ImportedImage],
        read_drop_block: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        if let Some(src) = self.toolbar_source() {
            let body = images.iter().map(marklore_core::imginsert::format_image_markdown).collect::<Vec<_>>();
            cx.defer(move |cx| src.update(cx, |view, cx| {
                view.markdown_key(|b| {
                    let joined = body.join(&b.eol.repeat(2));
                    Some(crate::editor::toolbar::markdown::block(b, &joined, joined.len(), 0))
                }, cx);
            }));
            return;
        }
        if !self.editable && self.modes.is_read() && !self.is_index_view() {
            let mut scroll_top = self.list.logical_scroll_top();
            let (text, ranges) = self.cached_source_map();
            let offset = read_drop_block
                .and_then(|b| ranges.get(b))
                .map_or(text.len(), |r| r.end.min(text.len()));
            let next = insert_images_into_source(&text, offset, images);
            self.apply_proposal_text(next, cx);
            let max_ix = self.doc.blocks.len().saturating_sub(1);
            scroll_top.item_ix = scroll_top.item_ix.min(max_ix);
            self.list.scroll_to(scroll_top);
            cx.notify();
            return;
        }
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return;
        }
        self.stored_marks = None;
        // Without text at the caret there is no place to split: a gap gets a
        // paragraph of its own, and a rule or another block without text that
        // is selected stays, with the images after it.
        let own_paragraph = self
            .materialize_quote_gap()
            .or_else(|| self.materialize_block_gap())
            .or_else(|| self.paragraph_after_textless_block());
        if let Some(block) = own_paragraph {
            let cur = self.caret.clone();
            self.caret = self.doc.mutate(|d| d.insert_images(&cur, images));
            self.edited_span(block, block + 1, cx);
            return;
        }
        self.checkpoint_isolated();
        let block = self.caret.path.block;
        // Images that go after the block take the place of nothing in it.
        let kept = self.node_selection().is_none()
            && self.cells.sel.is_none()
            && self.sel().is_none_or(|(s, e)| s.path == e.path)
            && self.doc.image_goes_after(&self.caret.path).is_some();
        let (lo, hi) = if kept {
            self.anchor = None;
            *self.sel_edge_mut() = Default::default();
            (block, block + 1)
        } else {
            self.take_selection().unwrap_or((block, block + 1))
        };
        let cur = self.caret.clone();
        self.caret = self.doc.mutate(|d| d.insert_images(&cur, images));
        self.edited_span(lo, hi, cx);
    }

    /// With a block that has no text to type in (a rule, HTML, a formula or a
    /// drawn diagram) selected whole or under the caret: an empty paragraph
    /// after it, the caret there, in one undo step with what goes into it.
    /// Gives the top-level block it is in.
    fn paragraph_after_textless_block(&mut self) -> Option<usize> {
        let textless = |path: &TextPath| {
            matches!(self.doc.node(path), Some(Block::Raw { .. } | Block::MathDisplay { .. }))
                && (!self.doc.is_code(path) || self.is_diagram_atom(path))
        };
        let path = match self.node_selection() {
            Some(Some(path)) if textless(path) => path.clone(),
            None if self.anchor.is_none() && self.flat_cached(&self.caret.path).is_none() => self.caret.path.clone(),
            _ => return None,
        };
        self.checkpoint_isolated();
        self.clear_node_sel();
        self.caret = self.doc.mutate(|d| d.insert_paragraph_beside_block(&path, true));
        self.active = None;
        Some(path.block)
    }
}

pub(crate) fn pasted_image_label() -> &'static str {
    t("粘贴图片")
}

/// Where a queued image insert copies to when its turn comes.
#[derive(Debug, PartialEq)]
enum ImageTarget {
    Note(PathBuf),
    /// Its tab closed meanwhile: nothing is copied.
    Closed,
    /// The tab now shows another note (opened or saved as): nothing is
    /// copied, the insert is refused.
    Retargeted,
}

/// The note an insert queued for `queued` (as confirmed moves remapped it)
/// copies for, given the tab's note `current` when the job runs: that note
/// only; a tab showing any other note refuses it.
fn image_job_target(queued: &Path, current: &Path, open: bool) -> ImageTarget {
    if !open {
        ImageTarget::Closed
    } else if current == queued {
        ImageTarget::Note(queued.to_path_buf())
    } else {
        ImageTarget::Retargeted
    }
}

/// The note path of a queued insert after confirmed `moves`.
fn remapped_note(note: &Path, moves: &[(String, String)], twins: &CaseTwins) -> PathBuf {
    PathBuf::from(twins.moved_path(&note.to_string_lossy(), moves))
}

impl Editor {
    /// A confirmed move was applied: image inserts still waiting in this
    /// editor's own queue follow it, as its queued tree jobs do.
    pub(crate) fn remap_image_jobs(&mut self, moves: &[(String, String)], twins: &CaseTwins) {
        for job in self.img_insert.queue.iter_mut() {
            job.note_path = remapped_note(&job.note_path, moves, twins);
        }
    }
}

fn run_image_job(
    job: PendingImageJob,
    svg_renderer: gpui::SvgRenderer,
) -> Result<(Vec<ImportedImage>, Vec<String>), String> {
    match job.kind {
        ImageJobKind::ClipboardBitmap { img, ext } => {
            let render_img = img
                .to_image_data(svg_renderer)
                .map_err(|_| t("无法读取剪贴板图片，或图片尺寸过大").to_string())?;
            if render_img.frame_count() == 0 {
                return Err(t("无法读取剪贴板图片，或图片尺寸过大").to_string());
            }
            let sz = render_img.size(0);
            let w = sz.width.0.max(0) as u64;
            let h = sz.height.0.max(0) as u64;
            if w == 0 || h == 0 || w.saturating_mul(h) > MAX_CLIPBOARD_PIXELS {
                return Err(t("无法读取剪贴板图片，或图片尺寸过大").to_string());
            }
            let imported = import_image_bytes(&job.note_path, img.bytes(), ext, pasted_image_label())?;
            Ok((vec![imported], Vec::new()))
        }
        ImageJobKind::Files { paths, .. } | ImageJobKind::DetachedFiles { paths } => {
            import_image_files(&job.note_path, &paths)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctxmenu::{build_entries_with_link, find_entry_by_name};
    use crate::tablemenu::with_table_entries;

    #[test]
    fn context_menu_includes_insert_image_outside_tables() {
        let base = build_entries_with_link(true, false, true, None, false);
        let with_tbl = with_table_entries(base.clone(), false, true);
        let items = with_image_entry(with_tbl, false, true);
        let labels: Vec<&str> = items
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect();
        assert_eq!(labels, ["插入表格", "插入图片", "---", "剪切", "复制", "粘贴", "---", "全选"]);
        assert_eq!(find_entry_by_name(&items, "插入图片"), Some(1));
        assert_eq!(find_entry_by_name(&items, "insert-image"), Some(1));

        let in_tbl = with_table_entries(base, true, true);
        let in_tbl_with_img = with_image_entry(in_tbl.clone(), true, true);
        assert_eq!(in_tbl_with_img.len(), in_tbl.len());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_image_keeps_the_source_text_selected_when_it_comes() {
        use crate::editor::Undo;
        let images = [ImportedImage { url: "assets/a.png".into(), label: "pic".into() }];
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            crate::editor::enable_test_clipboard();
            for (src, open_raw) in [("```\nabcdef\n```\n\nTail\n", false), ("<div>abcdef</div>\n\nTail\n", true)] {
                let editor = crate::editor::state_tests::test_editor("keep.md".into(), src, cx);
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    let p = TextPath::top(0);
                    if open_raw {
                        ed.open_raw_block(p.clone(), window, cx);
                    }
                    let select = |ed: &mut Editor, cx: &mut Context<Editor>| {
                        ed.move_to(Caret { path: p.clone(), at: 1 }, false, cx);
                        ed.move_to(Caret { path: p.clone(), at: 4 }, true, cx);
                        assert_eq!(ed.source_selection(), Some(1..4), "setup: {src:?}");
                    };

                    // A copied image file is not its path as text.
                    select(ed, cx);
                    crate::editor::write_test_clipboard_item(ClipboardItem {
                        entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(vec![PathBuf::from("C:\\a.png")].into()))],
                    });
                    ed.paste_clipboard(window, cx);
                    assert_eq!(ed.note_text(), src);

                    // The image arrives while the text is still selected.
                    select(ed, cx);
                    ed.commit_inserted_images_at(&images, None, cx);
                    let after = src.replace("\n\nTail", "\n\n![pic](assets/a.png)\n\nTail");
                    assert_eq!(ed.note_text(), after);
                    ed.undo(&Undo, window, cx);
                    assert_eq!(ed.note_text(), src);
                });
            }
        });
    }

    #[test]
    fn clipboard_classification_prefers_image_files_then_bitmap_then_text() {
        let img = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::String(gpui::ClipboardString::new("C:\\pic.png".into())),
                ClipboardEntry::Image(img.clone()),
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    vec![PathBuf::from("C:\\a.png"), PathBuf::from("C:\\b.txt")].into(),
                )),
            ],
        };
        assert_eq!(
            classify_clipboard(&item, None),
            ClipboardAction::ImageFiles(vec![PathBuf::from("C:\\a.png")])
        );

        let bmp_only = ClipboardItem::new_image(&img);
        assert_eq!(classify_clipboard(&bmp_only, None), ClipboardAction::Bitmap);

        let text_only = ClipboardItem::new_string("hello".into());
        assert_eq!(classify_clipboard(&text_only, None), ClipboardAction::Text);
    }

    #[test]
    fn clipboard_text_beside_a_bitmap_pastes_as_text_unless_its_html_is_only_a_picture() {
        let img = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        let with_text = |text: &str| ClipboardItem {
            entries: vec![
                ClipboardEntry::String(gpui::ClipboardString::new(text.into())),
                ClipboardEntry::Image(img.clone()),
            ],
        };
        let cells = "<table><tr><td>1</td><td>2</td></tr></table>";
        assert_eq!(classify_clipboard(&with_text("1\t2\r\n"), Some(cells)), ClipboardAction::Text);
        assert_eq!(classify_clipboard(&with_text("1\t2\r\n"), None), ClipboardAction::Text);
        // Blank text still pastes the picture.
        assert_eq!(classify_clipboard(&with_text(" \r\n"), Some(cells)), ClipboardAction::Bitmap);
        let picture = "<!--StartFragment--><img src=\"https://example.com/a.png\" alt=\"a > b\">&nbsp;\r\n";
        assert_eq!(classify_clipboard(&with_text("https://example.com/a.png"), Some(picture)), ClipboardAction::Bitmap);
        let captioned = "<p><img src=\"a.png\"> caption</p>";
        assert_eq!(classify_clipboard(&with_text("caption"), Some(captioned)), ClipboardAction::Text);
    }

    #[test]
    fn drop_classification_separates_images_mixed_and_notes() {
        assert_eq!(classify_drop(&[]), DropClassification::Empty);
        assert_eq!(
            classify_drop(&[PathBuf::from("a.png"), PathBuf::from("b.SVG")]),
            DropClassification::Images(vec![PathBuf::from("a.png"), PathBuf::from("b.SVG")])
        );
        assert_eq!(
            classify_drop(&[PathBuf::from("a.png"), PathBuf::from("note.md")]),
            DropClassification::MixedError
        );
        assert_eq!(
            classify_drop(&[PathBuf::from("note.md")]),
            DropClassification::NonImages(vec![PathBuf::from("note.md")])
        );
    }

    #[test]
    fn plan_non_image_drop_handles_notes_diffs_folders_dupes_and_limit() {
        struct Guard(PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("marklore-dropopen-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = Guard(dir.clone());

        let md = dir.join("a.md");
        let diff = dir.join("b.diff");
        let pdf = dir.join("c.pdf");
        let sub = dir.join("sub");
        let weird_dir = dir.join("weird.md");
        std::fs::write(&md, "# A\n").unwrap();
        std::fs::write(&diff, "--- a\n+++ b\n").unwrap();
        std::fs::write(&pdf, "%PDF").unwrap();
        std::fs::create_dir(&sub).unwrap();
        std::fs::create_dir(&weird_dir).unwrap();

        let plan = plan_non_image_drop(
            &[md.clone(), md.clone(), diff.clone(), pdf.clone(), sub.clone(), weird_dir.clone()],
            false,
        )
        .unwrap();
        assert_eq!(plan.to_open, vec![md.clone()]);
        assert_eq!(
            plan.errors,
            vec![
                "b.diff：不支持的文件类型",
                "c.pdf：不支持的文件类型",
                "sub：不支持的文件类型",
                "weird.md：不支持的文件类型",
            ]
        );
        assert_eq!(
            format_drop_errors(&plan.errors),
            Some("b.diff：不支持的文件类型；c.pdf：不支持的文件类型；sub：不支持的文件类型".into())
        );

        let with_other = plan_non_image_drop(&[md.clone(), diff.clone()], true).unwrap();
        assert_eq!(with_other.to_open, vec![md.clone(), diff]);
        assert!(with_other.errors.is_empty());
        assert_eq!(format_drop_errors(&[]), None);

        let too_many = vec![md; MAX_DROPPED_FILES + 1];
        assert_eq!(plan_non_image_drop(&too_many, false), Err("每次最多拖入 100 个文件"));
    }

    #[test]
    fn insert_images_into_source_inserts_at_block_end_eof_and_crlf() {
        let one = [ImportedImage {
            url: "assets/image-1.png".into(),
            label: "pic".into(),
        }];
        let two = [
            ImportedImage { url: "assets/image-1.png".into(), label: "p1".into() },
            ImportedImage { url: "assets/image-2.jpg".into(), label: "p2".into() },
        ];
        assert_eq!(
            insert_images_into_source("", 0, &one),
            "![pic](assets/image-1.png)\n"
        );
        let note = "# Title\n\nFirst.\n\nSecond.\n";
        let end_of_first = "# Title\n\nFirst.".len();
        assert_eq!(
            insert_images_into_source(note, end_of_first, &one),
            "# Title\n\nFirst.\n\n![pic](assets/image-1.png)\n\nSecond.\n"
        );
        assert_eq!(
            insert_images_into_source(note, note.len(), &two),
            "# Title\n\nFirst.\n\nSecond.\n\n![p1](assets/image-1.png)\n\n![p2](assets/image-2.jpg)\n"
        );
        assert_eq!(
            insert_images_into_source("A\r\n\r\nB\r\n", 1, &one),
            "A\r\n\r\n![pic](assets/image-1.png)\r\n\r\nB\r\n"
        );
    }

    #[test]
    fn can_insert_image_refuses_read_mode_index_view() {
        // Read-mode index views (_目录.md / SUMMARY.md): refused.
        assert!(!Editor::can_insert_image_for_state(
            false, false, false, true, false, true, false, false
        ));
        // Read-mode regular note: allowed.
        assert!(Editor::can_insert_image_for_state(
            false, false, false, true, false, false, false, false
        ));
        // Source-mode index file (is_index_view() is false in source mode): allowed.
        assert!(Editor::can_insert_image_for_state(
            false, true, false, false, false, false, false, false
        ));
        // Split-mode index view targeting unlocked source pane: allowed.
        assert!(Editor::can_insert_image_for_state(
            false, true, false, false, false, true, false, false
        ));
        // Read-mode diff: refused.
        assert!(!Editor::can_insert_image_for_state(
            false, false, false, true, true, false, false, false
        ));
    }

    #[test]
    fn image_insert_queue_preserves_fifo_order_and_busy_state() {
        let mut st = ImageInsertState::default();
        assert!(!st.busy);
        assert_eq!(st.pending_count(), 0);

        st.enqueue(PendingImageJob {
            note_path: PathBuf::from("note.md"),
            kind: ImageJobKind::ClipboardBitmap {
                img: Image::from_bytes(ImageFormat::Png, vec![1]),
                ext: ".png",
            },
        });
        st.enqueue(PendingImageJob {
            note_path: PathBuf::from("note.md"),
            kind: ImageJobKind::Files {
                paths: vec![PathBuf::from("two.png")],
                read_drop_block: None,
            },
        });
        st.picking = true;
        st.refresh_busy();
        assert!(st.busy);
        assert_eq!(st.pending_count(), 2);

        let first = st.queue.pop_front().unwrap();
        assert!(matches!(first.kind, ImageJobKind::ClipboardBitmap { .. }));
        let second = st.queue.pop_front().unwrap();
        assert!(matches!(second.kind, ImageJobKind::Files { .. }));
        assert_eq!(st.pending_count(), 0);

        st.picking = false;
        st.refresh_busy();
        assert!(!st.busy);
    }

    /// Another program renames the folder, then the note, while two inserts wait:
    /// both the one in the write queue and the one behind it copy for the note
    /// where it is now, which is what the tab shows.
    #[test]
    #[cfg(feature = "shot")]
    fn waiting_image_inserts_follow_a_rename_by_another_program() {
        use crate::treedialogs::TreeOpJob;
        let dir = std::env::temp_dir().join(format!("marklore-image-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let mut cx = gpui::TestAppContext::single();
        let settings = dir.join("settings.json");
        let shell = crate::showcase::tests::headless_shell(&mut cx, settings, Some(vec![root.clone()]), false);
        shell.update(&mut cx, |s, window, cx| {
            let from = root.join("Old").join("a.md");
            let to = root.join("New").join("b.md");
            let ed = s.make_editor(from.clone(), "body".into(), Some(root.clone()), cx);
            s.insert_tab(from.clone(), ed.clone(), false, cx);
            s.tree_queue.push_back(TreeOpJob::ImportAssets {
                editor: ed.downgrade(),
                note: from.clone(),
                start: Box::new(|_, _, _| unreachable!("only its note is looked at")),
            });
            ed.update(cx, |e, _| {
                e.img_insert.enqueue(PendingImageJob {
                    note_path: from.clone(),
                    kind: ImageJobKind::Files { paths: vec![PathBuf::from("two.png")], read_drop_block: None },
                });
            });
            let renames = vec![
                (root.join("Old"), root.join("New")),
                (root.join("New").join("a.md"), to.clone()),
            ];
            s.on_disk_batch(crate::watch::Batch { renames, ..Default::default() }, window, cx);
            assert_eq!(ed.read(cx).file, to);
            let Some(TreeOpJob::ImportAssets { note, .. }) = s.tree_queue.pop_front() else {
                panic!("the insert still waits");
            };
            assert_eq!(image_job_target(&note, &ed.read(cx).file, true), ImageTarget::Note(to.clone()));
            assert_eq!(ed.read(cx).img_insert.queue[0].note_path, to);
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Which paths go along with a move, for the inserts that wait in their
    /// own editor.
    #[test]
    #[cfg(feature = "shot")]
    fn waiting_image_inserts_leave_a_name_in_other_letter_case() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-image-moved-{}", std::process::id()));
        let (moves, twins, rows) = crate::treedialogs::tests::suite::moved_paths(&dir);
        let steps: Vec<(String, String)> = moves
            .iter()
            .map(|(from, to)| (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned()))
            .collect();
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings.json"), None, false);
        shell.update(&mut cx, |s, _, cx| {
            let waiting: Vec<_> = rows.into_iter().map(|(path, after)| {
                let ed = s.make_editor(path.clone(), "body".into(), None, cx);
                s.insert_tab(path.clone(), ed.clone(), false, cx);
                ed.update(cx, |e, _| {
                    e.img_insert.enqueue(PendingImageJob {
                        note_path: path,
                        kind: ImageJobKind::Files { paths: vec![PathBuf::from("two.png")], read_drop_block: None },
                    });
                });
                (ed, after)
            }).collect();
            crate::treedialogs::remap_queued_paths(s, &steps, &twins, cx);
            for (ed, after) in waiting {
                assert_eq!(ed.read(cx).img_insert.queue[0].note_path, after);
            }
        }).unwrap();
        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The two places without text a caret can be in: the gap below a table,
    /// and a rule or HTML block selected whole. The images get a line of
    /// their own there, and one undo takes them back.
    #[test]
    #[cfg(feature = "shot")]
    fn images_go_into_a_gap_and_after_a_selected_block() {
        let two = [
            ImportedImage { url: "assets/image-1.png".into(), label: "p1".into() },
            ImportedImage { url: "assets/image-2.jpg".into(), label: "p2".into() },
        ];
        let lines = "![p1](assets/image-1.png)\n\n![p2](assets/image-2.jpg)\n";
        let table = "| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let rule = "Before.\n\n---\n\nAfter.\n";
        let html = "Before.\n\n<div>one</div>\n\nAfter.\n";
        let mut cx = gpui::TestAppContext::single();
        for (source, want) in [
            (table, format!("{table}\n{lines}")),
            (rule, format!("Before.\n\n---\n\n{lines}\nAfter.\n")),
            (html, format!("Before.\n\n<div>one</div>\n\n{lines}\nAfter.\n")),
        ] {
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        if source == table {
                            e.caret = Caret { path: TextPath { cell: Some((1, 1)), ..TextPath::top(0) }, at: 0 };
                            assert!(e.leave_table(true, cx), "a gap cursor sits below the table");
                        } else {
                            e.apply_node_landing(TextPath::top(1), cx);
                            assert_eq!(e.node_selected(), Some(&TextPath::top(1)));
                        }
                        e.commit_inserted_images_at(&two, None, cx);
                        assert_eq!(e.doc.save(), want);
                        e.undo(&crate::editor::Undo, w, cx);
                        assert_eq!(e.doc.save(), source);
                    });
                })
                .unwrap();
        }
    }

    #[test]
    fn pasted_image_label_follows_language_and_keeps_unique_filenames() {
        assert_eq!(pasted_image_label(), "粘贴图片");
        let en = marklore_core::i18n::lookup_en("粘贴图片").expect("en.tsv entry for 粘贴图片");
        assert_eq!(en, "Pasted image");

        let dir = std::env::temp_dir().join(format!("marklore-paste-lang-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.md");
        std::fs::write(&note, "# Note\n").unwrap();

        let zh_img = import_image_bytes(&note, b"\x89PNG\r\n\x1a\n1", ".png", pasted_image_label()).unwrap();
        let en_img = import_image_bytes(&note, b"\x89PNG\r\n\x1a\n2", ".png", en).unwrap();
        assert_ne!(zh_img.url, en_img.url);
        assert!(zh_img.url.starts_with("assets/image-") && zh_img.url.ends_with(".png"));
        assert!(en_img.url.starts_with("assets/image-") && en_img.url.ends_with(".png"));
        assert!(marklore_core::imginsert::format_image_markdown(&zh_img).starts_with("![粘贴图片](assets/image-"));
        assert!(marklore_core::imginsert::format_image_markdown(&en_img).starts_with("![Pasted image](assets/image-"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A queued insert copies only for its note, as confirmed moves remap
    /// it, and only while the tab shows that note: a tab that closed, or
    /// that a Save As after the move pointed elsewhere, copies nothing.
    #[test]
    fn queued_image_insert_follows_a_move_and_cancels_otherwise() {
        let old = Path::new("lib/Old.md");
        let moved = Path::new("lib/Sub/Old.md");
        let moves = vec![("lib/Old.md".to_string(), "lib/Sub/Old.md".to_string())];
        let alone = CaseTwins::read::<&Path>([]);
        let target = remapped_note(old, &moves, &alone);
        assert_eq!(target, moved);
        assert_eq!(image_job_target(&target, moved, true), ImageTarget::Note(moved.to_path_buf()));
        // A note the move did not touch keeps its path.
        assert_eq!(remapped_note(Path::new("lib/Other.md"), &moves, &alone), Path::new("lib/Other.md"));
        // The old path gone is no reason to follow the tab: unmapped, it
        // refuses.
        assert_eq!(image_job_target(old, moved, true), ImageTarget::Retargeted);
        // Save As after the move: the tab shows another note now.
        assert_eq!(image_job_target(&target, Path::new("lib/Saved As.md"), true), ImageTarget::Retargeted);
        assert_eq!(image_job_target(old, old, true), ImageTarget::Note(old.to_path_buf()));
        assert_eq!(image_job_target(old, old, false), ImageTarget::Closed);
    }
}
