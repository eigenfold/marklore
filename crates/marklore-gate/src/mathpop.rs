//! The formula popover: a formula is edited in a floating box while it stays
//! drawn in the page (Notion's equation editor), so the page never reflows
//! the way swapping a formula for its source did.
//!
//! A click on a formula opens it, as does Enter on one selected with the
//! arrows; `$$` + Enter, a new `$…$` and the bubble's formula button open the
//! formula just made. The page draws the source as typed whenever it reads
//! as a formula, else keeps the last one that did, the box saying what is
//! wrong. Enter (inline) or Ctrl+Enter (display) commits, as does a click
//! anywhere else; Escape puts the formula back as it was. The whole edit is
//! one step of the note's undo; an emptied formula is removed.
//!
//! The text box is Source mode's buffer (`sourcebuf.rs`: selection, undo
//! grouped as typing is, input method compositions) with its line helpers
//! (`source.rs`), drawn here at the box's width.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId,
    Entity, EntityInputHandler, FocusHandle, Focusable, Font, GlobalElementId, InspectorElementId, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, Pixels, Point, SharedString, Style, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, WeakEntity, Window, WrappedLine, actions, canvas, div, fill, point, px, relative,
    size,
};
use marklore_core::Inline;
use marklore_core::edit::{ATOM, Caret, Flat, TextPath};
use marklore_core::mathblock::without_blank_lines;

use crate::editor::{
    Backspace, Copy, Cut, Delete, DeleteWordLeft, DeleteWordRight, DocEnd, DocStart, Down, EditLink, Editor, End, Enter,
    FindNext, FindPrev, Home, Left, OpenFind, PageDown, PageUp, Paste, Redo, Right, SelectAll, SelectDown, SelectEnd,
    SelectHome, SelectLeft, SelectRight, SelectUp, SelectWordLeft, SelectWordRight, ShiftEnter, Snapshot, Tab, ToggleBold,
    ToggleItalic, Undo, Up, WordLeft, WordRight,
};
use crate::editor::hitmap::HitMap;
use crate::settings_ui::TemplateInput;
use crate::floating::{Align, AnchoredOverlay, FloatSlot, FloatSpec, Popup, Side};
use crate::shell_style::{layout, radius, space};
use crate::find::input_drag::{Drag, DragInput, Field};
use crate::source::wrapgeom::{self, PaintedLine, painted_index_at, row_edge_offset, vertical_target};
use crate::source::{from16, to16};
use crate::sourcebuf::{Buffer, Kind, Splice};
use crate::textblock::{BlockLayout, formula};

actions!(mathpop, [MathCommit, MathCancel, MathSave]);

/// Keys of the box that differ from the editor's (whose bindings it
/// otherwise shares: the box sits inside the editor's key context).
pub fn bind_keys(cx: &mut App) {
    let c = Some("MathPop");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-enter", MathCommit, c),
        KeyBinding::new("ctrl-s", MathSave, c),
        KeyBinding::new("escape", MathCancel, c),
        KeyBinding::new("shift-enter", ShiftEnter, c),
    ]);
}

/// The formula being edited: inline (its block and offset) or a display
/// formula (its block).
#[derive(Clone, Debug, PartialEq)]
pub enum PopTarget {
    Inline { path: TextPath, at: usize },
    Display(TextPath),
}

impl PopTarget {
    pub fn path(&self) -> &TextPath {
        match self {
            PopTarget::Inline { path, .. } | PopTarget::Display(path) => path,
        }
    }
}

/// Where the formula box may go, set by the editor after each paint and
/// read by `MathPopView` (`floating.rs`).
#[derive(Default)]
pub(crate) struct PopPlace {
    viewport: Cell<Option<Bounds<Pixels>>>,
    avoid: RefCell<Vec<Bounds<Pixels>>>,
    slot: FloatSlot,
}

/// Isolated formula popover view mounted as a sibling of `Editor` so
/// selection drags and typing inside the input never notify `Editor`.
pub struct MathPopView {
    input: Entity<MathInput>,
    window_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    place: Rc<PopPlace>,
    font: Font,
    display: bool,
    fresh: bool,
    can_upgrade: bool,
    empty: bool,
    error: Option<String>,
}

pub struct MathPop {
    pub target: PopTarget,
    /// The source when the box opened (Escape puts it back).
    pub original: String,
    pub input: Entity<MathInput>,
    pub input_focus: FocusHandle,
    draft: Rc<RefCell<String>>,
    /// What the page draws: the last source that read as a formula.
    pub preview: String,
    /// Why the source as typed does not (the box shows it).
    pub error: Option<String>,
    /// The note before a formula made just now (`$$` + Enter, the bubble):
    /// making and editing it is one undo step.
    pub made: Option<Snapshot>,
    /// Pre-rule-trigger snapshot (`$$` before typing `Space`), used for undo on commit
    /// while `made` (`$$ `) is used for Escape cancellation.
    pub undo_before: Option<Snapshot>,
    /// Made just now, from a line that held only its delimiters: emptied,
    /// that line comes back rather than nothing.
    pub fresh: bool,
    /// Upgraded from an inline `$` on a line that already held other content
    /// (splitting it into text + display math), or put in from the toolbar:
    /// committing empty restores `made` rather than leaving a dangling empty line.
    pub empty_restores_made: bool,
    /// The box holds no source (the formula goes on commit).
    pub empty: bool,
    /// The formula's box: relative to its text block (inline), its size
    /// (display); as last painted.
    pub anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Last painted anchor rect in window coordinates.
    pub window_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The popover's own box, as last painted.
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) place: Rc<PopPlace>,
    pub(crate) view: Entity<MathPopView>,
    pub want_focus: bool,
    pub saw_focus: bool,
}

impl MathPop {
    /// The box and the source typed in it so far.
    pub(crate) fn typed(&self) -> (gpui::EntityId, String) {
        (self.input.entity_id(), self.draft.borrow().clone())
    }
}

/// A structural change either stays under one top-level block or shifts the suffix.
pub(crate) fn math_press_paths(first: usize, old_len: usize, new_len: usize) -> Range<usize> {
    first..if old_len == new_len { first + 1 } else { old_len }
}

/// The snapshot undoes the insertion or replacement that opened this popover.
#[cfg(test)]
pub(crate) fn rollback_press_paths(now: &[marklore_core::Entry], then: &[marklore_core::Entry], block: usize) -> Range<usize> {
    // The split may have also shortened the paragraph before the formula.
    let first = now.iter().zip(then).position(|(a, b)| a.block != b.block).unwrap_or(block).min(block);
    math_press_paths(first, now.len(), then.len())
}

/// An empty inline placeholder can disappear even when there is no edit to undo.
#[cfg(test)]
pub(crate) fn math_pop_changes(before: &[marklore_core::Entry], after: &[marklore_core::Entry], removed_inline: bool) -> (bool, bool) {
    let undo = before.len() != after.len() || before.iter().zip(after).any(|(a, b)| a.block != b.block);
    (undo, undo || removed_inline)
}

impl Editor {
    /// The source the page draws for the inline formula at `path`, offset
    /// `at`, while it is being edited.
    pub(crate) fn preview_flat(&self, path: &TextPath, mut flat: Rc<Flat>) -> Rc<Flat> {
        if let Some(pop) = &self.math_pop
            && let PopTarget::Inline { path: p, at } = &pop.target
            && p == path
            && let Some(i) = flat.atom_index(*at)
            && let Some(Inline::Math { tex, .. }) = Rc::make_mut(&mut flat).atoms.get_mut(i)
        {
            tex.clone_from(&pop.preview);
        }
        flat
    }

    /// The source the page draws for the display formula at `path`.
    pub(crate) fn display_preview(&self, path: &TextPath) -> Option<&str> {
        let pop = self.math_pop.as_ref()?;
        (pop.target == PopTarget::Display(path.clone())).then_some(pop.preview.as_str())
    }

    pub(crate) fn math_pop_bounds(&self) -> Option<Bounds<Pixels>> {
        self.math_pop.as_ref().and_then(|p| p.bounds.get())
    }

