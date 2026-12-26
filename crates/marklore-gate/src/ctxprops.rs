//! Context-menu integration for heading/block anchor links (`复制指向这里的链接`)
//! and note properties (`添加属性`, `添加默认属性`), including the first-property
//! inline prompt on notes without front matter (`src/rich/properties.js::firstProperty`
//! / `askProperty`, `src/app.js::propertyActions`, `src/link-here.js`).

#[cfg(feature = "shot")]
use std::cell::Cell;

use std::collections::HashSet;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, Pixels, Point, Window, div, px};
use marklore_core::ctxanchor::{
    AnchorInsertEffect, AnchorPlacement, AnchorSpot, AnchorTarget, LocalTimestamp,
    anchor_spot_at_block, collect_taken_anchor_ids, format_file_anchor_link, merge_template,
    suggest_anchor_id, template_has_additions,
};
use marklore_core::edit::{Caret, TextPath};
use marklore_core::i18n::{t, tf};
use marklore_core::properties::StampTime;

use crate::ctxmenu::{CtxAction, MenuEntry};
use crate::dialog::Dialog;
use crate::editor::Editor;
use crate::find::FindInput;
use crate::propcard::PropEdit;
use crate::shell_style::{layout, radius, space};

/// Anchor target context for `复制指向这里的链接` when opening the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorCtx {
    pub spot: AnchorSpot,
    pub has_file: bool,
}

/// Captured target and document snapshot while the `锚点名称` dialog is open.
pub(crate) struct AnchorPrompt {
    pub label: String,
    pub placement: AnchorPlacement,
    pub taken: HashSet<String>,
    pub note_text: String,
}

#[cfg(feature = "shot")]
thread_local! {
    static SCRIPT_NOW: Cell<Option<StampTime>> = const { Cell::new(None) };
}

#[cfg(feature = "shot")]
pub(crate) fn set_script_now(ts: Option<StampTime>) {
    SCRIPT_NOW.with(|c| c.set(ts));
}

pub(crate) fn stamp_from_local(ts: LocalTimestamp) -> StampTime {
    StampTime {
        year: ts.year,
        month: ts.month,
        day: ts.day,
        hour: ts.hour,
        minute: ts.minute,
        second: 0,
        millisecond: 0,
        offset_minutes: StampTime::now().offset_minutes,
    }
}

fn env_now() -> Option<String> {
    std::env::var("MARKLORE_NOW").ok()
}

pub(crate) fn current_now() -> LocalTimestamp {
    #[cfg(feature = "shot")]
    if let Some(ts) = SCRIPT_NOW.with(Cell::get) {
        return ts.to_local_timestamp();
    }
    if let Some(val) = env_now() {
        if let Some(ts) = LocalTimestamp::parse_datetime(&val) {
            return ts;
        }
    }
    LocalTimestamp::now()
}

pub(crate) fn current_stamp_now() -> StampTime {
    #[cfg(feature = "shot")]
    if let Some(ts) = SCRIPT_NOW.with(Cell::get) {
        return ts;
    }
    if let Some(val) = env_now() {
        if let Some(ts) = StampTime::parse(&val)
            .or_else(|| LocalTimestamp::parse_datetime(&val).map(stamp_from_local))
        {
            return ts;
        }
    }
    StampTime::now()
}

/// Inserts `复制指向这里的链接` into the link section of the context menu
/// (only outside tables, when the pointer lands on a heading or anchored block).
pub fn with_anchor_entry(
    mut items: Vec<MenuEntry>,
    anchor: Option<&AnchorCtx>,
    in_table: bool,
) -> Vec<MenuEntry> {
    let Some(ctx) = anchor.filter(|_| !in_table) else {
        return items;
    };
    let entry = MenuEntry::Item {
        id: "ctx-copy-anchor",
        label: t("复制指向这里的链接"),
        shortcut: "",
        action: CtxAction::CopyAnchorLink,
        disabled: !ctx.has_file,
    };
    let has_link_section = items.iter().any(|e| {
        matches!(
            e,
            MenuEntry::Item {
                action: CtxAction::EditLink | CtxAction::OpenLink | CtxAction::RemoveLink,
                ..
            }
        )
    });
    if has_link_section {
        let at = items
            .iter()
            .position(|e| matches!(e, MenuEntry::Separator))
            .unwrap_or(items.len());
        items.insert(at, entry);
    } else {
        items.splice(0..0, [entry, MenuEntry::Separator]);
    }
    items
}

