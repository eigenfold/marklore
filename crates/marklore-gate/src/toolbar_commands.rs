use gpui::{App, Context, Window};
use marklore_core::block_edit::Structure;
use marklore_core::edit::{Caret, Step, TextPath};
use marklore_core::htmlmark::PaintKind;
use marklore_core::rules::{self, FormatMark};
use marklore_core::{Block, Marks, RawKind};

use super::{Action, Editor, FormKind, GROUPS, OnKey, markdown};
use crate::bubble::BubbleAction;
use crate::source::SourceView;
use crate::sourceedit::Format;

use Action::*;

impl Action {
    fn source_format(self) -> Option<Format> {
        Some(match self {
            Inline(BubbleAction::Bold) => Format::Bold,
            Inline(BubbleAction::Italic) => Format::Italic,
            Inline(BubbleAction::Strike) => Format::Strike,
            Inline(BubbleAction::Code) => Format::Code,
            Inline(BubbleAction::InlineMath) => Format::InlineMath,
            _ => return None,
        })
    }

    pub(super) fn enabled(self, e: &Editor, _cx: &App) -> bool {
        if e.has_l3_modal() || e.modes.is_read() || e.is_generated_index() {
            return false;
        }
        if e.is_index_view() {
            if !e.is_split_shown() && e.index_row_focused() {
                return match self {
                    Undo => !e.undo.past.is_empty(),
                    Redo => e.undo.can_redo(e.doc_rev),
                    Properties => !e.is_diff(),
                    _ => false,
                };
            }
            if e.is_split_shown() {
                return match self {
                    Properties => !e.is_diff(),
                    Undo => !e.undo.past.is_empty(),
                    Redo => e.undo.can_redo(e.doc_rev),
                    _ => e.modes.source.is_some()
                        && !e.modes.source_toolbar.get().1
                        && (!matches!(self, Image) || !e.img_insert.busy),
                };
            }
        }
        if e.toolbar_source().is_some() {
            return !e.modes.source_toolbar.get().1
                && match self {
                    Undo => !e.undo.past.is_empty(),
                    Redo => e.undo.can_redo(e.doc_rev),
                    Image => !e.img_insert.busy,
                    _ => true,
                };
        }
        if !e.editable || e.marked.is_some() {
            return false;
        }
        let whole = e.node_selection() == Some(None);
        let path = &e.caret.path;
        // At its place beside a block without text: what brings its own text, or needs none, goes there.
        let beside = e.block_gap.as_ref().is_some_and(|(p, after)| p == path && e.block_gap_fits(p, *after));
        let prose = (whole && e.whole_note_text_range().is_some())
            || (!whole
                && e.node_selection().is_none()
                && (path.cell.is_some()
                    || matches!(
                        e.doc.node(path),
                        Some(Block::Paragraph(_) | Block::Heading { .. })
                    )));
        match self {
            Undo => !e.undo.past.is_empty() || e.math_pop.is_some(),
            Redo => e.undo.can_redo(e.doc_rev),
            Inline(
                BubbleAction::Bold | BubbleAction::Italic | BubbleAction::Strike | BubbleAction::Code,
            ) => prose,
            Inline(BubbleAction::Color | BubbleAction::Highlight) => {
                prose && (e.sel().is_some() || whole)
            }
            Inline(BubbleAction::InlineMath) => {
                let over = if whole { e.whole_note_text_range() } else { e.sel() };
                beside || (prose && over.is_none_or(|(a, b)| a.path == b.path))
            }
            Inline(BubbleAction::Link) => prose || beside,
            Inline(BubbleAction::MarkForAi) => false,
            Image => (beside || (prose && path.cell.is_none())) && !e.img_insert.busy,
            // Over the whole note it does not matter where the caret stands.
            Code | Math if whole => prose,
            Table | Code | Math | Rule => beside || (prose && path.cell.is_none()),
            Style => {
                prose
                    && path.cell.is_none()
                    && !matches!(path.steps.last(), Some(Step::List(_, 0) | Step::Details(0)))
            }
            BlockStyle(Structure::Quote) => {
                prose
                    && path.cell.is_none()
                    && !matches!(path.steps.last(), Some(Step::List(_, 0) | Step::Details(0)))
            }
            BlockStyle(_) => {
                path.cell.is_none() && matches!(e.doc.node(path), Some(Block::Paragraph(_)))
            }
            Details => {
                prose
                    && path.cell.is_none()
                    && (e.doc.enclosing_details(path).is_some()
                        || !matches!(path.steps.last(), Some(Step::List(_, 0))))
            }
            Footnote => prose,
            Properties => true,
        }
    }