    pub(crate) fn math_pop_view(&self) -> Option<Entity<MathPopView>> {
        self.math_pop.as_ref().map(|p| p.view.clone())
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn math_pop_input(&self) -> Option<Entity<MathInput>> {
        self.math_pop.as_ref().map(|p| p.input.clone())
    }

    pub(crate) fn pending_math_note_text(&self) -> Option<String> {
        let Some(pop) = self.math_pop.as_ref() else {
            return self.pending_open_math_text();
        };
        let typed = pop.draft.borrow();
        // Left empty, the formula goes again: the note is as it was before it.
        if pop.fresh && pop.empty_restores_made && typed.trim().is_empty() {
            let before = pop.undo_before.as_ref().or(pop.made.as_ref())?;
            return Some(self.undo.snapshot_text(before, &mut self.doc.clone()));
        }
        apply_pending_math_to_doc(
            &self.doc,
            &pop.target,
            &typed,
            &pop.original,
            pop.fresh,
            pop.empty_restores_made,
        )
    }

    /// Before the tab, the view or the window is left: the box takes in what is typed.
    pub(crate) fn leave_math_pop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.math_pop.as_ref().is_some_and(|p| p.input_focus.is_focused(window)) {
            window.focus(&self.focus, cx);
        }
        self.finish_math_pop(true, cx);
    }

    /// Whether the press at `at` of `path` lands on the formula being edited.
    pub(crate) fn on_math_pop_formula(&self, path: &TextPath, at: usize) -> bool {
        self.math_pop.as_ref().is_some_and(|p| p.target == PopTarget::Inline { path: path.clone(), at })
    }

    /// Whether the press on display formula `path` lands on the one being edited.
    pub(crate) fn on_math_pop_display(&self, path: &TextPath) -> bool {
        self.math_pop.as_ref().is_some_and(|p| p.target == PopTarget::Display(path.clone()))
    }

    /// Whether window position `pos` lands on the rendered formula currently open in the popover.
    pub(crate) fn math_pop_formula_contains(&self, pos: Point<Pixels>) -> bool {
        let Some(pop) = &self.math_pop else { return false };
        match &pop.target {
            PopTarget::Inline { path, .. } => {
                let Some((block_bounds, _)) = self.painted.get(path) else { return false };
                let Some(rel) = pop.anchor.get() else { return false };
                let screen = Bounds { origin: block_bounds.origin + rel.origin, size: rel.size };
                screen.contains(&pos)
            }
            PopTarget::Display(path) => self
                .math_edit
                .hits
                .borrow()
                .iter()
                .any(|(p, b)| p == path && b.contains(&pos)),
        }
    }

    fn math_pop_visible_viewport(&self) -> Bounds<Pixels> {
        let vb = self.list.viewport_bounds();
        let uncovered_top = (vb.top() + self.toolbar_cover()).min(vb.bottom());
        Bounds::from_corners(point(vb.left(), uncovered_top), vb.bottom_right())
    }

    /// Opens the box on the inline formula at `at` of `path` (`made`: the
    /// note before it was made just now).
    pub(crate) fn open_math_inline(&mut self, path: TextPath, at: usize, made: Option<Snapshot>, cx: &mut Context<Self>) -> bool {
        if !self.editable || self.marked.is_some() {
            return false;
        }
        let Some(Inline::Math { tex, .. }) = self.doc.flat(&path).and_then(|f| f.atom_at(at).cloned()) else { return false };
        let visible = self.math_pop_visible_viewport();
        let (anchor, window_anchor) = self
            .painted
            .get(&path)
            .map(|(block_bounds, lay)| {
                let rel = inline_rect(lay, at);
                let screen = Bounds {
                    origin: block_bounds.origin + rel.origin,
                    size: rel.size,
                };
                (rel, resolve_math_pop_anchor(true, Some(screen), visible))
            })
            .unzip();
        let window_anchor = window_anchor.flatten();
        self.anchor = Some(Caret { path: path.clone(), at });
        self.caret = Caret { path: path.clone(), at: at + ATOM.len_utf8() };
        self.start_math_pop(PopTarget::Inline { path, at }, tex, made, None, anchor, window_anchor, cx);
        true
    }

    /// Opens the box on the display formula at `path`.
    pub(crate) fn open_math_display(&mut self, path: TextPath, made: Option<Snapshot>, cx: &mut Context<Self>) -> bool {
        self.open_math_display_from_rule(path, made, None, cx)
    }