/// Appends Electron's note-level property actions (`添加属性`, `添加默认属性`)
/// after a separator at the bottom of the context menu when applicable.
pub fn with_property_entries(
    mut items: Vec<MenuEntry>,
    has_front: bool,
    can_add_defaults: bool,
    editable: bool,
    composing: bool,
) -> Vec<MenuEntry> {
    let disabled = !editable || composing;
    let mut extra = Vec::new();
    if !has_front {
        extra.push(MenuEntry::Item {
            id: "ctx-add-property",
            label: t("添加属性"),
            shortcut: "",
            action: CtxAction::AddProperty,
            disabled,
        });
    }
    if can_add_defaults {
        extra.push(MenuEntry::Item {
            id: "ctx-add-default-properties",
            label: t("添加默认属性"),
            shortcut: "",
            action: CtxAction::AddDefaultProperties,
            disabled,
        });
    }
    if extra.is_empty() {
        return items;
    }
    if !items.is_empty() && !matches!(items.last(), Some(MenuEntry::Separator)) {
        items.push(MenuEntry::Separator);
    }
    items.extend(extra);
    items
}

pub(crate) fn note_title_from_path(path: &std::path::Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let raw = path.to_string_lossy();
    let mut parts = raw.rsplit(['/', '\\']);
    let file_name = parts.next().unwrap_or("");
    if parts.next().is_some_and(|dir| dir.starts_with("marklore-untitled-")) {
        return String::new();
    }
    match file_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => file_name.to_string(),
    }
}