    /// Whether pressing the button takes its style or structure off again
    /// (`text` as in `Editor::format_on`). What only inserts is never on.
    fn on(self, e: &Editor, text: Option<&(Caret, Caret)>) -> bool {
        let (a, b) = text.map_or((&e.caret, &e.caret), |(a, b)| (a, b));
        match self {
            Inline(action) => action.format_mark().is_some_and(|kind| e.format_on(kind, text)),
            BlockStyle(kind) => e.doc.has_structure(a, b, kind),
            Details => e.doc.lifts_details(a, b),
            _ => false,
        }
    }

    pub(super) fn run(self, e: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
        if !self.enabled(e, cx) {
            return;
        }
        if e.is_index_view() {
            if matches!(self, Properties) {
                e.toolbar.style_menu = None;
                e.ask_property(window, cx);
                return;
            }
            if e.is_split_shown() && !matches!(self, Undo | Redo) {
                e.modes.set_last_pane(crate::editsplit::ActivePane::Source);
            } else if !e.is_split_shown() && !matches!(self, Undo | Redo) {
                e.clear_index_focus();
            }
        }
        e.toolbar.style_menu = None;
        let picker_was_open = e.toolbar.table_picker.take().is_some();
        // Undo with a new formula's box still empty takes back that box alone.
        let empty_box = matches!(self, Undo)
            && e.math_pop.as_ref().is_some_and(|p| p.fresh && p.input.read(cx).buf.text.trim().is_empty());
        e.finish_math_pop(!empty_box, cx);
        e.focus_toolbar_target(window, cx);
        e.close_color_picker(false, window, cx);
        if empty_box {
            return;
        }
        if matches!(self, Math | Inline(BubbleAction::InlineMath)) && e.toolbar_source().is_none() {
            e.step_off_picked_image(cx);
        }
        match self {
            Inline(BubbleAction::Link) => {
                // The whole note, and a place beside a block, take a new link (the
                // form), not the one at the caret.
                if e.node_selection() == Some(None)
                    || e.gap_at_caret().is_some()
                    || !e.open_link_box(window, cx)
                {
                    e.open_toolbar_form(FormKind::Link, window, cx);
                }
                return;
            }
            Table => {
                if !picker_was_open {
                    e.toggle_table_picker(window, cx);
                }
                cx.notify();
                return;
            }
            Code => {
                e.open_toolbar_form(FormKind::Code, window, cx);
                return;
            }
            Image => {
                e.pick_and_insert_image(window, cx);
                return;
            }
            _ => {}
        }
        e.close_link_box(false, window, cx);
        if let Some(src) = e.toolbar_source() {
            let paint = match self {
                Inline(action) => action
                    .paint_kind()
                    .map(|kind| (kind, e.color_picker.remembered(kind).to_string())),
                _ => None,
            };
            // The source transaction notifies its parent editor.
            window.defer(cx, move |_, cx| {
                src.update(cx, |view, cx| {
                    if let Some(format) = self.source_format() {
                        view.format(format, cx);
                        return;
                    }
                    if let Some((kind, color)) = paint {
                        apply_source_paint(view, kind, Some(&color), cx);
                        return;
                    }
                    match self {
                        Undo | Redo => view.edit_history(matches!(self, Redo), cx),
                        BlockStyle(kind) => {
                            view.markdown_key(|b| Some(markdown::structure(b, kind)), cx);
                        }
                        Details => {
                            view.markdown_key(|b| Some(markdown::details(b)), cx);
                        }
                        Footnote => {
                            view.markdown_key(|b| Some(markdown::footnote(b)), cx);
                        }
                        Math | Rule => {
                            view.markdown_key(
                                |b| {
                                    let selected = &b.text[b.sel()];
                                    let (body, at, len) = if matches!(self, Math) {
                                        let tex =
                                            if selected.is_empty() { "x^2" } else { selected };
                                        (
                                            format!("$${}{tex}{}$$", b.eol, b.eol),
                                            2 + b.eol.len(),
                                            tex.len(),
                                        )
                                    } else {
                                        ("---".into(), 3, 0)
                                    };
                                    Some(markdown::block(b, &body, at, len))
                                },
                                cx,
                            );
                        }
                        Properties => {
                            let (at, edit) = markdown::frontmatter(view.text());
                            if let Some(change) = edit {
                                view.markdown_key(|_| Some(change), cx);
                            } else {
                                view.go(at, false, cx);
                            }
                        }
                        _ => {}
                    }
                })
            });
            return;
        }
        match self {
            Undo => e.undo(&crate::editor::Undo, window, cx),
            Redo => e.redo(&crate::editor::Redo, window, cx),
            Inline(action) => e.apply_bubble_action(action, window, cx),
            BlockStyle(kind) => e.toggle_toolbar_structure(kind, cx),
            Details => e.toggle_toolbar_details(cx),
            Math => {
                // A blank line ends a formula.
                let text = e.toolbar_block_text(cx);
                let tex = text.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
                let made = crate::settings::current().formula_edit.display_uses_popover().then(|| e.snapshot());
                // With the box, the undo step is made when it closes.
                if let Some(path) = e.put_toolbar_block(Block::MathDisplay { tex }, false, made.is_none(), cx) {
                    if made.is_some() {
                        e.open_math_display(path, made, cx);
                        if let Some(pop) = e.math_pop.as_mut() {
                            pop.empty_restores_made = true;
                        }
                        e.request_reveal();
                    } else {
                        e.open_math_block(path, true, cx);
                    }
                }
            }
            Rule => {
                let _ = e.insert_toolbar_block(
                    Block::raw("---", RawKind::Rule),
                    true,
                    cx,
                );
            }
            Footnote => e.insert_toolbar_footnote(window, cx),
            Properties => e.ask_property(window, cx),
            _ => {}
        }
    }
}