    pub(crate) fn open_math_display_from_rule(
        &mut self,
        path: TextPath,
        made: Option<Snapshot>,
        undo_before: Option<Snapshot>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editable || self.marked.is_some() {
            return false;
        }
        let Some(tex) = self.doc.math_display_tex(&path).map(str::to_string) else { return false };
        let visible = self.math_pop_visible_viewport();
        let hit_bounds = self
            .math_edit
            .hits
            .borrow()
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, b)| *b);
        let window_anchor = resolve_math_pop_anchor(true, hit_bounds, visible);
        let anchor = hit_bounds.map(|b| Bounds { origin: point(px(0.0), px(0.0)), size: b.size });
        self.anchor = None;
        self.caret = Caret { path: path.clone(), at: 0 };
        self.start_math_pop(PopTarget::Display(path), tex, made, undo_before, anchor, window_anchor, cx);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn start_math_pop(
        &mut self,
        target: PopTarget,
        tex: String,
        made: Option<Snapshot>,
        undo_before: Option<Snapshot>,
        anchor: Option<Bounds<Pixels>>,
        window_anchor: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let display = matches!(target, PopTarget::Display(_));
        let weak = cx.weak_entity();
        let (font, size) = (crate::shell_style::mono_font(cx), px(crate::shell_style::ui_scale().md.size));
        let draft = Rc::new(RefCell::new(tex.clone()));
        let draft_in = draft.clone();
        let input = cx.new(|cx| MathInput::new(weak, tex.clone(), display, font, size, draft_in, cx));
        let input_focus = input.read(cx).focus.clone();
        let block = target.path().block;
        let error = math_error(&tex, display);
        let empty = tex.trim().is_empty();
        let fresh = made.is_some();
        let can_upgrade = !display && fresh && target.path().cell.is_none();
        let ui_font = crate::shell_style::ui_font(cx);
        let window_anchor = Rc::new(Cell::new(window_anchor));
        let place = Rc::new(PopPlace::default());
        let bounds = Rc::new(Cell::new(None));
        let view = cx.new(|_| MathPopView {
            input: input.clone(),
            window_anchor: window_anchor.clone(),
            bounds: bounds.clone(),
            place: place.clone(),
            font: ui_font,
            display,
            fresh,
            can_upgrade,
            empty,
            error: error.clone(),
        });
        self.stored_marks = None;
        self.upstream = false;
        self.active = None;
        self.block_gap = None;
        self.quote_gap = None;
        self.math_pop = Some(MathPop {
            target,
            empty,
            preview: tex.clone(),
            original: tex,
            input,
            input_focus,
            draft,
            error,
            fresh,
            empty_restores_made: false,
            made,
            undo_before,
            anchor: Rc::new(Cell::new(anchor)),
            window_anchor,
            bounds,
            view,
            place,
            want_focus: true,
            saw_focus: false,
        });
        self.remeasure_block_keeping_reading_line(block);
        cx.notify();
    }

    /// The box's text changed: the page draws it if it reads as a formula.
    pub(crate) fn math_pop_changed(&mut self, cx: &mut Context<Self>) {
        let Some(pop) = self.math_pop.as_mut() else { return };
        let text = pop.input.read(cx).buf.text.clone();
        let display = matches!(pop.target, PopTarget::Display(_));
        let text = if display { text } else { text.replace(['\r', '\n'], " ") };
        let error = math_error(&text, display);
        let empty = text.trim().is_empty();
        pop.error = error.clone();
        pop.empty = empty;
        let preview_changed = error.is_none()
            && !empty
            && formula(&self.formulas, &text, display).is_some()
            && pop.preview != text;
        if preview_changed {
            pop.preview = text;
        }
        let view = pop.view.clone();
        view.update(cx, |v, cx| {
            v.empty = empty;
            v.error = error;
            cx.notify();
        });
        if preview_changed {
            let block = pop.target.path().block;
            self.remeasure_block_keeping_reading_line(block);
            cx.notify();
        }
    }

    /// Commits (`commit`) or cancels the box: the formula takes the source
    /// typed, or keeps the one it had; one undo step if the note changed.
    pub(crate) fn finish_math_pop(&mut self, commit: bool, cx: &mut Context<Self>) -> bool {
        let Some(pop) = self.math_pop.take() else { return false };
        let typed = pop.input.read(cx).buf.text.clone();
        let display = matches!(pop.target, PopTarget::Display(_));
        let block = pop.target.path().block;
        if !commit {
            if let Some(made) = pop.made {
                self.restore_made(made, block, cx);
            } else {
                match &pop.target {
                    PopTarget::Inline { path, at } => {
                        self.anchor = Some(Caret { path: path.clone(), at: *at });
                        self.caret = Caret { path: path.clone(), at: *at + ATOM.len_utf8() };
                    }
                    PopTarget::Display(path) => {
                        self.anchor = None;
                        self.caret = Caret { path: path.clone(), at: 0 };
                    }
                }
                self.remeasure_block_keeping_reading_line(block);
                self.active = None;
                cx.notify();
            }
            return true;
        }
        let tex = if display {
            typed
        } else {
            typed.replace(['\r', '\n'], " ")
        };
        let fresh = pop.fresh;
        let empty_restores_made = pop.empty_restores_made;
        let undo_snap = pop.undo_before.or(pop.made);
        let had_made = undo_snap.is_some();
        let before = undo_snap.unwrap_or_else(|| self.snapshot());
        let old_len = self.doc.blocks.len();
        let mut removed = false;
        let mut removed_inline = false;
        self.block_gap = None;
        self.quote_gap = None;
        match &pop.target {
            PopTarget::Inline { path, at } => {
                let trimmed = tex.trim();
                let len = if trimmed.is_empty() {
                    let len = self.doc.set_formula(path, *at, "");
                    removed_inline = len.is_some();
                    len
                } else if tex == pop.original && !had_made {
                    Some(ATOM.len_utf8())
                } else {
                    self.doc.set_formula(path, *at, &tex)
                };
                let len = len.unwrap_or(ATOM.len_utf8());
                self.anchor = None;
                self.caret = Caret { path: path.clone(), at: at + len };
            }
            PopTarget::Display(path) => {
                self.anchor = None;
                if tex.trim().is_empty() {
                    if fresh && empty_restores_made && had_made {
                        self.restore_made(before, block, cx);
                        return true;
                    } else if fresh {
                        // Made just now from a paragraph: that line comes back, empty.
                        self.doc.empty_math_display(path);
                        self.caret = Caret { path: path.clone(), at: 0 };
                    } else {
                        let prev = self.doc.text_paths().into_iter().rev().find(|p| p < path);
                        removed = self.doc.remove_math_display(path);
                        self.caret = match prev {
                            Some(p) => {
                                let at = self.doc.flat(&p).map_or(0, |f| f.text.len());
                                Caret { path: p, at }
                            }
                            None => Caret { path: self.doc.text_paths().into_iter().next().unwrap_or(TextPath::top(0)), at: 0 },
                        };
                    }
                } else {
                    self.doc.set_math_display_tex(path, &without_blank_lines(&tex));
                    self.caret = Caret { path: path.clone(), at: 0 };
                    if fresh {
                        if let Some((sib_path, b)) = self.doc.sibling_block(path, true)
                            && matches!(b, marklore_core::Block::Paragraph(_) | marklore_core::Block::Heading { .. })
                        {
                            self.caret = Caret { path: sib_path, at: 0 };
                        } else if self.has_valid_block_gap(path, true) {
                            self.block_gap = Some((path.clone(), true));
                        }
                    }
                }
            }
        }
        let paths = if removed || old_len != self.doc.blocks.len() { math_press_paths(block, old_len, self.doc.blocks.len()) } else { block..block };
        self.modes.note_press_change(paths);
        let undo_changed = !self.undo.same_blocks_live(&before.blocks, &self.doc);
        let paint_changed = undo_changed || removed_inline;
        if undo_changed {
            let dup = self.undo.past.last().is_some_and(|last| {
                last.caret == before.caret
                    && last.blocks.len() == before.blocks.len()
                    && last
                        .blocks
                        .iter()
                        .zip(&before.blocks)
                        .all(|(a, b)| a.same_ptr(b) || b.eq_entry(&a.to_entry(&self.doc), &self.doc))
            });
            if !dup {
                self.push_undo(before);
            }
            if old_len != self.doc.blocks.len() {
                self.edited_span(block.min(self.doc.blocks.len()), old_len, cx);
            } else {
                self.edited(block, cx);
            }
        } else {
            if paint_changed {
                self.bump_rev_follow_shadow();
                self.undo.sync_block(&self.doc, block, self.doc_rev());
            }
            if had_made {
                self.refresh_dirty(&self.doc.save());
            }
            self.remeasure_block_keeping_reading_line(block);
            self.active = None;
            cx.notify();
        }
        true
    }

    /// Puts back the note from before the formula at `block` was made.
    fn restore_made(&mut self, made: Snapshot, block: usize, cx: &mut Context<Self>) {
        let old_len = self.doc.blocks.len();
        let first = self.undo.first_diff_live(&made.blocks, &self.doc).min(block);
        let new_len = made.blocks.len();
        self.modes.note_press_change(math_press_paths(first, old_len, new_len));
        let rev = self.doc_rev();
        let (lo, hi) = self.undo.apply_restore_live(&mut self.doc, made.blocks, rev);
        self.caret = made.caret;
        self.anchor = made.anchor;
        self.active = None;
        if old_len != self.doc.blocks.len() {
            self.edited_span(0, old_len, cx);
        } else {
            self.remeasure_block_keeping_reading_line(block);
            self.bump_rev();
            let (lo, old_hi, new_hi) = self.span_after_edit(lo, hi);
            self.follow_blocks(lo, old_hi, new_hi);
            cx.notify();
        }
        self.refresh_dirty(&self.doc.save());
        self.block_gap = made.block_gap;
        self.quote_gap = made.quote_gap;
        self.cells.sel = made.cells;
        // The whole note was selected: it holds for the revision set just now.
        if made.node_sel == Some(None) {
            self.set_node_sel(None);
        }
    }

    /// Typing `$` again inside an empty inline popover upgrades it to a
    /// display formula (`$$…$$`) at that position, even when the same line
    /// already holds earlier text or another inline formula.
    pub(crate) fn upgrade_math_pop_to_display(&mut self, cx: &mut Context<Self>) -> bool {
        let can_upgrade = match self.math_pop.as_ref() {
            Some(pop) => match &pop.target {
                PopTarget::Inline { path, .. } if path.cell.is_none() => {
                    matches!(self.doc.node(path), Some(marklore_core::Block::Paragraph(_) | marklore_core::Block::Heading { .. }))
                }
                _ => false,
            },
            None => false,
        };
        if !can_upgrade {
            return false;
        }
        let Some(pop) = self.math_pop.take() else { return false };
        let PopTarget::Inline { path, at } = pop.target else {
            self.math_pop = Some(pop);
            return false;
        };
        let was_sole = matches!(self.doc.node(&path), Some(marklore_core::Block::Paragraph(_)))
            && !matches!(path.steps.last(), Some(marklore_core::edit::Step::Details(0)))
            && self.doc.flat(&path).is_some_and(|f| f.text.trim() == ATOM.to_string());
        let old_len = self.doc.blocks.len();
        let old_block = path.block;
        let Some(display_path) = self.doc.split_inline_atom_to_math_display(&path, at) else {
            self.math_pop = Some(MathPop { target: PopTarget::Inline { path, at }, ..pop });
            return false;
        };
        let new_len = self.doc.blocks.len();
        self.follow_blocks(old_block, old_block + 1, old_block + 1 + new_len - old_len);
        let made = pop.made.unwrap_or_else(|| self.snapshot());
        self.bump_rev_follow_shadow();
        self.refresh_dirty(&self.doc.save());
        self.active = None;
        if new_len != old_len {
            self.remeasure_block_keeping_reading_line(old_block);
            self.list.splice(old_block + 1..old_block + 1, new_len - old_len);
        }
        if crate::settings::current().formula_edit.display_uses_popover() {
            let opened = self.open_math_display(display_path, Some(made), cx);
            if let Some(p) = self.math_pop.as_mut() {
                p.empty_restores_made = !was_sole;
            }
            self.request_reveal();
            opened
        } else {
            self.push_undo(made);
            self.open_math_block(display_path, true, cx)
        }
    }

    /// Drops the box without touching the note (the note was replaced).
    pub(crate) fn drop_math_pop(&mut self) {
        if let Some(pop) = self.math_pop.take() {
            let b = pop.target.path().block;
            self.remeasure_block_keeping_reading_line(b);
        }
    }

    /// Drops an open math popover and context menu before replacing the note,
    /// restoring focus to the editor or source pane if either overlay held it.
    pub(crate) fn drop_overlays_on_doc_replace(&mut self, cx: &mut Context<Self>) {
        let pop_focus = self.math_pop.as_ref().map(|p| p.input_focus.clone());
        if pop_focus.is_some() {
            self.drop_math_pop();
        }
        let ctx = self.ctx_menu.take().map(|m| (m.focus, m.source_target));
        if pop_focus.is_none() && ctx.is_none() {
            return;
        }
        let ed = cx.entity().downgrade();
        cx.defer(move |cx| {
            for handle in cx.windows() {
                let _ = cx.update_window(handle, |_, window, cx| {
                    let pop_had = pop_focus.as_ref().is_some_and(|f| f.is_focused(window));
                    let ctx_had = ctx.as_ref().is_some_and(|(f, _)| f.is_focused(window));
                    if !pop_had && !ctx_had {
                        return;
                    }
                    let target = if ctx_had {
                        ctx.as_ref().and_then(|(_, src)| src.as_ref()).map(|s| s.read(cx).focus.clone())
                    } else {
                        None
                    }
                    .or_else(|| {
                        ed.read_with(cx, |e, cx| {
                            if e.modes.is_source() {
                                e.modes.source.as_ref().map(|s| s.read(cx).focus.clone())
                            } else {
                                None
                            }
                            .unwrap_or_else(|| e.focus.clone())
                        })
                        .ok()
                    });
                    if let Some(fh) = target {
                        window.focus(&fh, cx);
                        let _ = ed.update(cx, |_, cx| cx.notify());
                    }
                });
            }
        });
    }

    /// Each frame: focus moved into a box just opened; a box that lost its
    /// focus (another part of the window took it) commits.
    pub(crate) fn sync_math_pop_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pop) = self.math_pop.as_mut() else { return };
        let focus = pop.input_focus.clone();
        if pop.want_focus {
            pop.want_focus = false;
            window.focus(&focus, cx);
            return;
        }
        if focus.is_focused(window) {
            pop.saw_focus = true;
        } else if pop.saw_focus {
            let ed = cx.entity();
            window.defer(cx, move |_, cx| {
                ed.update(cx, |e, cx| e.finish_math_pop(true, cx));
            });
        }
    }

    /// A text block painted: the box follows its formula there.
    pub(crate) fn note_math_pop_paint(&self, path: &TextPath, lay: &BlockLayout) {
        if let Some(pop) = &self.math_pop {
            if let PopTarget::Inline { path: p, at } = &pop.target {
                if p == path {
                    pop.anchor.set(Some(inline_rect(lay, *at)));
                }
            }
        }
    }

    /// Tracks the formula's painted window-space anchor for `MathPopView`.
    pub(crate) fn inline_pop_element(&self, path: &TextPath) -> Option<AnyElement> {
        let pop = self
            .math_pop
            .as_ref()
            .filter(|p| matches!(&p.target, PopTarget::Inline { path: q, .. } if q == path))?;
        Some(pop_anchor_tracker(pop, false))
    }

    /// The text block `el` at `path`, with the box beside its formula if it
    /// is the one being edited.
    pub(crate) fn with_inline_pop(&self, path: &TextPath, el: AnyElement) -> AnyElement {
        let Some(overlay) = self.inline_pop_element(path) else {
            return el;
        };
        div()
            .relative()
            .w_full()
            .child(el)
            .child(overlay)
            .into_any_element()
    }

    /// Updates the math popover's window-space anchor after `sync_hit_geometry`,
    /// hiding it whenever its block is virtualized out or scrolled off-screen.
    pub(crate) fn sync_math_pop_anchor(&self, window: &mut Window, cx: &mut App) {
        let Some(pop) = &self.math_pop else { return };
        let in_list = self.list.bounds_for_item(pop.target.path().block).is_some();
        let raw_anchor = if in_list {
            match &pop.target {
                PopTarget::Inline { path, .. } => self.painted.get(path).and_then(|(block_bounds, _)| {
                    pop.anchor.get().map(|rel| Bounds {
                        origin: block_bounds.origin + rel.origin,
                        size: rel.size,
                    })
                }),
                PopTarget::Display(path) => self
                    .math_edit
                    .hits
                    .borrow()
                    .iter()
                    .find(|(p, _)| p == path)
                    .map(|(_, b)| *b),
            }
        } else {
            None
        };
        let next = resolve_math_pop_anchor(in_list, raw_anchor, self.math_pop_visible_viewport());
        let viewport = Some(self.popup_viewport(window));
        let avoid = self.popup_avoid(Popup::MathPop);
        let moved = pop.place.viewport.get() != viewport || *pop.place.avoid.borrow() != avoid;
        if moved {
            pop.place.viewport.set(viewport);
            *pop.place.avoid.borrow_mut() = avoid;
        }
        if pop.window_anchor.get() != next || moved {
            pop.window_anchor.set(next);
            if next.is_none() {
                pop.bounds.set(None);
                pop.input.update(cx, |v, _| v.drag.stop());
            }
            let view = pop.view.downgrade();
            window.defer(cx, move |_, cx| {
                let _ = view.update(cx, |_, cx| cx.notify());
            });
        }
    }

    /// Tracks a display formula's painted window-space anchor for `MathPopView`.
    pub(crate) fn display_pop(&self, path: &TextPath) -> Option<AnyElement> {
        let pop = self.math_pop.as_ref().filter(|p| p.target == PopTarget::Display(path.clone()))?;
        Some(pop_anchor_tracker(pop, true))
    }

    /// Records a display formula's size for the box's place.
    pub(crate) fn note_display_pop_size(&self, path: &TextPath) -> Option<Rc<Cell<Option<Bounds<Pixels>>>>> {
        let pop = self.math_pop.as_ref().filter(|p| p.target == PopTarget::Display(path.clone()))?;
        Some(pop.anchor.clone())
    }
}