impl Editor {
    /// Resolves `复制指向这里的链接` target at `pos` / `hit_path`.
    pub(crate) fn anchor_at_menu_pos(
        &self,
        pos: Point<Pixels>,
        hit_path: Option<&TextPath>,
    ) -> Option<AnchorCtx> {
        if self.is_diff() || self.is_generated_index() {
            return None;
        }
        let spot = hit_path
            .and_then(|p| anchor_spot_at_block(&self.doc, p))
            .or_else(|| {
                self.math_edit
                    .hits
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(_, b)| b.contains(&pos))
                    .and_then(|(p, _)| anchor_spot_at_block(&self.doc, p))
            })
            .or_else(|| {
                self.math_edit
                    .atom_hits
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(_, b)| b.contains(&pos))
                    .and_then(|(p, _)| anchor_spot_at_block(&self.doc, p))
            })
            .or_else(|| {
                self.fold_hits
                    .borrow()
                    .iter()
                    .rev()
                    .find(|(_, b)| b.contains(&pos))
                    .and_then(|(p, _)| anchor_spot_at_block(&self.doc, p))
            })
            .or_else(|| {
                (0..self.doc.blocks.len())
                    .find(|&i| {
                        self.list
                            .bounds_for_item(i)
                            .is_some_and(|b| b.contains(&pos))
                    })
                    .and_then(|i| anchor_spot_at_block(&self.doc, &TextPath::top(i)))
            })?;
        let has_file = !self.file.as_os_str().is_empty() && self.file.is_file();
        Some(AnchorCtx { spot, has_file })
    }

    pub(crate) fn can_add_default_properties(&self) -> bool {
        let yaml = self.doc.frontmatter_yaml().unwrap_or("");
        let tpl = crate::settings::current().property_template;
        template_has_additions(yaml, &tpl)
    }

    pub(crate) fn copy_anchor_link(&mut self, target: &AnchorTarget, cx: &mut Context<Self>) {
        if self.file.as_os_str().is_empty() || !self.file.is_file() {
            self.show_toast(t("请先保存当前笔记，链接需要它的位置"), cx);
            return;
        }
        let link = format_file_anchor_link(&self.file, target);
        Self::write_clipboard_text(link, cx);
        self.show_toast(tf!("已复制指向“{}”的链接", target.label), cx);
    }

    pub(crate) fn activate_copy_anchor(
        &mut self,
        spot: AnchorSpot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file.as_os_str().is_empty() || !self.file.is_file() {
            self.show_toast(t("请先保存当前笔记，链接需要它的位置"), cx);
            return;
        }
        if let Some(id) = spot.id {
            self.copy_anchor_link(&AnchorTarget { id, label: spot.label }, cx);
            return;
        }
        let Some(placement) = spot.insert else {
            self.show_toast(t("这里无法加入锚点"), cx);
            return;
        };
        if !self.modes.rich_ok || self.modes.rich_blocked || self.is_diff() || self.is_generated_index() {
            self.show_toast(t("这里无法加入锚点"), cx);
            return;
        }
        let taken = collect_taken_anchor_ids(&self.doc);
        let note_text = self.note_text();
        let suggested = suggest_anchor_id(&spot.label, &taken, &note_text);
        self.open_anchor_dialog(
            AnchorPrompt { label: spot.label, placement, taken, note_text },
            &suggested,
            window,
            cx,
        );
    }

    fn read_or_isolated_snapshot(&self) -> Option<crate::undo::Snapshot> {
        if self.marked.is_some() {
            return None;
        }
        let mut snap = self.snapshot();
        // Read mode (reading_format = false) cannot undo structural snapshots
        // via Editor::undo unless raw_text is populated (`raw_top` in editor.rs).
        if !self.can_format() {
            snap.raw_text = Some(self.note_text());
        }
        Some(snap)
    }

    pub(crate) fn apply_anchor_insertion(
        &mut self,
        prompt: AnchorPrompt,
        id: String,
        cx: &mut Context<Self>,
    ) {
        if self.file.as_os_str().is_empty() || !self.file.is_file() {
            self.show_toast(t("请先保存当前笔记，链接需要它的位置"), cx);
            return;
        }
        let target_block = match &prompt.placement {
            AnchorPlacement::Before(p) | AnchorPlacement::InlineStart(p) => p.block,
        };
        let keep_scroll = (self.caret.path.block != target_block || !self.editable)
            .then(|| self.list.logical_scroll_top());
        let snap = self.read_or_isolated_snapshot();
        let Some(effect) = self.doc.insert_anchor(&prompt.placement, &id) else {
            self.show_toast(t("这里无法加入锚点"), cx);
            return;
        };
        if let Some(snap) = snap {
            self.push_undo(snap);
        }
        match effect {
            AnchorInsertEffect::TopBlockInserted { at } => {
                let shift_block = |b: &mut usize| {
                    if *b >= at {
                        *b += 1;
                    }
                };
                shift_block(&mut self.caret.path.block);
                if let Some(a) = &mut self.anchor {
                    shift_block(&mut a.path.block);
                }
                if let Some(b) = &mut self.open_block {
                    shift_block(b);
                }
                if let Some((p, _)) = &mut self.opened {
                    shift_block(&mut p.block);
                }
                if let Some((b, _)) = &mut self.quote_gap {
                    shift_block(b);
                }
                if let Some((p, _)) = &mut self.block_gap {
                    shift_block(&mut p.block);
                }
                if let Some(p) = &mut self.math_edit.open {
                    shift_block(&mut p.block);
                }
                if let Some(p) = &mut self.raw_block_open {
                    shift_block(&mut p.block);
                }
                if let Some(p) = &mut self.drag_state_mut().diagram_open {
                    shift_block(&mut p.block);
                }
                if let Some(p) = &mut self.pressed {
                    shift_block(&mut p.start.path.block);
                    shift_block(&mut p.end.path.block);
                }
                self.modes.folds.changed();
                self.edited_span(at, at + 1, cx);
            }
            AnchorInsertEffect::InBlock { block, inline_start } => {
                if let Some(ref p) = inline_start {
                    let shift = 2 * marklore_core::edit::ATOM.len_utf8();
                    if self.caret.path == *p {
                        self.caret.at += shift;
                    }
                    if let Some(a) = &mut self.anchor
                        && a.path == *p
                    {
                        a.at += shift;
                    }
                }
                self.edited_span(block, block + 1, cx);
            }
        }
        if let Some(top) = keep_scroll {
            self.reveal = 0;
            self.list.scroll_to(top);
        }
        self.undo.close();
        let link = format_file_anchor_link(&self.file, &AnchorTarget { id, label: prompt.label });
        Self::write_clipboard_text(link, cx);
        self.show_toast(t("已加入锚点并复制链接；保存本笔记后链接生效"), cx);
    }

    /// Prompts for a property (`src/rich/properties.js::askProperty`): on a note
    /// with front matter, unfolds the card and opens its add-row; on a note
    /// without front matter, opens the inline `.fm-first` prompt above block 0.
    pub(crate) fn ask_property(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_diff() || self.is_generated_index() || self.marked.is_some() || self.has_l3_modal() {
            return;
        }
        self.clear_index_focus();
        if self.modes.is_read() {
            self.set_mode(crate::modes::Mode::Edit, window, cx);
        }
        if !self.editable {
            return;
        }
        if self.prop_card.source_open == Some(0) {
            self.list.scroll_to_reveal_item(0);
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        if self.doc.has_frontmatter() {
            self.start_add_prop(0, window, cx);
            self.list.scroll_to_reveal_item(0);
            return;
        }
        self.commit_prop_edit(false, window, cx);
        self.open_prop_pair_editor(0, PropEdit::First, window, cx);
        self.list.scroll_to_reveal_item(0);
    }

    /// Merges the configured property template into the note's front matter
    /// (creating it at block 0 if absent), unfolds the properties card, and
    /// scrolls it into view (`src/app.js::propertyActions`).
    pub(crate) fn add_default_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_diff() || self.is_generated_index() || self.marked.is_some() || self.has_l3_modal() {
            return;
        }
        let can_edit_props =
            self.editable || (self.modes.is_read() && self.modes.rich_ok && !self.modes.rich_blocked);
        if !can_edit_props {
            return;
        }
        self.commit_prop_edit(false, window, cx);
        let title = note_title_from_path(&self.file);
        let now = current_now();
        let cur_yaml = self.doc.frontmatter_yaml().unwrap_or("").to_string();
        let tpl = crate::settings::current().property_template;
        let merged = merge_template(&cur_yaml, &tpl, &title, now);
        if merged == cur_yaml {
            return;
        }
        if self.doc.has_frontmatter() {
            if self.editable {
                if !self.apply_frontmatter_yaml(0, &merged, cx) {
                    return;
                }
            } else {
                let p = TextPath::top(0);
                let Some(src) = self.doc.frontmatter_source(&p) else {
                    return;
                };
                let parts = marklore_core::properties::split_frontmatter_block(src);
                let candidate = marklore_core::properties::join_frontmatter_block(
                    parts.lead,
                    &merged,
                    parts.tail,
                );
                if candidate == src {
                    return;
                }
                let snap = self.read_or_isolated_snapshot();
                if !self.doc.set_frontmatter_source(&p, candidate) {
                    return;
                }
                if let Some(snap) = snap {
                    self.push_undo(snap);
                }
                self.edited_frontmatter(0, cx);
            }
            self.prop_card.unfolded = true;
            self.list.scroll_to_reveal_item(0);
        } else {
            let snap = self.read_or_isolated_snapshot();
            if self.insert_frontmatter_and_open_inner(&merged, cx)
                && let Some(snap) = snap
            {
                self.push_undo(snap);
            }
        }
    }

    /// Inserts a new front-matter block at index 0, shifting block indices and
    /// list measurements accordingly, and unfolds the properties card.
    pub(crate) fn insert_frontmatter_and_open(&mut self, yaml: &str, cx: &mut Context<Self>) {
        let _ = self.insert_frontmatter_and_open_inner(yaml, cx);
    }

    /// Moves everything that holds a block index along with the note when a
    /// block goes in above it (`by` 1) or the top one goes away (`by` -1). What
    /// was in the block that went ends; the caret goes to the first text.
    fn shift_block_places(&mut self, by: isize) {
        let path = |mut p: TextPath| {
            p.block = p.block.checked_add_signed(by)?;
            Some(p)
        };
        let caret = |c: Caret| Some(Caret { path: path(c.path)?, at: c.at });
        self.caret = caret(self.caret.clone()).unwrap_or_else(|| Caret {
            path: self.doc.first_text_path().unwrap_or(TextPath::top(0)),
            at: 0,
        });
        self.anchor = self.anchor.take().and_then(caret);
        self.open_block = self.open_block.and_then(|b| b.checked_add_signed(by));
        self.opened = self.opened.take().and_then(|(p, r)| Some((path(p)?, r)));
        self.quote_gap = self.quote_gap.and_then(|(b, side)| Some((b.checked_add_signed(by)?, side)));
        self.block_gap = self.block_gap.take().and_then(|(p, side)| Some((path(p)?, side)));
        self.math_edit.open = self.math_edit.open.take().and_then(path);
        let diagram = self.drag_state_mut().diagram_open.take().and_then(path);
        self.drag_state_mut().diagram_open = diagram;
        self.pressed = self.pressed.take().and_then(|mut r| {
            r.start = caret(r.start)?;
            r.end = caret(r.end)?;
            Some(r)
        });
        self.raw_block_open = self.raw_block_open.take().and_then(path);
        self.doc.set_open_raw_block(self.raw_block_open.clone());
        self.cells.sel = self.cells.sel.take().and_then(|mut rect| {
            rect.table = path(rect.table)?;
            Some(rect)
        });
        let folds = &mut self.modes.folds;
        folds.code_open = std::mem::take(&mut folds.code_open).into_iter().filter_map(path).collect();
        folds.code_unwrapped = std::mem::take(&mut folds.code_unwrapped).into_iter().filter_map(path).collect();
    }

    /// Takes the front-matter block away, as part of the last undo step, and
    /// moves what stands below it up by one.
    pub(crate) fn remove_frontmatter_block(&mut self, cx: &mut Context<Self>) {
        self.modes.note_press_change(0..self.doc.blocks.len());
        let alone = self.doc.blocks.len() == 1;
        if !self.doc.remove_frontmatter() {
            return;
        }
        self.clear_image_on_history(cx);
        self.shift_block_places(-1);
        self.prop_card.source_open = None;
        self.prop_card.focused_target = None;
        // What is being typed for one more property becomes the first one.
        self.prop_card.editing =
            matches!(self.prop_card.editing, Some(PropEdit::Add { .. })).then_some(PropEdit::First);
        self.modes.folds.changed();
        self.undo.close();
        if let Some(ix) = self.index_view.as_mut() {
            ix.mark_dirty();
        } else {
            if !alone {
                self.list.splice(0..1, 0);
            }
            self.list.remeasure_items(0..1);
            self.sync_prop_card_leading_h1();
        }
        self.finish_frontmatter_mutation(cx);
    }

    /// Takes away the front matter whose last line went in the source editor,
    /// so that undo brings its properties back in one step.
    pub(crate) fn take_away_emptied_frontmatter(&mut self, cx: &mut Context<Self>) {
        self.prop_card.source_emptied = false;
        if !self.editable || self.marked.is_some() || !self.doc.frontmatter_emptied() {
            return;
        }
        self.undo.drop_emptied_frontmatter_steps(&self.doc);
        self.remove_frontmatter_block(cx);
    }

    fn insert_frontmatter_and_open_inner(&mut self, yaml: &str, cx: &mut Context<Self>) -> bool {
        if !self.doc.insert_frontmatter(yaml) {
            return false;
        }
        self.shift_block_places(1);
        self.modes.folds.changed();
        self.undo.close();

        self.prop_card.unfolded = true;
        if let Some(ix) = self.index_view.as_mut() {
            ix.mark_dirty();
            if let Some(target_item) = ix.block_to_first_item.first().copied() {
                self.list.scroll_to_reveal_item(target_item);
            }
        } else {
            self.list.splice(0..0, 1);
            if self.list.item_count() > 1 {
                self.list.remeasure_items(1..2);
            }
            self.sync_prop_card_leading_h1();
            self.list.scroll_to_reveal_item(0);
        }
        self.finish_frontmatter_mutation(cx);
        true
    }

    /// Renders the inline `.fm-first` key/value prompt above block 0 when adding
    /// the first property to a note without front matter.
    pub(crate) fn render_first_property_prompt(&self) -> Option<AnyElement> {
        if !matches!(self.prop_card.editing, Some(PropEdit::First)) || self.doc.has_frontmatter() {
            return None;
        }
        let p = crate::theme::palette();
        let n = f32::from(self.style.size);

        let sm = crate::shell_style::ui_scale().sm;
        Some(
            div()
                .w_full()
                .relative()
                .mb(px(0.6 * n))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .when(cfg!(feature = "shot"), |d| {
                    #[cfg(feature = "shot")]
                    {
                        d.child(crate::chromefont::probe("first-prop-prompt"))
                    }
                    #[cfg(not(feature = "shot"))]
                    d
                })
                .child(self.render_prop_pair_row(
                    crate::shell_style::ui_scale().row_h,
                    crate::shell_style::space::S2,
                    crate::shell_style::space::S2,
                    p.bg,
                ))
                .into_any_element(),
        )
    }
}