pub(crate) fn apply_source_paint(
    view: &mut SourceView,
    kind: PaintKind,
    color: Option<&str>,
    cx: &mut Context<SourceView>,
) {
    view.markdown_key(|b| Some(markdown::paint(b, kind, color)), cx);
}

impl Editor {
    pub(crate) fn focus_toolbar_target(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self
            .toolbar_source()
            .as_ref()
            .map_or_else(|| self.focus.clone(), |s| s.read(cx).focus.clone());
        window.focus(&focus, cx);
    }

    pub(super) fn toolbar_selected_text(&self, cx: &App) -> String {
        if let Some(src) = self.toolbar_source() {
            let buf = &src.read(cx).buf;
            return buf.text[buf.sel()].to_string();
        }
        self.sel().map_or_else(String::new, |(a, b)| {
            self.doc.copy_rendered(&a, &b, &|_| None).text
        })
    }

    pub(crate) fn set_toolbar_heading(
        &mut self,
        level: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toolbar.style_menu = None;
        if self.is_index_view() {
            if self.is_split_shown() {
                self.modes.set_last_pane(crate::editsplit::ActivePane::Source);
            } else if self.index_row_focused() {
                return;
            }
        }
        self.focus_toolbar_target(window, cx);
        if let Some(src) = self.toolbar_source() {
            cx.defer(move |cx| {
                src.update(cx, |view, cx| {
                    view.markdown_key(|b| Some(markdown::heading(b, level)), cx);
                })
            });
        } else {
            if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
                return;
            }
            let (a, b) = self.toolbar_range();
            self.edit_blocks_isolated(
                a.path.block,
                b.path.block + 1,
                |doc| doc.set_heading(&a.path, &b.path, level),
                cx,
            );
        }
        cx.notify();
    }

    /// The text a new Code or Math block takes: the selected text, or with
    /// the whole note selected (Ctrl+A) that of the blocks it stands in for.
    pub(super) fn toolbar_block_text(&self, cx: &App) -> String {
        if self.toolbar_source().is_none()
            && self.node_selection() == Some(None)
            && let Some((a, b)) = self.whole_note_text_range()
        {
            return (a.path.block..=b.path.block)
                .map(|i| self.doc.copy_node_rendered(Some(&TextPath::top(i)), &|_| None).text)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
        }
        self.toolbar_selected_text(cx)
    }

    /// The text selected; with the whole note selected (Ctrl+A), all its text.
    pub(super) fn selected_text(&self) -> Option<(Caret, Caret)> {
        if self.node_selection() == Some(None) {
            self.whole_note_text_range()
        } else {
            self.sel()
        }
    }

    fn toolbar_range(&self) -> (Caret, Caret) {
        self.selected_text()
            .unwrap_or_else(|| (self.caret.clone(), self.caret.clone()))
    }

    /// Whether `kind` can be put on or taken off where the caret or selection is.
    pub(super) fn takes_format(&self, kind: FormatMark) -> bool {
        if let Some(selected) = self.node_selection() {
            return selected.is_none();
        }
        let path = &self.caret.path;
        !(self.doc.is_code(path) && self.sel().is_none_or(|(s, e)| s.path == e.path))
            && !self.doc.is_frontmatter(path)
            && !self.is_local_raw_block_cached(path)
            && !self.doc.is_math_display(path)
            && (kind == FormatMark::Code || !self.touches_raw_html_slot())
    }

    /// The marks the next letters typed at the caret get, as toggling `kind`
    /// there starts from them.
    pub(super) fn typing_marks(&self, kind: FormatMark) -> Marks {
        self.stored_marks.unwrap_or_else(|| {
            let m = self.flat().marks_at(self.caret.at);
            Marks {
                code: m.code && (kind != FormatMark::Code || self.caret.at > 0),
                ..m
            }
        })
    }

    /// Whether toggling `kind` takes it off: from the selected cells, else from
    /// `text`, what `selected_text` gives, else from the next letters.
    fn format_on(&self, kind: FormatMark, text: Option<&(Caret, Caret)>) -> bool {
        if !self.takes_format(kind) {
            return false;
        }
        if let Some(sel) = self.live_cell_sel() {
            return rules::format_on_places(&self.doc, &self.cell_places(sel), kind);
        }
        match text {
            Some((a, b)) => rules::format_on_selection_with(&self.doc, a, b, kind, |rp, kind, source| {
                self.raw_texts_any(rp, kind, source)
            }),
            None => self.editable && self.node_selection().is_none() && kind.get(self.typing_marks(kind)),
        }
    }

    /// The tools whose style or structure is on here, a bit each in the order
    /// of `GROUPS`; whether a tool can be pressed is `Action::enabled`. Kept
    /// until the note, the caret or the selection changes, so that a frame
    /// does not read a long selection again.
    pub(super) fn tools_on(&self) -> u32 {
        let key = OnKey {
            doc_rev: self.doc_rev,
            caret: self.caret.clone(),
            anchor: self.anchor.clone(),
            cells: self.cells.sel.clone(),
            stored_marks: self.stored_marks,
            whole_note: self.node_selection().map(|selected| selected.is_none()),
            editable: self.editable,
        };
        if let Some((known, on)) = &*self.toolbar.on.borrow()
            && *known == key
        {
            return *on;
        }
        let text = self.selected_text();
        let on = GROUPS
            .iter()
            .flat_map(|(_, tools)| *tools)
            .enumerate()
            .fold(0, |mask, (i, tool)| {
                mask | (u32::from(tool.action.on(self, text.as_ref())) << i)
            });
        *self.toolbar.on.borrow_mut() = Some((key, on));
        on
    }

    /// Whether pressing `action` in the selection bubble takes its style off.
    pub(crate) fn bubble_action_on(&self, action: BubbleAction) -> bool {
        GROUPS
            .iter()
            .flat_map(|(_, tools)| *tools)
            .position(|tool| matches!(tool.action, Inline(a) if a == action))
            .is_some_and(|i| self.tools_on() & (1 << i) != 0)
    }

    fn toggle_toolbar_structure(&mut self, kind: Structure, cx: &mut Context<Self>) {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return;
        }
        let (a, b) = self.toolbar_range();
        let snap = self.snapshot();
        let Some((start, end)) = self.doc.mutate_opt(|d| d.toggle_structure(&a, &b, kind)) else {
            return;
        };
        let reversed = self.anchor.as_ref().is_some_and(|anchor| anchor == &b);
        let (anchor, head) = if reversed { (end, start) } else { (start, end) };
        self.anchor = (anchor != head).then_some(anchor);
        self.caret = head;
        self.reset_toolbar_edit();
        self.push_undo(snap);
        self.edited_span(a.path.block, b.path.block + 1, cx);
    }

    pub(crate) fn run_toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Action::Details.enabled(self, cx) {
            Action::Details.run(self, window, cx);
        }
    }

    pub(crate) fn run_insert_footnote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Action::Footnote.enabled(self, cx) {
            Action::Footnote.run(self, window, cx);
        }
    }

    pub(crate) fn insert_toolbar_footnote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return;
        }
        let target = self.sel().map_or_else(|| self.caret.clone(), |(_, end)| end);
        let snap = self.snapshot();
        let old_len = self.doc.blocks.len();
        let Some((_, def_ix)) = self.doc.mutate_opt(|d| marklore_core::footnotes::insert_footnote(d, &target)) else {
            return;
        };
        self.anchor = None;
        self.caret = Caret { path: target.path.clone(), at: target.at };
        self.reset_toolbar_edit();
        self.push_undo(snap);
        self.edited_span(target.path.block, old_len, cx);
        self.open_raw_block(TextPath::top(def_ix), window, cx);
    }

    pub(crate) fn toggle_toolbar_details(&mut self, cx: &mut Context<Self>) {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return;
        }
        let (a, b) = self.toolbar_range();
        let snap = self.snapshot();
        let Some((caret, lo, old_hi)) = self.doc.mutate_opt(|d| d.wrap_or_lift_details(&a, &b)) else {
            return;
        };
        self.anchor = None;
        self.caret = caret;
        self.reset_toolbar_edit();
        self.push_undo(snap);
        self.edited_span(lo, old_hi, cx);
    }

    pub(super) fn insert_toolbar_block(
        &mut self,
        block: Block,
        split: bool,
        cx: &mut Context<Self>,
    ) -> Option<TextPath> {
        self.step_off_picked_image(cx);
        self.put_toolbar_block(block, split, true, cx)
    }

    /// With the caret at its place beside a block: an empty paragraph there, the
    /// caret in it, for what is put in. The caller holds the note from before.
    pub(crate) fn fill_block_gap(&mut self) -> bool {
        let Some((beside, after)) = self.gap_at_caret() else {
            return false;
        };
        self.block_gap = None;
        self.caret = self.doc.mutate(|d| d.insert_paragraph_beside_block(&beside, after));
        self.anchor = None;
        self.active = None;
        true
    }

    /// `insert_toolbar_block`; without `undo_step` the caller keeps the note from before.
    fn put_toolbar_block(
        &mut self,
        block: Block,
        split: bool,
        undo_step: bool,
        cx: &mut Context<Self>,
    ) -> Option<TextPath> {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return None;
        }
        let (a, b) = self.toolbar_range();
        let snap = self.snapshot();
        let (mut lo, mut hi) = (a.path.block, b.path.block + 1);
        self.fill_block_gap();
        // Code and Math take in the text of the whole note.
        let over_note = self.node_selection() == Some(None)
            && matches!(block, Block::MathDisplay { .. } | Block::Raw { kind: RawKind::Code, .. });
        let is_rule = matches!(
            block,
            Block::Raw {
                kind: RawKind::Rule,
                ..
            }
        );
        let placed = if over_note {
            self.doc.mutate_opt(|d| d.place_over_blocks(a.path.block..b.path.block + 1, block))
        } else {
            let replaced = self.take_selection();
            // The whole note goes with its blocks without text, too.
            if let Some((from, to)) = replaced {
                (lo, hi) = (lo.min(from), hi.max(to));
            }
            let cur = self.caret.clone();
            self.doc.mutate_opt(|d| d.place_toolbar_block(&cur, block, split || replaced.is_some()))
        };
        let Some(path) = placed else {
            let rev = self.doc.edit_rev();
            let undo = &self.undo;
            self.doc.mutate(|d| undo.apply_restore_live(d, snap.blocks, snap.ref_defs, rev));
            self.caret = snap.caret;
            self.anchor = snap.anchor;
            self.block_gap = snap.block_gap;
            return None;
        };
        if over_note {
            self.clear_node_sel();
            self.close_open_block_editors();
        }
        self.reset_toolbar_edit();
        let cell = self.doc.table_at(&path).is_some().then_some((0, 0));
        // Typing goes on below the rule: in the text there, else in a
        // paragraph that is made only when something is typed.
        let below_rule = is_rule && self.has_valid_block_gap(&path, true);
        self.caret = if let Some(next) = (is_rule && !below_rule).then(|| self.caret_next_to(&path)).flatten() {
            next
        } else {
            Caret {
                path: TextPath {
                    cell,
                    ..path.clone()
                },
                at: 0,
            }
        };
        self.anchor = None;
        if undo_step {
            self.push_undo(snap);
        }
        self.edited_span(lo, hi, cx);
        if below_rule {
            self.block_gap = Some((path.clone(), true));
        }
        Some(path)
    }

    pub(crate) fn edit_toolbar_visible(&self) -> bool {
        !self.modes.is_read() && !self.is_generated_index()
    }

    pub(crate) fn can_insert_link_at_caret(&self) -> bool {
        if self.has_l3_modal() {
            return false;
        }
        if self.toolbar_source().is_some() {
            return true;
        }
        self.can_format() && !self.is_index_view() && !self.is_generated_index()
    }

    pub(crate) fn insert_link_at_caret(
        &mut self,
        label: &str,
        dest: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_insert_link_at_caret() {
            return false;
        }
        if let Some(src) = self.toolbar_source() {
            let label = label.to_string();
            let dest = dest.to_string();
            cx.defer(move |cx| {
                src.update(cx, |view, cx| {
                    view.markdown_key(
                        |b| Some(crate::editor::toolbar::markdown::link(b, &label, &dest)),
                        cx,
                    );
                });
            });
            return true;
        }
        if !self.enter_edit(crate::editor::EditGate::FormatPaint, cx) {
            return false;
        }
        let label = if label.trim().is_empty() { dest } else { label.trim() };
        self.insert_toolbar_link(label, dest, cx);
        true
    }

    pub(super) fn insert_toolbar_link(&mut self, label: &str, dest: &str, cx: &mut Context<Self>) {
        if !self.enter_edit(crate::editor::EditGate::FormatPaint, cx) {
            return;
        }
        let (a, b) = self.toolbar_range();
        let snap = self.snapshot();
        // Over several blocks, or the whole note, the link goes on the text
        // there and no text is replaced.
        let whole = self.node_selection() == Some(None);
        if whole || a.path != b.path {
            if self.doc.mutate_if(|d| marklore_core::rules::set_link_selection(d, &a, &b, dest)) {
                self.stored_marks = None;
                self.push_undo(snap);
                self.edited_span(a.path.block, b.path.block + 1, cx);
                if whole {
                    self.set_node_sel(None);
                }
            }
            return;
        }
        self.fill_block_gap();
        self.take_selection();
        let start = self.caret.clone();
        self.caret = self.doc.mutate(|d| d.insert_text(&start, label));
        let end_at = self.caret.at;
        if self
            .doc
            .mutate_if(|d| d.set_link(&start.path, start.at, end_at, dest, ""))
        {
            self.reset_toolbar_edit();
            self.push_undo(snap);
            self.edited_span(a.path.block, b.path.block + 1, cx);
        } else {
            let rev = self.doc.edit_rev();
            let undo = &self.undo;
            self.doc.mutate(|d| undo.apply_restore_live(d, snap.blocks, snap.ref_defs, rev));
            self.caret = snap.caret;
            self.anchor = snap.anchor;
            self.block_gap = snap.block_gap;
        }
    }

    fn reset_toolbar_edit(&mut self) {
        self.stored_marks = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.cells.sel = None;
    }

    pub(crate) fn toggle_code(&mut self, cx: &mut Context<Self>) {
        if self.is_index_view() && !self.is_split_shown() && self.index_row_focused() {
            return;
        }
        if !self.enter_edit(crate::editor::EditGate::Format, cx) || !self.takes_format(FormatMark::Code) {
            return;
        }
        let whole = self.node_selection() == Some(None);
        if self.toggle_format_in_cells(FormatMark::Code, cx) {
            return;
        }
        let Some((s, e)) = self.selected_text() else {
            if !whole && self.editable {
                let cur = self.typing_marks(FormatMark::Code);
                self.stored_marks = Some(marklore_core::rules::toggle_format_mark(cur, FormatMark::Code));
                cx.notify();
            }
            return;
        };
        self.stored_marks = None;
        let forward = self
            .anchor
            .as_ref()
            .is_none_or(|a| (&a.path, a.at) <= (&self.caret.path, self.caret.at));
        let snap = self.snapshot();
        if let Some((ns, ne)) = self.doc.mutate_opt(|d| marklore_core::rules::toggle_code_selection(d, &s, &e)) {
            self.undo.isolated(snap);
            if whole {
                self.edited_span(s.path.block, e.path.block + 1, cx);
                self.node_sel = Some((None, self.caret.clone(), self.doc_rev));
                return;
            }
            if forward {
                self.anchor = Some(ns);
                self.caret = ne;
            } else {
                self.anchor = Some(ne);
                self.caret = ns;
            }
            self.edited_span(s.path.block, e.path.block + 1, cx);
        }
    }
}