pub(crate) fn resolve_math_pop_anchor(
    in_list: bool,
    raw_anchor: Option<Bounds<Pixels>>,
    visible_viewport: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    if !in_list {
        return None;
    }
    raw_anchor.filter(|b| crate::source::bounds_intersects_viewport(*b, visible_viewport))
}

fn pop_anchor_tracker(pop: &MathPop, display: bool) -> AnyElement {
    let rel_cell = pop.anchor.clone();
    canvas(
        |_, _, _| (),
        move |block_bounds, _, _, _| {
            if display {
                rel_cell.set(Some(Bounds {
                    origin: point(px(0.0), px(0.0)),
                    size: block_bounds.size,
                }));
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

impl Render for MathPopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(rect) = self.window_anchor.get() else {
            self.bounds.set(None);
            self.place.slot.reset();
            return div()
                .key_context("Editor")
                .size_0()
                .overflow_hidden()
                .opacity(0.0)
                .child(div().w(px(layout::MATH_POP_INLINE_W)).child(self.input.clone()))
                .into_any_element();
        };
        let p = crate::theme::palette();
        let xs = crate::shell_style::ui_scale().xs;
        let width = if self.display {
            f32::from(rect.size.width).clamp(layout::MATH_POP_DISPLAY_MIN_W, layout::MATH_POP_DISPLAY_MAX_W)
        } else {
            layout::MATH_POP_INLINE_W
        };
        let empty = self.empty;
        let has_err = self.error.is_some() && !empty;
        let can_upgrade = self.can_upgrade;
        let is_delete = empty && !self.fresh;
        let (action_label, action_tip): (gpui::SharedString, &'static str) = if can_upgrade && empty {
            (marklore_core::i18n::t("$ 块级").into(), marklore_core::i18n::t("输入公式，或再按 $ 切换块级 · Esc 取消"))
        } else if is_delete {
            (marklore_core::i18n::t("删除").into(), marklore_core::i18n::t("完成后删除此公式 · Esc 取消"))
        } else if self.display {
            (crate::keys::shortcut_label("Ctrl+↵").into_owned().into(), marklore_core::i18n::t("Ctrl+Enter 完成 · Esc 取消"))
        } else {
            ("↵".into(), marklore_core::i18n::t("Enter 或 $ 完成 · Esc 取消"))
        };
        let input_btn = self.input.clone();
        let action_btn = div()
            .id("math-pop-action")
            .flex_none()
            .h(px(crate::shell_style::ui_scale().row_h))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .text_color(if is_delete { p.danger } else { p.muted })
            .hover(move |s| {
                if is_delete {
                    s.bg(p.danger_soft).text_color(p.danger)
                } else {
                    s.bg(p.hover).text_color(p.ink)
                }
            })
            .tooltip(crate::tooltip::Tooltip::text(action_tip))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if can_upgrade && empty {
                    let ed = input_btn.read(cx).editor.clone();
                    window.defer(cx, move |w, cx| {
                        let _ = ed.update(cx, |e, cx| {
                            if !e.upgrade_math_pop_to_display(cx) && e.finish_math_pop(true, cx) {
                                w.focus(&e.focus, cx);
                            }
                        });
                    });
                } else {
                    input_btn.update(cx, |v, cx| v.finish(true, window, cx));
                }
            })
            .child(action_label);

        let mut field = div()
            .flex_1()
            .min_w_0()
            .min_h(px(crate::shell_style::ui_scale().row_h))
            .bg(p.bg)
            .rounded(px(radius::SM))
            .px(px(space::S2))
            .py(px(space::S1))
            .flex()
            .items_center()
            .child(self.input.clone());
        if has_err {
            field = field.border_1().border_color(p.danger);
        }

        let mut card = div()
            .id("math-pop")
            .w(px(width))
            .p(px(space::S1))
            .flex()
            .flex_col()
            .gap(px(space::S1))
            .bg(p.paper)
            .rounded(px(radius::MD))
            .font(self.font.clone())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(space::S1))
                    .child(field)
                    .child(action_btn),
            );
        if let Some(err) = self.error.as_ref().filter(|_| !empty) {
            card = card.child(
                div()
                    .w_full()
                    .px(px(space::S2))
                    .pb(px(space::S1))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.danger)
                    .child(err.clone()),
            );
        }
        let viewport = self
            .place
            .viewport
            .get()
            .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), window.viewport_size()));
        let avoid = self.place.avoid.borrow().clone();
        let est = size(px(width), px(crate::shell_style::ui_scale().row_h + 2.0 * space::S2));
        let spec = FloatSpec::new(rect, est, viewport, Side::Below)
            .align(if self.display { Align::Center } else { Align::Start })
            .avoid(&avoid);
        let overlay = AnchoredOverlay::new(Popup::MathPop, &self.place.slot, spec).track_bounds(self.bounds.clone(), "math-pop");
        div().key_context("Editor").child(overlay.render(card, cx)).into_any_element()
    }
}