/// The anchor dialog's card without its footer: the insert-form frame adds
/// the buttons and their keyboard focus (`toolbar_form.rs`).
pub(crate) fn render_anchor_dialog_card(
    prompt: &AnchorPrompt,
    field: &Entity<FindInput>,
    error: Option<&'static str>,
    window: &Window,
    cx: &mut Context<Editor>,
) -> Dialog {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    let sm = crate::shell_style::ui_scale().sm;
    let border = if error.is_some() {
        p.danger
    } else if field.read(cx).is_focused(window) {
        p.accent
    } else {
        p.line
    };
    let mut card = Dialog::new("anchor-dialog").title(t("复制指向这里的链接"));
    if !prompt.label.is_empty() {
        card = card.child(
            div()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(p.muted)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(prompt.label.clone()),
        );
    }
    card = card
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::S1))
                .child(
                    div()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .text_color(p.ink)
                        .child(t("锚点名称")),
                )
                .child(
                    div()
                        .h(px(crate::shell_style::ui_scale().control_h))
                        .px(px(space::S2))
                        .bg(p.bg)
                        .border_1()
                        .border_color(border)
                        .rounded(px(radius::SM))
                        .flex()
                        .items_center()
                        .relative()
                        .children(crate::dialog::focus_target(field.read(cx).is_focused(window)))
                        .child(field.clone()),
                ),
        )
        .child(
            div()
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.muted)
                .child(t("将在这一段上方加入锚点，保存本笔记后，其他笔记中的链接即可跳到这里。")),
        );
    if let Some(err) = error {
        card = card.child(
            div()
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.danger)
                .child(err),
        );
    }
    card
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut gpui::App,
) -> Option<Result<String, String>> {
    match cmd {
        "right-click-block" | "anchor-dialog-state" | "anchor-dialog-press" => {
            Some(script_step(handle, cmd, arg, cx))
        }
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut gpui::App,
) -> Result<String, String> {
    match cmd {
        "right-click-block" => {
            let ix: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("bad block index {arg:?}"))?;
            let ed = handle.entity(cx)?.read(cx);
            let bounds = ed
                .list
                .bounds_for_item(ix)
                .ok_or_else(|| format!("block {ix} is not on screen"))?;
            let position = bounds.center();
            let any: gpui::AnyWindowHandle = (*handle).into();
            let modifiers = gpui::Modifiers::default();
            cx.update_window(any, |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                        button: gpui::MouseButton::Right,
                        position,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                        button: gpui::MouseButton::Right,
                        position,
                        modifiers,
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        "anchor-dialog-state" => {
            let ed = handle.entity(cx)?.clone();
            cx.update_window(handle.0.into(), |_, window, cx| {
                Ok(ed.read(cx).anchor_dialog_debug_state(window, cx))
            })
            .map_err(|e| e.to_string())?
        }
        "anchor-dialog-press" => {
            let ed = handle.entity(cx)?.clone();
            let act = arg.trim().to_ascii_lowercase();
            cx.update_window(handle.0.into(), |_, window, cx| {
                ed.update(cx, |e, cx| match act.as_str() {
                    "confirm" | "ok" | "submit" => {
                        e.submit_toolbar_form(window, cx);
                        Ok(String::new())
                    }
                    "cancel" => {
                        e.close_editing_tools(window, cx);
                        Ok(String::new())
                    }
                    _ => Err(format!("expected confirm or cancel, got {arg:?}")),
                })
            })
            .map_err(|e| e.to_string())?
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctxmenu::{build_entries_with_link, find_entry_by_name, step_selection};
    use crate::imginsert::with_image_entry;
    use crate::linkbox::LinkTarget;
    use crate::tablemenu::with_table_entries;

    fn labels(entries: &[MenuEntry]) -> Vec<&'static str> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect()
    }

    fn disableds(entries: &[MenuEntry]) -> Vec<(&'static str, bool)> {
        entries
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { label, disabled, .. }
                | MenuEntry::Submenu { label, disabled, .. } => Some((*label, *disabled)),
                MenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menu_assembly_includes_anchor_and_properties_in_electron_order() {
        let anchor = AnchorCtx {
            spot: AnchorSpot {
                id: Some("sec".into()),
                label: "Sec".into(),
                insert: None,
            },
            has_file: true,
        };
        let target = LinkTarget {
            path: TextPath::top(0),
            range: 0..4,
            existing: true,
            href: "https://example.com".into(),
            title: String::new(),
        };

        // Heading with link + no front matter
        let items = build_entries_with_link(true, false, true, false, Some(&target), false);
        let items = with_anchor_entry(items, Some(&anchor), false);
        let items = with_table_entries(items, false, true, false);
        let items = with_image_entry(items, false, true, false);
        let items = with_property_entries(items, false, true, true, false);
        assert_eq!(
            labels(&items),
            [
                "编辑链接",
                "打开链接",
                "移除链接",
                "复制指向这里的链接",
                "---",
                "插入表格",
                "插入图片",
                "---",
                "剪切",
                "复制",
                "粘贴",
                "---",
                "全选",
                "---",
                "添加属性",
                "添加默认属性",
            ]
        );

        // Plain heading (no link) + partial front matter
        let items = build_entries_with_link(true, false, true, false, None, false);
        let items = with_anchor_entry(items, Some(&anchor), false);
        let items = with_table_entries(items, false, true, false);
        let items = with_image_entry(items, false, true, false);
        let items = with_property_entries(items, true, true, true, false);
        assert_eq!(
            labels(&items),
            [
                "复制指向这里的链接",
                "---",
                "插入表格",
                "插入图片",
                "---",
                "剪切",
                "复制",
                "粘贴",
                "---",
                "全选",
                "---",
                "添加默认属性",
            ]
        );

        // Full front matter (all defaults present) -> no property entries
        let items = build_entries_with_link(true, false, true, false, None, false);
        let items = with_table_entries(items, false, true, false);
        let items = with_image_entry(items, false, true, false);
        let items = with_property_entries(items, true, false, true, false);
        assert_eq!(
            labels(&items),
            ["插入表格", "插入图片", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
    }

    #[test]
    fn unsaved_anchor_and_readonly_properties_are_disabled_and_navigable() {
        let unsaved = AnchorCtx {
            spot: AnchorSpot {
                id: Some("sec".into()),
                label: "Sec".into(),
                insert: None,
            },
            has_file: false,
        };
        let items = build_entries_with_link(false, false, true, false, None, false);
        let items = with_anchor_entry(items, Some(&unsaved), false);
        let items = with_property_entries(items, false, true, false, false);
        assert_eq!(
            disableds(&items),
            [
                ("复制指向这里的链接", true),
                ("剪切", true),
                ("复制", true),
                ("粘贴", true),
                ("全选", false),
                ("添加属性", true),
                ("添加默认属性", true),
            ]
        );
        // Keyboard navigation lands only on 全选 (index 6).
        assert_eq!(step_selection(&items, None, true), Some(6));
        assert_eq!(step_selection(&items, Some(6), true), Some(6));

        let editable_items = with_property_entries(
            build_entries_with_link(true, false, true, false, None, false),
            false,
            true,
            true,
            false,
        );
        assert!(find_entry_by_name(&editable_items, "添加属性").is_some());
        assert!(find_entry_by_name(&editable_items, "添加默认属性").is_some());
    }

    #[test]
    fn note_title_from_path_skips_untitled_and_strips_extension() {
        assert_eq!(note_title_from_path(std::path::Path::new("")), "");
        let tmp_untitled = std::env::temp_dir().join("marklore-untitled-123-1").join("未命名.md");
        assert_eq!(note_title_from_path(&tmp_untitled), "");
        assert_eq!(
            note_title_from_path(std::path::Path::new("C:\\Temp\\marklore-untitled-123-1\\未命名.md")),
            ""
        );
        assert_eq!(
            note_title_from_path(std::path::Path::new("/tmp/marklore-untitled-123-1/未命名.md")),
            ""
        );
        assert_eq!(
            note_title_from_path(std::path::Path::new("C:\\notes\\Ideas #1.md")),
            "Ideas #1"
        );
    }
}