/// The inline formula at `at`, in its block's coordinates.
fn inline_rect(lay: &BlockLayout, at: usize) -> Bounds<Pixels> {
    lay.rects(at..at + ATOM.len_utf8()).into_iter().next().unwrap_or_else(|| lay.caret_rect(at, false))
}

/// What is wrong with `tex` as a formula, if anything.
fn math_error(tex: &str, display: bool) -> Option<String> {
    if tex.trim().is_empty() {
        return None;
    }
    marklore_math::layout(tex, display).err()
}

// --- The text box -----------------------------------------------------------

pub struct MathInput {
    editor: WeakEntity<Editor>,
    pub focus: FocusHandle,
    pub buf: Buffer,
    pub marked: Option<Range<usize>>,
    /// A composition under way: where it started, what it replaced, the
    /// selection before it.
    compose: Option<(usize, String, (usize, usize))>,
    /// Several lines (a display formula); else Enter commits and line
    /// breaks typed or pasted become spaces.
    multiline: bool,
    goal_x: Option<Pixels>,
    font: Font,
    size: Pixels,
    line_h: Pixels,
    /// Each line as last painted (at `rev`): its box and layout.
    painted: HitMap<Vec<PaintedLine>>,
    rev: u64,
    drag: Drag,
    draft: Rc<RefCell<String>>,
}

impl Focusable for MathInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MathInput {
    pub fn new(
        editor: WeakEntity<Editor>,
        text: String,
        multiline: bool,
        font: Font,
        size: Pixels,
        draft: Rc<RefCell<String>>,
        cx: &mut Context<Self>,
    ) -> MathInput {
        let mut buf = Buffer::new(text);
        let n = buf.text.len();
        buf.move_to(n, false);
        MathInput {
            editor,
            focus: cx.focus_handle(),
            buf,
            marked: None,
            compose: None,
            multiline,
            goal_x: None,
            font,
            size,
            line_h: px(crate::shell_style::ui_scale().md.line_height),
            painted: HitMap::default(),
            rev: 0,
            drag: Drag::default(),
            draft,
        }
    }

    fn invalidate_painted(&mut self) {
        self.drag.stop();
        self.rev = self.rev.wrapping_add(1);
        self.painted.invalidate();
    }

    fn clean(&self, s: &str) -> String {
        if self.multiline { s.to_string() } else { s.replace("\r\n", " ").replace(['\r', '\n'], " ") }
    }

    /// After an edit: drawn again, the editor told (once this update ends).
    fn changed(&mut self, cx: &mut Context<Self>) {
        *self.draft.borrow_mut() = self.buf.text.clone();
        self.invalidate_painted();
        self.goal_x = None;
        cx.notify();
        let ed = self.editor.clone();
        cx.defer(move |cx| {
            let _ = ed.update(cx, |e, cx| e.math_pop_changed(cx));
        });
    }

    fn edit(&mut self, f: impl FnOnce(&mut Buffer, Instant) -> Option<Splice>, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if f(&mut self.buf, Instant::now()).is_some() {
            self.changed(cx);
        }
    }

    fn go(&mut self, at: usize, select: bool, cx: &mut Context<Self>) {
        TemplateInput::ime_move_to(&mut self.buf, &mut self.marked, &mut self.compose, at, select);
        self.goal_x = None;
        cx.notify();
    }

    fn finish(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            if !commit
                && TemplateInput::cancel_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose)
            {
                self.changed(cx);
            }
            return;
        }
        let ed = self.editor.clone();
        window.defer(cx, move |window, cx| {
            let _ = ed.update(cx, |e, cx| {
                if e.finish_math_pop(commit, cx) {
                    window.focus(&e.focus, cx);
                }
            });
        });
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition();
        let ed = self.editor.clone();
        window.defer(cx, move |window, cx| {
            let _ = ed.update(cx, |e, cx| {
                if e.finish_math_pop(true, cx) {
                    window.focus(&e.focus, cx);
                }
                e.request_save(window, cx);
            });
        });
    }

    fn sideways(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        TemplateInput::ime_sideways(&mut self.buf, &mut self.marked, &mut self.compose, right, select);
        self.goal_x = None;
        cx.notify();
    }

    fn word(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        TemplateInput::ime_word(&mut self.buf, &mut self.marked, &mut self.compose, right, select);
        self.goal_x = None;
        cx.notify();
    }

    /// Up or Down a shown row; past the first or last, to the text's start
    /// or end.
    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let committed = TemplateInput::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let painted = self.painted.get(self.rev);
        let Some((at, x)) = vertical_target(&self.buf, self.goal_x, painted.as_deref().map(|v| &v[..]), down) else {
            if committed {
                cx.notify();
            }
            return;
        };
        drop(painted);
        self.buf.move_to(at, select);
        self.goal_x = Some(x);
        cx.notify();
    }

    fn row_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        TemplateInput::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let at = {
            let painted = self.painted.get(self.rev);
            row_edge_offset(&self.buf, painted.as_deref().map(|v| &v[..]), end)
        };
        self.go(at, select, cx);
    }

    fn index_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let painted = self.painted.get(self.rev)?;
        painted_index_at(&self.buf, self.line_h, &painted, pos)
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.drag.stop();
        window.focus(&self.focus, cx);
        let committed = TemplateInput::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let Some(at) = self.index_at(ev.position) else {
            if committed {
                cx.notify();
            }
            return;
        };
        let (_, start_drag) = TemplateInput::ime_mouse_click(
            &mut self.buf,
            &mut self.marked,
            &mut self.compose,
            at,
            ev.click_count,
            ev.modifiers.shift,
        );
        if start_drag {
            self.drag.start(&self.focus, window, cx);
        }
        self.goal_x = None;
        cx.notify();
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if !self.buf.has_sel() {
            return;
        }
        crate::editor::copy_text_or_test(&self.buf.text[self.buf.sel()], cx);
        if cut {
            self.edit(|b, now| b.backspace(now), cx);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "shot")]
        let test = crate::editor::read_test_clipboard_text();
        #[cfg(not(feature = "shot"))]
        let test: Option<String> = None;
        let Some(raw) = test.or_else(|| cx.read_from_clipboard().and_then(|i| i.text())) else { return };
        let stripped = strip_math_delimiters(&raw, self.multiline);
        let text = self.clean(stripped);
        self.edit(|b, now| Some(b.insert(&text, now)), cx);
    }

    fn shape(&self, ix: usize, width: Pixels, window: &mut Window) -> Rc<WrappedLine> {
        let p = crate::theme::palette();
        let r = self.buf.line_range(ix);
        let line = &self.buf.text[r.clone()];
        let shown: SharedString = if line.contains(['\t', '\r']) { line.replace(['\t', '\r'], " ").into() } else { line.to_string().into() };
        let marked = self.marked.clone().map(|m| m.start.max(r.start) - r.start..m.end.min(r.end).saturating_sub(r.start)).filter(|m| m.start < m.end);
        let run = |len: usize, under: bool| {
            #[cfg(feature = "shot")]
            crate::chromefont::record("math-pop-input", self.font.family.as_ref(), true);
            TextRun {
                len,
                font: self.font.clone(),
                color: p.ink,
                background_color: None,
                underline: under.then(|| UnderlineStyle { thickness: px(1.0), color: Some(p.ink), wavy: false }),
                strikethrough: None,
            }
        };
        let runs = match marked {
            Some(m) => [(0, m.start, false), (m.start, m.end, true), (m.end, line.len(), false)]
                .into_iter()
                .filter(|(a, b, _)| b > a)
                .map(|(a, b, u)| run(b - a, u))
                .collect(),
            None => vec![run(line.len(), false)],
        };
        let shaped = window
            .text_system()
            .shape_text(shown, self.size, &runs, Some(width), None)
            .ok()
            .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)))
            .unwrap_or_default();
        Rc::new(shaped)
    }

    // --- The input method, on the caret's line ----------------------------------

    fn ime_line(&self) -> Range<usize> {
        let at = self.marked.as_ref().map(|m| m.start).unwrap_or(self.buf.head);
        self.buf.line_range(self.buf.line_of(at))
    }

    fn abs(&self, r16: &Range<usize>) -> Range<usize> {
        let l = self.ime_line();
        let s = &self.buf.text[l.clone()];
        l.start + from16(s, r16.start)..l.start + from16(s, r16.end)
    }

    fn rel16(&self, r: &Range<usize>) -> Range<usize> {
        let l = self.ime_line();
        let s = &self.buf.text[l.clone()];
        to16(s, r.start.clamp(l.start, l.end) - l.start)..to16(s, r.end.clamp(l.start, l.end) - l.start)
    }

    fn compose_into(&mut self, r: Range<usize>, s: &str) {
        if self.compose.is_none() {
            self.compose = Some((r.start, self.buf.text[r.clone()].to_string(), (self.buf.anchor, self.buf.head)));
        }
        self.buf.replace_raw(r, s);
    }

    fn commit_composition(&mut self) {
        TemplateInput::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        *self.draft.borrow_mut() = self.buf.text.clone();
    }
}

impl EntityInputHandler for MathInput {
    fn text_for_range(&mut self, r16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let r = self.abs(&r16);
        actual.replace(self.rel16(&r));
        Some(self.buf.text[r].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let l = self.ime_line();
        let sel = self.buf.sel();
        let r = if sel.start >= l.start && sel.end <= l.end { sel } else { self.buf.head..self.buf.head };
        Some(UTF16Selection { range: self.rel16(&r), reversed: self.buf.anchor > self.buf.head })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.rel16(m))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition();
        self.changed(cx);
    }

    fn replace_text_in_range(&mut self, r16: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        let text = self.clean(text);
        if self.compose.is_some() {
            let text = self.buf.normalize(&text);
            self.compose_into(r.clone(), &text);
            self.marked = Some(r.start..r.start + text.len());
            self.commit_composition();
            self.changed(cx);
            return;
        }
        if !self.multiline && text == "$" {
            if self.buf.text.trim().is_empty() && !self.buf.has_sel() {
                let ed = self.editor.clone();
                window.defer(cx, move |window, cx| {
                    let _ = ed.update(cx, |e, cx| {
                        if !e.upgrade_math_pop_to_display(cx) && e.finish_math_pop(true, cx) {
                            window.focus(&e.focus, cx);
                        }
                    });
                });
                return;
            }
            if !is_escaped_dollar(&self.buf.text, r.start) {
                self.finish(true, window, cx);
                return;
            }
        }
        self.marked = None;
        if r == self.buf.sel() {
            self.edit(|b, now| Some(b.insert(&text, now)), cx);
        } else {
            self.edit(
                |b, now| {
                    let t = b.normalize(&text);
                    Some(b.replace(r, &t, Kind::Typing, now))
                },
                cx,
            );
        }
    }

    fn replace_and_mark_text_in_range(&mut self, r16: Option<Range<usize>>, text: &str, new_sel: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        let text = text.replace(['\r', '\n'], " ");
        self.compose_into(r.clone(), &text);
        self.marked = (!text.is_empty()).then(|| r.start..r.start + text.len());
        if let Some(ns) = new_sel {
            self.buf.anchor = r.start + from16(&text, ns.start);
            self.buf.head = r.start + from16(&text, ns.end);
        }
        if text.is_empty() {
            self.commit_composition();
        }
        self.changed(cx);
    }

    fn bounds_for_range(&mut self, r16: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let painted = self.painted.get(self.rev)?;
        let r = self.abs(&r16);
        let line = self.buf.line_of(r.start);
        let (b, w) = painted.get(line).cloned().flatten()?;
        drop(painted);
        let p = w.position_for_index(r.start - self.buf.starts[line], self.line_h)?;
        Some(Bounds { origin: b.origin + p, size: size(px(2.0), self.line_h) })
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let at = self.index_at(p)?;
        let l = self.ime_line();
        (at >= l.start && at <= l.end).then(|| to16(&self.buf.text[l.clone()], at - l.start))
    }
}

impl DragInput for MathInput {
    fn drag(&mut self) -> &mut Drag {
        &mut self.drag
    }

    fn extend(&mut self, pos: Point<Pixels>, seconds: f32, cx: &mut Context<Self>) -> bool {
        let Some(painted) = self.painted.get(self.rev) else { return false };
        // The box grows with its wrapped text: nothing is hidden.
        self.drag.buffer(&mut self.buf, &painted, self.line_h, Field::Wrapped(None), pos, seconds, cx)
    }
}

impl Render for MathInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let lines = self.buf.lines();
        self.painted.begin(self.rev).resize(lines, None);
        div()
            .key_context("MathPop")
            .track_focus(&self.focus)
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .cursor(gpui::CursorStyle::IBeam)
            .on_action(cx.listener(|v, _: &Backspace, _, cx| v.edit(|b, now| b.backspace(now), cx)))
            .on_action(cx.listener(|v, _: &Delete, _, cx| v.edit(|b, now| b.delete(now), cx)))
            .on_action(cx.listener(|v, _: &DeleteWordLeft, _, cx| {
                let at = v.buf.word_edge(v.buf.head, false);
                v.edit(|b, now| { let r = if b.has_sel() { b.sel() } else { at..b.head }; (!r.is_empty()).then(|| b.replace(r, "", Kind::Deleting, now)) }, cx)
            }))
            .on_action(cx.listener(|v, _: &DeleteWordRight, _, cx| {
                let at = v.buf.word_edge(v.buf.head, true);
                v.edit(|b, now| { let r = if b.has_sel() { b.sel() } else { b.head..at }; (!r.is_empty()).then(|| b.replace(r, "", Kind::Deleting, now)) }, cx)
            }))
            .on_action(cx.listener(|v, _: &Enter, w, cx| {
                if v.multiline {
                    v.edit(|b, now| Some(b.insert("\n", now)), cx);
                } else {
                    v.finish(true, w, cx);
                }
            }))
            .on_action(cx.listener(|v, _: &ShiftEnter, w, cx| {
                if v.multiline {
                    v.edit(|b, now| Some(b.insert("\n", now)), cx);
                } else {
                    v.finish(true, w, cx);
                }
            }))
            .on_action(cx.listener(|v, _: &MathCommit, w, cx| v.finish(true, w, cx)))
            .on_action(cx.listener(|v, _: &MathCancel, w, cx| v.finish(false, w, cx)))
            .on_action(cx.listener(|v, _: &MathSave, w, cx| v.save(w, cx)))
            .on_action(cx.listener(|v, _: &Left, _, cx| v.sideways(false, false, cx)))
            .on_action(cx.listener(|v, _: &Right, _, cx| v.sideways(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectLeft, _, cx| v.sideways(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectRight, _, cx| v.sideways(true, true, cx)))
            .on_action(cx.listener(|v, _: &Up, _, cx| v.vertical(false, false, cx)))
            .on_action(cx.listener(|v, _: &Down, _, cx| v.vertical(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectUp, _, cx| v.vertical(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectDown, _, cx| v.vertical(true, true, cx)))
            .on_action(cx.listener(|v, _: &Home, _, cx| v.row_edge(false, false, cx)))
            .on_action(cx.listener(|v, _: &End, _, cx| v.row_edge(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectHome, _, cx| v.row_edge(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectEnd, _, cx| v.row_edge(true, true, cx)))
            .on_action(cx.listener(|v, _: &DocStart, _, cx| v.go(0, false, cx)))
            .on_action(cx.listener(|v, _: &DocEnd, _, cx| { let n = v.buf.text.len(); v.go(n, false, cx) }))
            .on_action(cx.listener(|v, _: &WordLeft, _, cx| v.word(false, false, cx)))
            .on_action(cx.listener(|v, _: &WordRight, _, cx| v.word(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectWordLeft, _, cx| v.word(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectWordRight, _, cx| v.word(true, true, cx)))
            .on_action(cx.listener(|v, _: &SelectAll, _, cx| {
                TemplateInput::ime_select_all(&mut v.buf, &mut v.marked, &mut v.compose);
                v.goal_x = None;
                cx.notify();
            }))
            .on_action(cx.listener(|v, _: &Copy, _, cx| v.copy(false, cx)))
            .on_action(cx.listener(|v, _: &Cut, _, cx| v.copy(true, cx)))
            .on_action(cx.listener(|v, _: &Paste, _, cx| v.paste(cx)))
            .on_action(cx.listener(|v, _: &Undo, _, cx| {
                if v.marked.is_none() && v.buf.undo().is_some() {
                    v.changed(cx);
                }
            }))
            .on_action(cx.listener(|v, _: &Redo, _, cx| {
                if v.marked.is_none() && v.buf.redo().is_some() {
                    v.changed(cx);
                }
            }))
            // The note's own commands wait until the box is closed.
            .on_action(cx.listener(|_, _: &Tab, _, _| {}))
            .on_action(cx.listener(|_, _: &PageUp, _, _| {}))
            .on_action(cx.listener(|_, _: &PageDown, _, _| {}))
            .on_action(cx.listener(|_, _: &ToggleBold, _, _| {}))
            .on_action(cx.listener(|_, _: &ToggleItalic, _, _| {}))
            .on_action(cx.listener(|_, _: &crate::editor::toolbar::ToggleCode, _, _| {}))
            .on_action(cx.listener(|_, _: &crate::editor::toolbar::ToggleDetails, _, _| {}))
            .on_action(cx.listener(|_, _: &crate::editor::toolbar::InsertFootnote, _, _| {}))
            .on_action(cx.listener(|_, _: &EditLink, _, _| {}))
            .on_action(cx.listener(|_, _: &OpenFind, _, _| {}))
            .on_action(cx.listener(|_, _: &FindNext, _, _| {}))
            .on_action(cx.listener(|_, _: &FindPrev, _, _| {}))
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, w, cx| v.mouse_down(ev, w, cx)))
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children((0..lines).map(|ix| PopLine { input: this.clone(), ix, cell: Rc::new(RefCell::new(None)) }))
            .child(Drag::handlers(this.clone()))
    }
}

/// One line of the box: wrapped to its width, with the selection and caret.
struct PopLine {
    input: Entity<MathInput>,
    ix: usize,
    cell: Rc<RefCell<Option<Rc<WrappedLine>>>>,
}

impl Element for PopLine {
    type RequestLayoutState = ();
    type PrepaintState = Option<Rc<WrappedLine>>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, _: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (input, ix, cell) = (self.input.clone(), self.ix, self.cell.clone());
        let id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(layout::MATH_POP_INLINE_W),
            });
            let v = input.read(cx);
            let w = v.shape(ix, width, window);
            let rows = w.wrap_boundaries().len() + 1;
            let h = v.line_h * rows as f32;
            *cell.borrow_mut() = Some(w);
            size(width, h)
        });
        (id, ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Option<Rc<WrappedLine>> {
        let cached = self.cell.borrow().clone();
        Some(match cached {
            Some(w) if w.wrap_width.is_none_or(|ww| ww == bounds.size.width) => w,
            _ => self.input.read(cx).shape(self.ix, bounds.size.width, window),
        })
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), state: &mut Option<Rc<WrappedLine>>, window: &mut Window, cx: &mut App) {
        let Some(w) = state.clone() else { return };
        let p = crate::theme::palette();
        let (r, sel, head, caret_here, line_h, size_px, painted, rev) = {
            let v = self.input.read(cx);
            if self.ix >= v.buf.lines() {
                return;
            }
            let head = v.buf.head;
            (v.buf.line_range(self.ix), v.buf.sel(), head, v.focus.is_focused(window) && v.buf.line_of(head) == self.ix, v.line_h, v.size, v.painted.clone(), v.rev)
        };
        let rows = wrapgeom::rows(&w);
        if sel.start < sel.end && sel.start <= r.end && sel.end >= r.start {
            let a = sel.start.max(r.start) - r.start;
            let b = sel.end.min(r.end) - r.start;
            let runs_on = sel.end > r.end;
            for row in 0..rows.len() - 1 {
                let (rs, re) = (rows[row], rows[row + 1]);
                let last_row = row + 2 == rows.len();
                if b < rs || a > re || (a == re && !last_row) {
                    continue;
                }
                let x0 = wrapgeom::x_in_row(&w, &rows, row, a.max(rs));
                let x1 = if last_row && runs_on { bounds.size.width } else { wrapgeom::x_in_row(&w, &rows, row, b.min(re)) };
                if x1 > x0 {
                    let top = bounds.top() + line_h * row as f32;
                    window.paint_quad(fill(Bounds { origin: point(bounds.left() + x0, top), size: size(x1 - x0, line_h) }, p.selection));
                }
            }
        }
        let _ = w.paint(bounds.origin, line_h, TextAlign::Left, None, window, cx);
        if caret_here {
            let rel = head - r.start;
            let row = wrapgeom::row_of(&rows, rel);
            let x = wrapgeom::x_in_row(&w, &rows, row, rel);
            let caret_h = (size_px * 1.2).min(line_h);
            let y = bounds.top() + line_h * row as f32 + (line_h - caret_h) / 2.0;
            window.paint_quad(fill(Bounds { origin: point(bounds.left() + x, y), size: size(px(1.0), caret_h) }, p.accent));
        }
        painted.record(rev, |lines| {
            if let Some(slot) = lines.get_mut(self.ix) {
                *slot = Some((bounds, w));
            }
        });
    }
}

/// Whether a `$` inserted at byte `at` in `text` is escaped by an odd number of
/// immediately preceding backslashes (`\$` → true, `\\$` → false).
pub(crate) fn is_escaped_dollar(text: &str, at: usize) -> bool {
    let before = &text[..at.min(text.len())];
    let backslashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
    backslashes % 2 == 1
}

/// Strips outer `$…$` or `$$…$$` delimiters from pasted math text so pasting a
/// Markdown formula into the popover does not double-wrap it.
pub(crate) fn strip_math_delimiters(text: &str, multiline: bool) -> &str {
    let trimmed = text.trim();
    if trimmed.len() >= 4 && trimmed.starts_with("$$") && trimmed.ends_with("$$") {
        let inner = &trimmed[2..trimmed.len() - 2];
        let inner = inner.strip_prefix("\r\n").or_else(|| inner.strip_prefix('\n')).unwrap_or(inner);
        let inner = inner.strip_suffix("\r\n").or_else(|| inner.strip_suffix('\n')).unwrap_or(inner);
        return if multiline { inner } else { inner.trim() };
    }
    if trimmed.len() >= 2
        && trimmed.starts_with('$')
        && trimmed.ends_with('$')
        && !trimmed.starts_with("$$")
        && !is_escaped_dollar(trimmed, trimmed.len() - 1)
    {
        return &trimmed[1..trimmed.len() - 1];
    }
    text
}

/// `math-pop` in scripts: the box's state.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn state(ed: &Editor, cx: &App) -> String {
    let Some(pop) = &ed.math_pop else { return "closed".into() };
    let v = pop.input.read(cx);
    let kind = match &pop.target {
        PopTarget::Inline { path, at } => format!("inline {}{:?} at {}", path.block, path.steps, at),
        PopTarget::Display(path) => format!("display {}{:?}", path.block, path.steps),
    };
    let b = pop.bounds.get().map(|b| format!("{:.0},{:.0} {:.0}x{:.0}", f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)));
    format!(
        "open {kind} text={:?} caret={} sel={}..{} marked={:?} preview={:?} error={:?} box={}",
        v.buf.text,
        v.buf.head,
        v.buf.sel().start,
        v.buf.sel().end,
        v.marked,
        pop.preview,
        pop.error,
        b.unwrap_or_else(|| "-".into())
    )
}

pub(crate) fn apply_pending_math_to_doc(
    doc: &marklore_core::Document,
    target: &PopTarget,
    typed: &str,
    original: &str,
    fresh: bool,
    empty_restores_made: bool,
) -> Option<String> {
    let display = matches!(target, PopTarget::Display(_));
    let tex = if display {
        typed.to_string()
    } else {
        typed.replace(['\r', '\n'], " ")
    };
    if !fresh && tex == original {
        return None;
    }
    let mut next_doc = doc.clone();
    match target {
        PopTarget::Inline { path, at } => {
            if tex.trim().is_empty() {
                next_doc.set_formula(path, *at, "")?;
            } else {
                next_doc.set_formula(path, *at, &tex)?;
            }
        }
        PopTarget::Display(path) => {
            if tex.trim().is_empty() {
                if fresh && empty_restores_made {
                    return None;
                } else if fresh {
                    next_doc.empty_math_display(path);
                } else if !next_doc.remove_math_display(path) {
                    return None;
                }
            } else if !next_doc.set_math_display_tex(path, &without_blank_lines(&tex)) {
                return None;
            }
        }
    }
    Some(next_doc.save())
}

#[cfg(test)]
mod tests {
    use super::{
        PopTarget, TextPath, apply_pending_math_to_doc, is_escaped_dollar, resolve_math_pop_anchor,
        strip_math_delimiters,
    };
    use crate::settings_ui::TemplateInput;
    use crate::sourcebuf::Buffer;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn math_input_ime_navigation_commits_and_escape_cancels() {
        let mut buf = Buffer::new("x+1".into());
        buf.move_to(3, false);

        // Simulate composition of "nihao" at end of "x+1".
        let mut compose = Some((3, String::new(), (3, 3)));
        buf.replace_raw(3..3, "nihao");
        let mut marked = Some(3..8);

        assert!(TemplateInput::ime_sideways(&mut buf, &mut marked, &mut compose, false, false));
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!(buf.text, "x+1nihao");
        assert_eq!(buf.head, 7);

        // Next composition + word move + select all + mouse click.
        compose = Some((7, String::new(), (7, 7)));
        buf.replace_raw(7..7, "ab");
        marked = Some(7..9);
        assert!(TemplateInput::ime_word(&mut buf, &mut marked, &mut compose, false, false));
        assert_eq!(marked, None);

        compose = Some((buf.head, String::new(), (buf.anchor, buf.head)));
        let at = buf.head;
        buf.replace_raw(at..at, "cd");
        marked = Some(at..at + 2);
        assert!(TemplateInput::ime_select_all(&mut buf, &mut marked, &mut compose));
        assert_eq!(marked, None);
        assert_eq!(buf.sel(), 0..buf.text.len());

        // Cancel composition restores original selection/text.
        let r = buf.sel();
        compose = Some((r.start, buf.text[r.clone()].to_string(), (buf.anchor, buf.head)));
        buf.replace_raw(r.clone(), "qq");
        marked = Some(r.start..r.start + 2);
        assert!(TemplateInput::cancel_ime_composition(&mut buf, &mut marked, &mut compose));
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!(buf.sel(), 0..buf.text.len());

        // Mouse click during composition commits and places caret.
        let n = buf.text.len();
        buf.move_to(n, false);
        compose = Some((n, String::new(), (n, n)));
        buf.replace_raw(n..n, "zz");
        marked = Some(n..n + 2);
        let (committed, _) = TemplateInput::ime_mouse_click(&mut buf, &mut marked, &mut compose, 1, 1, false);
        assert!(committed);
        assert_eq!(marked, None);
        assert_eq!(buf.head, 1);
    }

    #[test]
    fn escaped_dollar_counts_preceding_backslashes() {
        assert!(!is_escaped_dollar("", 0));
        assert!(!is_escaped_dollar("x+1", 3));
        assert!(is_escaped_dollar(r"\", 1));
        assert!(is_escaped_dollar(r"\text{\", 7));
        assert!(!is_escaped_dollar(r"\\", 2));
        assert!(is_escaped_dollar(r"\\\", 3));
    }

    #[test]
    fn strip_math_delimiters_unwraps_pasted_formulas() {
        assert_eq!(strip_math_delimiters("$x+1$", false), "x+1");
        assert_eq!(strip_math_delimiters("  $a^2$  ", false), "a^2");
        assert_eq!(strip_math_delimiters("$$x+1$$", false), "x+1");
        assert_eq!(strip_math_delimiters("$$\na+b\n$$", true), "a+b");
        assert_eq!(strip_math_delimiters("$x+1$", true), "x+1");
        assert_eq!(strip_math_delimiters(r"$100\$", false), r"$100\$");
        assert_eq!(strip_math_delimiters("plain", false), "plain");
    }

    #[test]
    fn resolve_math_pop_anchor_hides_before_paint_and_offscreen() {
        let vp = Bounds::new(point(px(0.0), px(60.0)), size(px(800.0), px(540.0)));
        let inside = Bounds::new(point(px(120.0), px(200.0)), size(px(40.0), px(24.0)));
        let above_cover = Bounds::new(point(px(120.0), px(10.0)), size(px(40.0), px(24.0)));
        // Before first paint: no anchor -> stays hidden (never flashes at (0,0)).
        assert_eq!(resolve_math_pop_anchor(true, None, vp), None);
        // Painted inside uncovered viewport -> visible at anchor.
        assert_eq!(resolve_math_pop_anchor(true, Some(inside), vp), Some(inside));
        // Virtualized out of list -> hidden even if stale rect existed.
        assert_eq!(resolve_math_pop_anchor(false, Some(inside), vp), None);
        // Overscan / behind toolbar cover -> hidden.
        assert_eq!(resolve_math_pop_anchor(true, Some(above_cover), vp), None);
    }

    #[test]
    fn pending_math_popover_synthesizes_inline_and_display_edits() {
        let doc = marklore_core::Document::open("Text $x+1$ here.\n\n$$\ny^2\n$$\n");
        let inline_target = PopTarget::Inline {
            path: TextPath::top(0),
            at: 5,
        };
        assert_eq!(
            apply_pending_math_to_doc(&doc, &inline_target, "x+1", "x+1", false, false),
            None
        );
        let edited_inline =
            apply_pending_math_to_doc(&doc, &inline_target, "x+99", "x+1", false, false).unwrap();
        assert!(edited_inline.contains("$x+99$"), "got {edited_inline:?}");

        let cleared_inline =
            apply_pending_math_to_doc(&doc, &inline_target, "   ", "x+1", false, false).unwrap();
        assert!(
            cleared_inline.lines().next().is_some_and(|l| !l.contains('$')),
            "got {cleared_inline:?}"
        );

        let display_target = PopTarget::Display(TextPath::top(1));
        assert_eq!(
            apply_pending_math_to_doc(&doc, &display_target, "y^2", "y^2", false, false),
            None
        );
        let edited_display =
            apply_pending_math_to_doc(&doc, &display_target, "z^3", "y^2", false, false).unwrap();
        assert!(edited_display.contains("$$\nz^3\n$$"), "got {edited_display:?}");
        // Neither blank lines nor blanks at the ends keep a formula from being read again.
        let blank_line = apply_pending_math_to_doc(&doc, &display_target, "a\n\nb", "y^2", false, false).unwrap();
        assert!(blank_line.contains("$$\na\nb\n$$"), "got {blank_line:?}");
        let end_blank = apply_pending_math_to_doc(&doc, &inline_target, "\\alpha ", "x+1", false, false).unwrap();
        assert!(end_blank.contains("Text $\\alpha$ here."), "got {end_blank:?}");
    }
}
