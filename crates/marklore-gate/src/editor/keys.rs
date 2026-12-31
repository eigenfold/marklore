use super::*;
use crate::htmlclip::{MARKLORE_MD_MARKER, write_rich_clipboard};
use marklore_core::utf16::{byte_to_utf16, range_from_utf16, range_to_utf16, utf16_to_byte};

/// Single owner of live `Document` mutations on `Editor`: every document
/// change increments `edit_rev` before returning so no subsequent cached read
/// or undo shadow snapshot can observe a stale version.
pub struct EditorDoc {
    inner: Document,
    edit_rev: u64,
}

impl std::ops::Deref for EditorDoc {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.inner
    }
}

impl EditorDoc {
    pub(crate) fn new(inner: Document) -> Self {
        Self { inner, edit_rev: 1 }
    }

    pub(crate) fn edit_rev(&self) -> u64 {
        self.edit_rev
    }

    fn touch(&mut self) {
        self.edit_rev = self.edit_rev.wrapping_add(1);
    }

    pub(crate) fn mutate<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        let out = f(&mut self.inner);
        self.touch();
        out
    }

    pub(crate) fn try_mutate<R>(&mut self, f: impl FnOnce(&mut Document) -> (bool, R)) -> R {
        let (changed, out) = f(&mut self.inner);
        if changed {
            self.touch();
        }
        out
    }

    pub(crate) fn mutate_if(&mut self, f: impl FnOnce(&mut Document) -> bool) -> bool {
        self.try_mutate(|d| {
            let ok = f(d);
            (ok, ok)
        })
    }

    pub(crate) fn mutate_opt<T>(&mut self, f: impl FnOnce(&mut Document) -> Option<T>) -> Option<T> {
        self.try_mutate(|d| {
            let out = f(d);
            (out.is_some(), out)
        })
    }

    pub(crate) fn replace(&mut self, mut next: Document, adopt: bool) -> Document {
        if adopt {
            next.adopt_from(&mut self.inner);
        }
        let old = std::mem::replace(&mut self.inner, next);
        self.touch();
        old
    }

    pub(crate) fn ensure_code_key(&mut self, path: &TextPath) -> Option<marklore_core::BlockId> {
        self.inner.ensure_code_key(path)
    }

    pub(crate) fn toggle_html_details(&mut self, raw_path: &TextPath, detail_index: usize, default_open: bool) -> bool {
        self.inner.toggle_html_details(raw_path, detail_index, default_open)
    }

    pub(crate) fn apply_open_details(&mut self, open: &[usize]) -> bool {
        self.inner.apply_open_details(open)
    }

    pub(crate) fn set_folded(&mut self, p: &TextPath, folded: bool) -> bool {
        self.inner.set_folded(p, folded)
    }

    pub(crate) fn reveal_folds_with(
        &mut self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> Rc<marklore_core::rawview::RawTexts>,
    ) -> bool {
        self.inner.reveal_folds_with(p, read)
    }

    // Which raw block stands open is no change of the note: `flat_with` asks for it at
    // each reading, and what is cached are the texts of the blocks, open or not.
    pub(crate) fn set_open_raw_block(&mut self, path: Option<TextPath>) {
        self.inner.set_open_raw_block(path);
    }

    pub(crate) fn set_open_raw_block_with(
        &mut self,
        path: Option<TextPath>,
        read: impl FnMut(&TextPath, RawKind, &str) -> Rc<marklore_core::rawview::RawTexts>,
    ) {
        self.inner.set_open_raw_block_with(path, read);
    }

    pub(crate) fn set_open_raw_block_id(&mut self, id: Option<marklore_core::BlockId>) {
        self.inner.set_open_raw_block_id(id);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditGate {
    Editable,
    EditableIme,
    Format,
    FormatPaint,
}

impl Editor {
    /// The one way into editing at the current caret or selection: settles any
    /// pending source pane edit, checks whether editing is allowed, and brings
    /// `caret` and `anchor` (plus cell selection and gaps) to places that exist.
    pub(crate) fn enter_edit(&mut self, gate: EditGate, cx: &mut Context<Self>) -> bool {
        if self.has_l3_modal() {
            return false;
        }
        if !matches!(gate, EditGate::EditableIme) {
            self.commit_pending_source(cx);
        }
        let ok = match gate {
            EditGate::Editable => self.editable && self.marked.is_none(),
            EditGate::EditableIme => {
                self.editable
                    && self.link_box.is_none()
                    && self.color_picker.open.is_none()
                    && self.prop_card.editing.is_none()
                    && self.math_pop.is_none()
            }
            EditGate::Format => {
                self.can_format()
                    && self.marked.is_none()
                    && self.link_box.is_none()
                    && self.color_picker.open.is_none()
            }
            EditGate::FormatPaint => {
                self.can_format() && self.marked.is_none() && self.link_box.is_none()
            }
        };
        if !ok {
            return false;
        }
        self.bring_selection_to_doc();
        true
    }

    pub(crate) fn bring_selection_to_doc(&mut self) {
        if let Some(a) = self.anchor.take() {
            if let Some(valid) = self.sanitize_anchor_cached(a) {
                self.anchor = Some(valid);
            } else {
                *self.sel_edge_mut() = Default::default();
            }
        }
        if let Some(f) = self.flat_cached(&self.caret.path) {
            self.caret.at = f.text.floor_char_boundary(self.caret.at);
        } else if !(self.caret.path.cell.is_none() && self.doc.node(&self.caret.path).is_some()) {
            self.active = None;
            *self.sel_edge_mut() = Default::default();
            if let Some(a) = self.anchor.take() {
                self.caret = self.sanitize_caret_cached(a);
            } else {
                self.caret = self.sanitize_caret_cached(self.caret.clone());
                if self.flat_cached(&self.caret.path).is_none()
                    && self.has_valid_block_gap(&self.caret.path, true)
                {
                    self.block_gap = Some((self.caret.path.clone(), true));
                }
            }
        }
        if self.anchor.as_ref() == Some(&self.caret) && self.sel_edge.collapsed() {
            self.anchor = None;
        }
        let _ = self.valid_cell_sel();
        self.drop_stray_gap();
        if self.quote_gap.is_some_and(|(b, _)| {
            !matches!(self.doc.blocks.get(b).map(|e| &e.block), Some(Block::Quote(_)))
        }) {
            self.quote_gap = None;
        }
    }

    pub(crate) fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_delete(cx) { return; }
        self.delete_back(cx)
    }

    pub(crate) fn apply_inline_math(&mut self, cx: &mut Context<Self>) {
        if !self.enter_edit(EditGate::Editable, cx)
            || self.link_box.is_some()
            || self.color_picker.open.is_some()
        {
            return;
        }
        // Beside a block, and over the whole note, it does not matter what the caret is on.
        let beside = self.gap_at_caret().is_some();
        let whole = self.node_selection() == Some(None);
        if self.node_selected().is_some()
            || (!beside
                && !whole
                && (self.doc.is_code(&self.caret.path)
                    || self.doc.is_frontmatter(&self.caret.path)
                    || self.is_local_raw_block_cached(&self.caret.path)
                    || self.doc.is_math_display(&self.caret.path)
                    || self.touches_raw_html_slot()))
        {
            return;
        }
        let over = if whole { self.whole_note_text_range() } else { self.sel() };
        if (whole && over.is_none()) || over.as_ref().is_some_and(|(s, e)| s.path != e.path) {
            return;
        }
        self.stored_marks = None;
        let snap = self.snapshot();
        self.fill_block_gap();
        self.cells.sel = None;
        let (s, e) = over.unwrap_or_else(|| (self.caret.clone(), self.caret.clone()));
        if crate::settings::current().formula_edit.inline_uses_popover() {
            if let Some(c) = self.doc.mutate_opt(|d| marklore_core::rules::insert_inline_formula(d, &s, &e)) {
                self.edited_span(s.path.block, e.path.block + 1, cx);
                self.open_math_inline(c.path, c.at, Some(snap), cx);
            }
            return;
        }
        if let Some((ns, ne)) = self.doc.mutate_opt(|d| marklore_core::rules::wrap_inline_math(d, &s, &e)) {
            self.undo.isolated(snap);
            if ns.path.cell.is_some() {
                let len = self.flat_cached(&ns.path).map_or(0, |f| f.text.len());
                self.anchor = None;
                self.caret = Caret { path: ns.path, at: (s.at + ATOM.len_utf8()).min(len) };
            } else {
                self.open_block = Some(ns.path.block);
                self.anchor = Some(ns);
                self.caret = ne;
            }
            self.edited_span(s.path.block, e.path.block + 1, cx);
        }
    }

    pub(crate) fn delete_back(&mut self, cx: &mut Context<Self>) {
        if !self.enter_edit(EditGate::Editable, cx) || self.touches_raw_html_slot() || self.delete_selected_node(cx) || self.delete_cells(cx) || self.delete_from_gap(false, cx) {
            return;
        }
        self.stored_marks = None;
        // Beside a formula: the first press selects it whole (Electron's `grab`).
        if self.selection_range().is_none() && self.caret.at > 0 {
            let f = self.flat();
            let prev = f.prev(self.caret.at);
            if f.atom_at(prev).is_some_and(picked) {
                self.anchor = Some(Caret { path: self.caret.path.clone(), at: prev });
                return cx.notify();
            }
        }
        if self.delete_selection_with_undo(Kind::Deleting, false, cx) { return; }
        self.checkpoint(Kind::Deleting);
        let block = self.caret.path.block;
        if self.caret.at > 0 {
            let prev = crate::words::grapheme_prev(&self.flat().text, self.caret.at);
            let path = self.caret.path.clone();
            let at = self.caret.at;
            self.caret = self.doc.mutate(|d| d.delete_range(&path, prev, at));
            return self.edited(block, cx);
        }
        self.delete_at_boundary(false, cx);
    }

    /// Backspace at a text block's start, Delete at its end: the edit and
    /// the selection it leaves come together from `delete_at_boundary`.
    fn delete_at_boundary(&mut self, forward: bool, cx: &mut Context<Self>) {
        let block = self.caret.path.block;
        let cur = self.caret.clone();
        let Some((landing, changed)) = self.doc.try_mutate(|d| {
            let out = d.delete_at_boundary(&cur, forward);
            let changed = out.as_ref().is_some_and(|(_, ch)| *ch);
            (changed, out)
        }) else { return };
        let mut node = None;
        let mut closed_math = false;
        match landing {
            Landing::Caret(c) => self.caret = c,
            Landing::Node(p) if self.rule_at(&p) || self.doc.is_math_display(&p) => {
                closed_math = self.doc.is_math_display(&p);
                self.caret = Caret { path: p, at: 0 };
            }
            Landing::Node(p) => node = Some(p),
        }
        self.math_edit.closed_sole = closed_math;
        if changed {
            if self.prop_card.source_open.is_some_and(|b| !self.doc.is_frontmatter(&TextPath::top(b)) || self.caret.path.block != b) {
                self.close_frontmatter_source_quiet();
            }
            if self.doc.has_open_raw_block_id() && !self.is_raw_block_open(&self.caret.path) {
                self.leave_raw_block();
            }
            if self.math_edit.open.as_ref().is_some_and(|m| !self.doc.is_math_display(m) || self.caret.path != *m) {
                self.close_math_quiet();
            }
            self.sync_open_diagram();
            self.edited(block, cx);
        } else {
            cx.notify();
        }
        if let Some(p) = node {
            self.apply_node_landing(p, cx);
        }
    }

    pub(crate) fn set_node_sel(&mut self, p: Option<TextPath>) {
        self.node_sel = Some((p, self.caret.clone(), self.doc_rev));
    }

    pub(crate) fn clear_node_sel(&mut self) {
        self.node_sel = None;
    }

    /// The block selected whole (a rule or closed display math under the caret
    /// too; `Some(None)`: the whole note), while the caret and the note are as
    /// they were when it was selected. An explicit `node_sel` (Ctrl+A) wins.
    pub(crate) fn node_selection(&self) -> Option<Option<&TextPath>> {
        if let Some((p, caret, rev)) = self.node_sel.as_ref()
            && *caret == self.caret
            && *rev == self.doc_rev
            && self.anchor.is_none()
            && self.block_gap.is_none()
            && self.quote_gap.is_none()
        {
            return Some(p.as_ref());
        }
        if self.rule_selected() || self.closed_math_selected() {
            return Some(Some(&self.caret.path));
        }
        None
    }

    pub(crate) fn node_selected(&self) -> Option<&TextPath> {
        self.node_selection().flatten()
    }

    /// Whether the block at `path` is shaded as selected whole.
    pub(crate) fn node_covers(&self, path: &TextPath) -> bool {
        self.node_selection().is_some_and(|p| p.map_or(path.steps.is_empty(), |p| p == path))
    }

    pub(crate) fn sel_edge(&self) -> &crate::quoteedit::SelEdge {
        &self.sel_edge
    }

    pub(crate) fn sel_edge_mut(&mut self) -> &mut crate::quoteedit::SelEdge {
        &mut self.sel_edge
    }

    /// The caret is on a closed formula or on front matter whose source
    /// editor is not open: typing does not go there.
    pub(crate) fn caret_in_closed_block(&self) -> bool {
        let p = &self.caret.path;
        self.index_row_focused()
            || (self.block_gap.is_none()
                && ((self.doc.is_math_display(p) && !self.is_math_open(p))
                    || (self.doc.is_frontmatter(p) && self.prop_card.source_open != Some(p.block))
                    || (self.is_local_raw_block_cached(p) && !self.is_raw_block_open(p))
                    || matches!(self.doc.node(p), Some(Block::Raw { kind: RawKind::IndexRun, .. }))
                    || self.touches_raw_html_slot()))
    }

    pub(crate) fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_delete(cx) { return; }
        self.delete_forward(cx)
    }

    pub(crate) fn delete_forward(&mut self, cx: &mut Context<Self>) {
        if !self.enter_edit(EditGate::Editable, cx) || self.touches_raw_html_slot() || self.delete_selected_node(cx) || self.delete_cells(cx) || self.delete_from_gap(true, cx) {
            return;
        }
        self.stored_marks = None;
        if self.selection_range().is_none() && self.flat().atom_at(self.caret.at).is_some_and(picked) {
            let next = self.flat().next(self.caret.at);
            self.anchor = Some(self.caret.clone());
            self.caret.at = next;
            return cx.notify();
        }
        if self.delete_selection_with_undo(Kind::Deleting, false, cx) { return; }
        self.checkpoint(Kind::Deleting);
        let block = self.caret.path.block;
        let f = self.flat();
        if self.caret.at < f.text.len() {
            let next = crate::words::grapheme_next(&f.text, self.caret.at);
            let path = self.caret.path.clone();
            let at = self.caret.at;
            self.caret = self.doc.mutate(|d| d.delete_range(&path, at, next));
            return self.edited(block, cx);
        }
        self.delete_at_boundary(true, cx);
    }

    pub(crate) fn rule_at(&self, path: &TextPath) -> bool {
        path.cell.is_none() && matches!(self.doc.node(path), Some(Block::Raw { kind: RawKind::Rule, .. }))
    }

    fn rule_selected(&self) -> bool {
        self.block_gap.is_none() && self.quote_gap.is_none() && self.anchor.is_none() && self.rule_at(&self.caret.path)
    }

    fn closed_math_selected(&self) -> bool {
        self.block_gap.is_none()
            && self.quote_gap.is_none()
            && self.anchor.is_none()
            && self.doc.is_math_display(&self.caret.path)
            && !self.is_math_open(&self.caret.path)
    }

    /// Resolves `node_selection()` into an empty text block (or deletes it),
    /// returning the affected top-level block span `lo..old_hi` without touching undo.
    pub(crate) fn take_node_selection(&mut self, mode: NodeEdit) -> Option<(usize, usize)> {
        let here = self.node_selection().map(|p| p.cloned())?;
        self.node_sel = None;
        self.anchor = None;
        self.active = None;
        self.cells.sel = None;
        self.stored_marks = None;
        self.quote_gap = None;
        self.block_gap = None;
        self.math_edit.closed_sole = false;
        self.close_open_block_editors();
        self.math_pop = None;
        let Some(here) = here else {
            let block = match self.doc.blocks.first().map(|e| &e.block) {
                Some(Block::Heading { level, .. }) if matches!(mode, NodeEdit::ReplaceInline) => {
                    Block::Heading { level: *level, content: Vec::new() }
                }
                _ => Block::empty_paragraph(),
            };
            let old_len = self.doc.mutate(|d| {
                std::mem::replace(&mut d.blocks, vec![marklore_core::Entry::new(block, None)]).len()
            });
            self.caret = Caret { path: TextPath::top(0), at: 0 };
            return Some((0, old_len));
        };
        let old_len = self.doc.blocks.len();
        if matches!(mode, NodeEdit::Delete) {
            match self.doc.mutate_opt(|d| d.delete_node(&here)) {
                Some(Landing::Caret(c)) => self.caret = c,
                Some(Landing::Node(np)) => {
                    self.caret = Caret { path: np.clone(), at: 0 };
                    self.math_edit.closed_sole = self.doc.is_math_display(&np);
                    if !self.rule_at(&np) && !self.doc.is_math_display(&np) {
                        self.set_node_sel(Some(np));
                    }
                }
                None => {
                    let path = self.doc.text_paths().into_iter().next().unwrap_or(TextPath::top(0));
                    if self.flat_cached(&path).is_none() {
                        self.block_gap = Some((path.clone(), true));
                    }
                    self.caret = Caret { path, at: 0 };
                }
            }
            return Some((here.block.min(self.doc.blocks.len().saturating_sub(1)), old_len));
        }
        self.caret = self.doc.mutate(|d| d.clear_node(&here));
        Some((here.block, here.block + 1))
    }

    pub(super) fn delete_selected_node(&mut self, cx: &mut Context<Self>) -> bool {
        if self.node_selection().is_none() {
            return false;
        }
        self.checkpoint_isolated();
        let Some((lo, hi)) = self.take_node_selection(NodeEdit::Delete) else {
            return false;
        };
        let landed_node = self.node_sel.as_ref().and_then(|(p, ..)| p.clone());
        self.edited_span(lo, hi, cx);
        if let Some(np) = landed_node {
            self.apply_node_landing(np, cx);
        }
        true
    }

    /// Ctrl+Backspace, Ctrl+Delete: to the word boundary before or after; at
    /// the block's edge, as Backspace or Delete.
    fn delete_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.enter_edit(EditGate::Editable, cx) || self.touches_raw_html_slot() || self.delete_selected_node(cx) || self.delete_cells(cx) {
            return;
        }
        if self.block_gap.is_some() || (self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path)) {
            return if forward { self.delete_forward(cx) } else { self.delete_back(cx) };
        }
        self.stored_marks = None;
        if self.delete_selection_with_undo(Kind::Other, false, cx) { return; }
        let (text, at) = (self.flat().text, self.caret.at);
        let to = if forward { crate::words::word_right(&text, at) } else { crate::words::word_left(&text, at) };
        if to == at { return if forward { self.delete_forward(cx) } else { self.delete_back(cx) }; }
        self.checkpoint(Kind::Other);
        self.anchor = Some(Caret { path: self.caret.path.clone(), at: to });
        self.delete_selection_and_land(cx);
    }

    pub(super) fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_word(false, cx)
    }
    pub(super) fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_word(true, cx)
    }

    pub(crate) fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_enter(OpenDisposition::Default, window, cx) { return; }
        if !self.enter_edit(EditGate::Editable, cx) || self.touches_raw_html_slot() {
            return;
        }
        self.stored_marks = None;
        if let Some(np) = self.node_selection() {
            match np.cloned() {
                None => {
                    self.checkpoint_isolated();
                    let Some((lo, hi)) = self.take_node_selection(NodeEdit::ReplaceBlock) else { return };
                    let cur = self.caret.clone();
                    self.caret = self.doc.mutate(|d| d.enter(&cur));
                    return self.edited_span(lo, hi, cx);
                }
                Some(path) if self.doc.is_math_display(&path) && !self.is_math_open(&path) => {
                    if crate::settings::current().formula_edit.display_uses_popover() {
                        self.open_math_display(path, None, cx);
                    } else {
                        self.open_math_block(path, true, cx);
                    }
                    return;
                }
                Some(path) if self.is_diagram_atom(&path) => {
                    return self.open_diagram_source(&path, window, cx);
                }
                Some(path) if self.is_local_raw_block_cached(&path) => {
                    return self.open_raw_block(path, window, cx);
                }
                Some(path) => {
                    let after = self.doc.sibling_block(&path, false).is_some() || self.doc.sibling_block(&path, true).is_none();
                    self.node_sel = None;
                    self.checkpoint_isolated();
                    self.caret = self.doc.mutate(|d| d.insert_paragraph_beside_block(&path, after));
                    return self.edited_span(path.block, path.block + 1, cx);
                }
            }
        }
        if let Some(gblock) = self.materialize_quote_gap().or_else(|| self.materialize_block_gap()) {
            return self.edited(gblock, cx);
        }
        // On a formula selected whole: opened (popover or in-place source).
        if let Some(c) = self.formula_selected() {
            if crate::settings::current().formula_edit.inline_uses_popover() {
                self.open_math_inline(c.path, c.at, None, cx);
            } else {
                self.open_formula(c.path, c.at, true, cx);
            }
            return;
        }
        if let Some(c) = self.raw_inline_selected() {
            self.open_raw_inline(c.path, c.at, cx);
            return;
        }
        self.leave_cells_for(false);
        if self.caret.path.cell.is_some() {
            return self.cell_below(cx);
        }
        if self.selection_range().is_none() && marklore_core::rules::paragraph_enter_text(&self.doc, &self.caret).is_some() {
            if self.try_enter_display_math(cx) || self.try_enter_code_block(cx) || self.try_enter_details(cx) {
                return;
            }
            if marklore_core::rules::rule_marker(&self.doc, &self.caret).is_some() {
                self.checkpoint_isolated();
                let cur = self.caret.clone();
                if let Some(rule) = self.doc.mutate_opt(|d| marklore_core::rules::enter_rule(d, &cur)) {
                    self.caret = rule.caret;
                    return self.edited_span(rule.lo, rule.old_hi, cx);
                }
            }
        }
        self.checkpoint(Kind::Other);
        let before = self.caret.path.clone();
        let block = self.caret.path.block;
        if let Some(r) = self.source_selection() {
            self.anchor = None;
            *self.sel_edge_mut() = Default::default();
            self.caret = self.doc.mutate(|d| d.enter_source(&before, r.start, r.end));
            return self.edited(block, cx);
        }
        let span = self.take_selection();
        let cur = self.caret.clone();
        self.caret = self.doc.mutate(|d| {
            marklore_core::rules::enter_before_heading(d, &cur).unwrap_or_else(|| d.enter(&cur))
        });
        self.cancel_details_motion_if_summary(&before);
        match span {
            Some((lo, hi)) => self.edited_span(lo, hi, cx),
            None => self.edited(block, cx),
        }
    }

    pub(super) fn shift_enter(&mut self, _: &ShiftEnter, window: &mut Window, cx: &mut Context<Self>) {
        self.modified_enter(true, window, cx);
    }

    pub(super) fn mod_enter(&mut self, _: &ModEnter, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_enter(OpenDisposition::NewTab, window, cx) { return; }
        self.modified_enter(false, window, cx);
    }

    fn modified_enter(&mut self, hard_break: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enter_edit(EditGate::Editable, cx) || self.touches_raw_html_slot() {
            return;
        }
        if let Some(np) = self.node_selection() {
            if !hard_break {
                return;
            }
            if let Some(p) = np && self.rule_at(p) {
                return self.enter(&Enter, window, cx);
            }
            self.checkpoint_isolated();
            let Some((lo, hi)) = self.take_node_selection(NodeEdit::ReplaceBlock) else { return };
            self.stored_marks = None;
            let cur = self.caret.clone();
            if let Some(caret) = self.doc.mutate_opt(|d| marklore_core::rules::insert_hard_break(d, &cur)) {
                self.caret = caret;
            }
            return self.edited_span(lo, hi, cx);
        }
        if self.prop_card.source_open.is_some() {
            return self.exit_frontmatter_source(window, cx);
        }
        if self.raw_block_open().is_some() {
            return self.exit_raw_block(true, window, cx);
        }
        if self.quote_gap.is_some() || self.block_gap.is_some() {
            if hard_break && let Some(block) = self.materialize_quote_gap().or_else(|| self.materialize_block_gap()) {
                self.edited(block, cx);
            }
            return;
        }
        if self.doc.is_math_display(&self.caret.path) {
            return self.exit_math_display(cx);
        }
        if self.doc.is_code(&self.caret.path) {
            return self.exit_code(cx);
        }
        if !hard_break {
            return;
        }
        // Over selected cells, as typing over them (`CellSelection.replace`).
        if self.cells.sel.is_some() {
            self.undo.close();
        }
        self.checkpoint(Kind::Other);
        self.type_over_cells();
        self.stored_marks = None;
        let block = self.caret.path.block;
        let (lo, hi) = self.take_selection().unwrap_or((block, block + 1));
        let cur = self.caret.clone();
        if let Some(caret) = self.doc.mutate_opt(|d| marklore_core::rules::insert_hard_break(d, &cur)) {
            self.caret = caret;
            self.edited_span(lo, hi, cx);
        }
    }

    pub(crate) fn handle_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_index_tab(back, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if !self.editable {
            self.enter_prop_card_from_editor(back, window, cx);
            return;
        }
        if !self.enter_edit(EditGate::Editable, cx) || self.node_selection().is_some() {
            return;
        }
        self.stored_marks = None;
        self.leave_cells_for(true);
        if self.caret.path.cell.is_some() {
            return self.next_cell(!back, cx);
        }
        if self.doc.is_code(&self.caret.path) && !self.touches_raw_html_slot() {
            // Beside the code there is no line to indent.
            if self.gap_at_caret().is_none() && self.quote_gap.is_none() {
                self.indent_code(back, cx);
            }
            return;
        }
        let in_raw_or_code = self.doc.is_code(&self.caret.path)
            || self.doc.is_frontmatter(&self.caret.path)
            || self.is_local_raw_block_cached(&self.caret.path)
            || self.doc.is_math_display(&self.caret.path)
            || self.touches_raw_html_slot();
        if in_raw_or_code || self.list_level(!back, cx) {
            return;
        }
        let in_list = self.caret.path.steps.iter().any(|s| matches!(s, marklore_core::edit::Step::List(..)))
            || self.anchor.as_ref().is_some_and(|a| a.path.steps.iter().any(|s| matches!(s, marklore_core::edit::Step::List(..))));
        if crate::detailsedit::should_tab_enter_prop_card(true, false, in_list, false, true) {
            self.enter_prop_card_from_editor(back, window, cx);
        }
    }

    pub(super) fn tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_tab(false, window, cx);
    }

    /// Tab, Shift+Tab: every list item the selection touches one level in or out.
    fn list_level(&mut self, sink: bool, cx: &mut Context<Self>) -> bool {
        let a = self.anchor.clone().unwrap_or_else(|| self.caret.clone());
        let cur = self.caret.clone();
        let snap = self.snapshot();
        let gap = self.gap_at_caret();
        let moved = self.doc.mutate_opt(|d| {
            if sink { d.indent_range(&a, &cur) } else { d.outdent_range(&a, &cur) }
        });
        if let Some((na, nc)) = moved {
            self.push_undo(snap);
            let block = self.caret.path.block;
            self.anchor = self.anchor.is_some().then_some(na);
            self.caret = nc;
            // The place beside a block goes along with the block.
            let beside = gap.is_some();
            self.block_gap = gap.map(|(_, after)| (self.caret.path.clone(), after));
            self.drop_stray_gap();
            // No place there any more: the caret goes to the text next to the block.
            if beside && self.block_gap.is_none() && let Some(next) = self.caret_next_to(&self.caret.path) {
                self.caret = next;
            }
            self.edited(block, cx);
            true
        } else {
            false
        }
    }

    pub(super) fn shift_tab(&mut self, _: &ShiftTab, window: &mut Window, cx: &mut Context<Self>) {
        self.handle_tab(true, window, cx);
    }

    fn step(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_step(forward, select, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if select && self.node_selection().is_some() && self.step_select_atom(forward, cx) {
            return;
        }
        if select
            && self.anchor.is_some()
            && (self.is_selectable_atom(&self.caret.path) || self.sel_edge.head_before || self.sel_edge.head_after)
            && self.step_select_atom(forward, cx)
        {
            return;
        }
        if select && !self.resolve_gap_for_select(forward) {
            return;
        }
        if self.arrow_cells(crate::tablecell::Axis::Horiz, forward, select, cx) {
            return;
        }
        if select && !forward && self.picked_inline
            && let Some(start) = self.formula_selected()
            && self.anchor.as_ref() == Some(&start)
        {
            self.anchor = Some(std::mem::replace(&mut self.caret, start));
        }
        if !select && self.step_from_node_selection(forward, cx) {
            return;
        }
        if select {
            self.quote_gap = None;
            self.block_gap = None;
        } else if self.step_from_quote_gap(forward, cx)
            || self.step_from_block_gap(forward, cx)
            || self.step_from_closed_math(forward, cx)
        {
            return;
        }
        if !select {
            if let Some(range) = self.selection_range() {
                if range.start == range.end && range.task != marklore_core::select::TaskSel::None {
                    self.anchor = None;
                    self.sel_edge.task_anchor = 0;
                    self.sel_edge.task_caret = if forward { 0 } else { 2 };
                    return cx.notify();
                }
                let target = if forward { range.end } else { range.start };
                let keep_tail = forward && range.end_after;
                let keep_head = !forward && range.start_before;
                self.move_to(target, false, cx);
                if keep_tail || keep_head {
                    self.apply_node_landing(self.caret.path.clone(), cx);
                }
                return;
            }
        }
        let f = self.flat();
        let at = self.caret.at;
        if !select && self.step_inline_code_edge(&f, forward, cx) {
            return;
        }
        if self.step_task_edge(forward, select, cx) {
            return;
        }
        // Into a formula beside the caret: in in-place mode, its source opened,
        // the caret at its far end going right, its near end going left
        // (Electron's `stepIn`). In popover mode, arrows step over it as one atom.
        if !select && !crate::settings::current().formula_edit.inline_uses_popover() {
            let beside = if forward { Some(at) } else { (at > 0).then(|| f.prev(at)) };
            if let Some(b) = beside.filter(|&b| matches!(f.atom_at(b), Some(Inline::Math { .. }))) {
                if self.open_formula(self.caret.path.clone(), b, forward, cx) {
                    return;
                }
            }
        }
        // One visible character (grapheme cluster), as Backspace and Delete take.
        let next = if forward {
            (at < f.text.len()).then(|| crate::words::grapheme_next(&f.text, at))
        } else {
            (at > 0).then(|| crate::words::grapheme_prev(&f.text, at))
        };
        match next {
            Some(n) => self.move_to(Caret { path: self.caret.path.clone(), at: n }, select, cx),
            None => {
                if select && self.step_select_atom(forward, cx) {
                    return;
                }
                if !select && let Some((path, _)) = self.doc.sibling_block(&self.caret.path, forward)
                    && self.is_selectable_atom(&path)
                {
                    return self.apply_node_landing(path, cx);
                }
                if !select && (self.try_leave_quote(forward, cx) || self.try_leave_block(forward, cx) || self.try_leave_details_block(forward, cx)) {
                    return;
                }
                if !select
                    && let Some(path) = self.structural_neighbor(&self.caret.path, forward)
                    && self.is_selectable_atom(&path)
                {
                    return self.apply_node_landing(path, cx);
                }
                if !select && self.caret.path.cell.is_none() && self.doc.sibling_block(&self.caret.path, forward).is_none_or(|(s, _)| s.block != self.caret.path.block) && self.try_enter_index_from_prose(self.caret.path.block, forward, select, cx) { return; }
                if let Some(p) = self.step_place(forward, select) {
                    if !select && self.is_selectable_atom(&p) {
                        return self.apply_node_landing(p, cx);
                    }
                    let at = if forward { 0 } else { self.flat_cached(&p).map(|f| f.text.len()).unwrap_or(0) };
                    self.move_to(Caret { path: p, at }, select, cx);
                }
            }
        }
    }

    fn step_inline_code_edge(&mut self, flat: &Flat, forward: bool, cx: &mut Context<Self>) -> bool {
        use marklore_core::rules::inline_code_sides;

        let at = self.caret.at;
        let (before, after) = inline_code_sides(flat, at);
        let ahead = if forward { after } else { before };
        if before.code != after.code {
            let inside = self.stored_marks.unwrap_or(before).code;
            if ahead.code != inside {
                self.stored_marks = Some(ahead);
                cx.notify();
                return true;
            }
            return false;
        }

        use crate::words::{grapheme_next, grapheme_prev};
        let next = if forward { grapheme_next(&flat.text, at) } else { grapheme_prev(&flat.text, at) };
        let (left, right) = inline_code_sides(flat, next);
        if left.code == right.code {
            return false;
        }
        self.move_to(Caret { path: self.caret.path.clone(), at: next }, false, cx);
        self.stored_marks = Some(if forward { left } else { right });
        true
    }

    /// The inline code whose edge the caret stands at, in `flat`, the text
    /// drawn for the caret's block.
    pub(crate) fn inline_code_ring(&self, flat: &Flat) -> Option<Range<usize>> {
        let at = self.caret.at;
        let (before, after) = marklore_core::rules::inline_code_sides(flat, at);
        if before.code == after.code || !self.stored_marks.unwrap_or(before).code {
            return None;
        }
        let mut start = if before.code { flat.prev(at) } else { at };
        let mut end = flat.next(start);
        while start > 0 && flat.marks_at(start).code {
            start = flat.prev(start);
        }
        while end < flat.text.len() && flat.marks_at(flat.next(end)).code {
            end = flat.next(end);
        }
        Some(start..end)
    }

    /// Ctrl+Left, Ctrl+Right: by words (`words.rs`); past a block's edge,
    /// into the next block.
    fn word_step(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if select && self.node_selection().is_some() && self.step_select_atom(forward, cx) {
            return;
        }
        if select && !self.resolve_gap_for_select(forward) {
            return;
        }
        if !select
            && (self.block_gap.is_some()
                || (self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path)))
        {
            return self.step(forward, false, cx);
        }
        let text = self.flat().text;
        let at = self.caret.at;
        let to = if forward { crate::words::word_right(&text, at) } else { crate::words::word_left(&text, at) };
        if to == at {
            return self.step(forward, select, cx);
        }
        self.move_to(Caret { path: self.caret.path.clone(), at: to }, select, cx);
    }

    pub(super) fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.word_step(false, false, cx))
    }
    pub(super) fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.word_step(true, false, cx))
    }
    pub(super) fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.word_step(false, true, cx)
    }
    pub(super) fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.word_step(true, true, cx)
    }

    pub(super) fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.step(false, false, cx))
    }
    pub(super) fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        self.arrow(cx, |e, cx| e.step(true, false, cx))
    }
    pub(super) fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.step(false, true, cx)
    }
    pub(super) fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.step(true, true, cx)
    }

    fn step_from_node_selection(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(np) = self.node_selection() else {
            return false;
        };
        match np.cloned() {
            None => self.doc_edge(forward, false, cx),
            Some(p) if self.doc.is_math_display(&p) && !self.is_math_open(&p) => {
                if !self.step_from_closed_math(forward, cx) {
                    return false;
                }
            }
            Some(p) => {
                self.node_sel = None;
                self.block_gap = Some((p, forward));
                self.step_from_block_gap(forward, cx);
                // Nothing further on: the caret goes to the block it is beside.
                if let Some((p, _)) = &self.block_gap {
                    self.caret = Caret { path: p.clone(), at: 0 };
                    self.active = None;
                }
            }
        }
        true
    }

    /// The x (in the window) Up and Down keep: the column the first of them
    /// started from, while the caret stands where the last one left it in
    /// the note as it was and the text column has not moved; else the
    /// caret's own.
    pub(crate) fn vertical_x(&self) -> Option<Pixels> {
        if let Some((x, column, caret, rev)) = &self.goal_x
            && *caret == self.caret
            && *rev == self.doc_rev
            && *column == self.text_column()
        {
            return Some(*x);
        }
        self.active_layout().map(|(b, lay)| b.origin.x + lay.caret_rect(self.caret.at, self.upstream).origin.x)
    }

    /// The left edge and the width of the text column, as last laid out.
    fn text_column(&self) -> (Pixels, Pixels) {
        let view = self.list.viewport_bounds();
        let set = px(self.column_width_for_list(f32::from(view.size.width)));
        let width = set.min(view.size.width - px(crate::shell_style::layout::NOTE_PAD_X * 2.0));
        (view.center().x - width / 2.0, width)
    }

    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let goal = self.vertical_x();
        self.vertical_step(down, select, cx);
        // Every other caret move (`move_to_opts`) and every edit ends it.
        self.goal_x = goal.map(|x| (x, self.text_column(), self.caret.clone(), self.doc_rev));
    }

    fn vertical_step(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_vertical(down, select, cx) { return; }
        if self.marked.is_some() {
            return;
        }
        if select && !self.resolve_gap_for_select(down) {
            return;
        }
        if self.arrow_cells(crate::tablecell::Axis::Vert, down, select, cx) {
            return;
        }
        if !select && self.step_from_node_selection(down, cx) {
            return;
        }
        if select {
            self.quote_gap = None;
            self.block_gap = None;
        } else if self.step_from_quote_gap(down, cx)
            || self.step_from_block_gap(down, cx)
            || self.step_from_closed_math(down, cx)
        {
            return;
        }
        if let Some((b, lay)) = self.active_layout() {
            let goal_x = self.vertical_x().map(|x| x - b.origin.x);
            if let Some((at, upstream)) = lay.vertical(self.caret.at, down, self.upstream, goal_x) {
                self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
                self.upstream = upstream;
                return;
            }
        }
        if !select && (self.try_leave_quote(down, cx) || self.try_leave_block(down, cx) || self.try_leave_details_block(down, cx) || self.leave_table(down, cx)) {
            return;
        }
        if !select
            && self.caret.path.cell.is_none()
            && let Some(sib) = self.structural_neighbor(&self.caret.path, down)
            && self.is_selectable_atom(&sib)
        {
            return self.apply_node_landing(sib, cx);
        }
        if let Some(c) = self
            .table_vertical(down, select)
            .or_else(|| self.code_vertical(down, select))
            .or_else(|| self.math_vertical(down, select))
            .or_else(|| self.quote_vertical(down, select))
            .or_else(|| self.frontmatter_vertical(down, select))
        {
            if !select && self.is_selectable_atom(&c.path) {
                return self.apply_node_landing(c.path, cx);
            }
            return self.move_to(c, select, cx);
        }
        if !select && self.caret.path.cell.is_none() && self.doc.sibling_block(&self.caret.path, down).is_none_or(|(s, _)| s.block != self.caret.path.block) && self.try_enter_index_from_prose(self.caret.path.block, down, select, cx) { return; }
        match self.neighbour(down) {
            Some(p) => self.move_to(Caret { at: self.column_in(&p, down), path: p }, select, cx),
            // First or last line of the note: to its start or end.
            None => {
                let at = if down { self.flat().text.len() } else { 0 };
                self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
            }
        }
    }

    pub(super) fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, false, cx)
    }
    pub(super) fn down(&mut self, _: &Down, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, false, cx)
    }
    pub(super) fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(false, true, cx)
    }
    pub(super) fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        self.vertical(true, true, cx)
    }

    /// Home or End: the start or end of the line as shown (a wrapped
    /// paragraph has several), as in a browser.
    fn line_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        if self.try_index_line_edge(end, select, cx) { return; }
        if self.marked.is_some() || (select && !self.resolve_gap_for_select(end)) {
            return;
        }
        if !select && self.block_gap.is_some() {
            self.step_from_block_gap(end, cx);
            return;
        }
        if !select && self.doc.is_math_display(&self.caret.path) && !self.is_math_open(&self.caret.path) {
            return;
        }
        let len = self.flat().text.len();
        let at = self
            .active_layout()
            .map(|(_, l)| l.line_edge(self.caret.at, end, self.upstream))
            .unwrap_or(if end { len } else { 0 });
        self.move_to(Caret { path: self.caret.path.clone(), at }, select, cx);
        // At a wrap, the end of this line, not the start of the next.
        self.upstream = end;
    }

    pub(super) fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, false, cx)
    }
    pub(super) fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, false, cx)
    }
    pub(super) fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(false, true, cx)
    }
    pub(super) fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.line_edge(true, true, cx)
    }

    /// Ctrl+Home, Ctrl+End: the start or end of the note (Electron's
    /// `Mod-Home`, `Mod-End`); with Shift, the selection extended there.
    fn doc_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if select && !self.resolve_gap_for_select(end) {
            return;
        }
        if self.editable && !select {
            let visible = 0..self.doc.blocks.len();
            let edge = if end {
                visible.rev().find(|&block| !self.folded_away(block))
            } else {
                visible.into_iter().find(|&block| !self.folded_away(block))
            };
            if let Some(block) = edge {
                let path = TextPath::top(block);
                let atom = matches!(self.doc.node(&path), Some(Block::Raw { .. } | Block::MathDisplay { .. }))
                    && !self.doc.is_code(&path)
                    && !self.is_math_open(&path)
                    && self.prop_card.source_open != Some(block)
                    && !self.is_raw_block_open(&path);
                if atom {
                    self.move_to(Caret { path: path.clone(), at: 0 }, false, cx);
                    self.close_math_quiet();
                    self.math_edit.closed_sole = self.doc.is_math_display(&path);
                    self.block_gap = Some((path, end));
                    return;
                }
            }
        }
        let can_land = |p: &TextPath| {
            if select {
                self.may_select_to(p)
            } else {
                p.cell.is_none()
                    && !self.doc.is_frontmatter(p)
                    && !self.doc.is_math_display(p)
                    && !self.is_local_raw_block_cached(p)
            }
        };
        let p = if end {
            (0..self.doc.blocks.len())
                .rev()
                .flat_map(|b| self.shown_places_in(b).into_iter().rev())
                .find(&can_land)
        } else {
            (0..self.doc.blocks.len())
                .flat_map(|b| self.shown_places_in(b))
                .find(&can_land)
        };
        let Some(p) = p else { return };
        let at = if end { self.flat_cached(&p).map(|f| f.text.len()).unwrap_or(0) } else { 0 };
        self.move_to(Caret { path: p, at }, select, cx);
    }
    pub(super) fn doc_start(&mut self, _: &DocStart, _: &mut Window, cx: &mut Context<Self>) {
        self.doc_edge(false, false, cx)
    }
    pub(super) fn doc_end(&mut self, _: &DocEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.doc_edge(true, false, cx)
    }
    pub(super) fn select_doc_start(&mut self, _: &SelectDocStart, _: &mut Window, cx: &mut Context<Self>) { self.doc_edge(false, true, cx) }
    pub(super) fn select_doc_end(&mut self, _: &SelectDocEnd, _: &mut Window, cx: &mut Context<Self>) { self.doc_edge(true, true, cx) }

    /// Ctrl+Up, Ctrl+Down (Shift: extending the selection): by paragraphs,
    /// as Windows moves the caret: to the start of the text block, or of the
    /// one before or after it.
    fn para_step(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        if self.marked.is_some() || (select && !self.resolve_gap_for_select(down)) {
            return;
        }
        if !select && self.step_from_node_selection(down, cx) {
            return;
        }
        if !select && (self.step_from_quote_gap(down, cx) || self.step_from_block_gap(down, cx)) {
            return;
        }
        if !select && !down && self.caret.at > 0 {
            return self.move_to(Caret { path: self.caret.path.clone(), at: 0 }, false, cx);
        }
        if !select
            && let Some(sib) = self.structural_neighbor(&self.caret.path, down)
            && self.is_selectable_atom(&sib)
        {
            return self.apply_node_landing(sib, cx);
        }
        let path = self.caret.path.clone();
        let to = match self.step_place(down, select) {
            _ if !down && self.caret.at > 0 => Caret { path, at: 0 },
            Some(p) => Caret { path: p, at: 0 },
            None => Caret { at: if down { self.flat().text.len() } else { 0 }, path },
        };
        if !select && self.is_selectable_atom(&to.path) {
            return self.apply_node_landing(to.path, cx);
        }
        self.move_to(to, select, cx);
    }
    pub(super) fn para_up(&mut self, _: &ParaUp, _: &mut Window, cx: &mut Context<Self>) { self.para_step(false, false, cx) }
    pub(super) fn para_down(&mut self, _: &ParaDown, _: &mut Window, cx: &mut Context<Self>) { self.para_step(true, false, cx) }
    pub(super) fn select_para_up(&mut self, _: &SelectParaUp, _: &mut Window, cx: &mut Context<Self>) { self.para_step(false, true, cx) }
    pub(super) fn select_para_down(&mut self, _: &SelectParaDown, _: &mut Window, cx: &mut Context<Self>) { self.para_step(true, true, cx) }

    fn page_scroll(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_ctx_menu(true, window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.end_navigation_before_scroll();
        self.note_manual_scroll(cx);
        let view = f32::from(self.list.viewport_bounds().size.height);
        if view <= 0.0 {
            return;
        }
        let step = view * 0.875;
        self.smooth_scroll.clone().scroll_by(if down { step } else { -step }, window, cx);
        cx.notify();
    }
    pub(super) fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.page_scroll(false, window, cx);
    }
    pub(super) fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.page_scroll(true, window, cx);
    }

    fn rendered_selection(&self) -> Option<marklore_core::clipboard::RenderedCopy> {
        if let Some(cells) = &self.cells.sel {
            self.rendered_cells(cells)
        } else if let Some(p) = self.node_selection() {
            if p.is_none() && !self.editable {
                Some(self.doc.copy_read_all_rendered(
                    self.prop_card.unfolded,
                    self.prop_card.more_open,
                    &|path| self.sorted_order(path).map(|o| o.iter().copied().collect()),
                ))
            } else {
                Some(self.doc.copy_node_rendered(p, &|path| self.sorted_order(path).map(|o| o.iter().copied().collect())))
            }
        } else {
            self.selection_range().map(|r| {
                self.doc.copy_rendered_range_with_fm(
                    &r,
                    self.prop_card.unfolded,
                    self.prop_card.more_open,
                    &|p| self.sorted_order(p).map(|o| o.iter().copied().collect()),
                )
            })
        }
    }

    /// Copied HTML for other programs: the pictures this note shows name
    /// their files.
    fn html_with_picture_files(&self, html: &str, cx: &mut Context<Self>) -> String {
        let grants = crate::images::grants_snapshot(cx);
        marklore_core::clipboard::with_picture_files(html, |src| {
            crate::images::imggrants::shown_file_url(&self.file, self.library_root.as_deref(), src, &grants)
        })
    }

    /// Copies the current selection as Markdown plain text plus a rendered
    /// HTML flavour (`Ctrl+C`, `Ctrl+X`).
    pub(crate) fn copy_with_html(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.copied() else { return false };
        let plain_only = self.modes.is_source()
            || (self.node_selection().is_none()
                && self.cells.sel.is_none()
                && self.selection_range().is_some_and(|r| {
                    !r.start_before
                        && !r.end_after
                        && r.task == marklore_core::select::TaskSel::None
                        && r.start.path == r.end.path
                        && (self.doc.is_code(&r.start.path)
                            || self.doc.is_frontmatter(&r.start.path)
                            || self.is_local_raw_block_cached(&r.start.path)
                            || self.doc.is_math_display(&r.start.path))
                }));
        if !plain_only
            && let Some(rc) = self.rendered_selection()
            && !(rc.html.is_empty() && rc.text.is_empty())
        {
            let wrapped = format!("<div {MARKLORE_MD_MARKER}>{}</div>", self.html_with_picture_files(&rc.html, cx));
            write_rich_clipboard(&wrapped, &text, cx);
            return true;
        }
        Self::write_clipboard_text(text, cx);
        true
    }

    /// Copies the current selection as rendered HTML + clean plain text (`Ctrl+Shift+C`).
    pub(crate) fn copy_rendered(&mut self, cx: &mut Context<Self>) {
        if self.has_l3_modal() || self.modes.is_source() {
            return;
        }
        let Some(rc) = self.rendered_selection() else {
            return;
        };
        if rc.html.is_empty() && rc.text.is_empty() {
            return;
        }
        write_rich_clipboard(&self.html_with_picture_files(&rc.html, cx), &rc.text, cx);
        self.show_toast(marklore_core::i18n::t("已复制"), cx);
    }

    pub(crate) fn finish_composition(&mut self, cx: &mut Context<Self>) {
        if let Some(range) = self.marked.clone() {
            // The text is in the note already: whatever has opened over the note since, the composition ends.
            let text = self.flat().text.get(range).unwrap_or("").to_string();
            self.commit_input(None, &text, cx);
        } else {
            self.composition_before = None;
        }
    }

    /// Commit ordinary input or replace the active preedit with its result.
    fn commit_input(&mut self, range_utf16: Option<Range<usize>>, text: &str, cx: &mut Context<Self>) {
        let cfg = crate::settings::current();
        let composition = self.composition_before.take();
        let composing = composition.is_some();
        if let Some(composition) = composition {
            if text.is_empty() {
                return self.restore(composition.before, cx);
            }
            if !composition.joins_display_edit {
                self.push_undo(composition.before);
            }
            // Later adjacent typing can continue the commit's history group.
            self.undo.join(Kind::Typing, &self.caret, true);
        }
        // Over a block selected whole: it goes, in the same step as what is typed.
        let over_node = if !composing && self.node_selection().is_some() {
            self.checkpoint_isolated();
            let span = self.take_node_selection(NodeEdit::ReplaceInline);
            self.undo.join(Kind::Typing, &self.caret, true);
            span
        } else {
            None
        };
        let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
        if gap_block.is_none() && !composing && over_node.is_none() {
            // Over selected cells: one step with the cells and what is typed.
            if self.cells.sel.is_some() {
                self.undo.close();
            }
            self.checkpoint(Kind::Typing);
        }
        self.type_over_cells();
        let (r, (mut lo, mut hi)) = self.input_range(range_utf16);
        if let Some((nlo, nhi)) = over_node {
            lo = lo.min(nlo);
            hi = hi.max(nhi);
        }
        if let Some(gb) = gap_block {
            lo = lo.min(gb);
            hi = hi.max(gb + 1);
        }
        let pre_input = (!composing
            && cfg.formula_edit.display_uses_popover()
            && !text.is_empty()
            && text.chars().all(char::is_whitespace))
        .then(|| self.snapshot());
        let path = self.caret.path.clone();
        if self.is_local_raw_block_cached(&path) || self.doc.is_code(&path) {
            let stored = self.stored_marks.take();
            self.caret = self.doc.mutate(|d| {
                marklore_core::rules::replace_range_with_marks(d, &path, r.start, r.end, text, stored)
            });
            self.marked = None;
            self.anchor = None;
            self.edited_span(lo, hi, cx);
            return;
        }
        if r.start != r.end {
            self.doc.mutate(|d| {
                d.delete_range(&path, r.start, r.end);
            });
        }
        let from = Caret { path, at: r.start };
        let stored = self.stored_marks.take();
        let inside_code = stored
            .unwrap_or_else(|| marklore_core::rules::inline_code_sides(&self.flat(), from.at).0)
            .code;
        let typed_markdown = (cfg.type_markdown && !inside_code)
            .then(|| marklore_core::rules::typed_markdown_source(&self.doc, &from, text)).flatten();
        self.caret = self.doc.mutate(|d| {
            marklore_core::rules::insert_text_with_marks(d, &from, text, stored)
        });
        self.marked = None;
        self.anchor = None;
        let typed_len = self.caret.at.saturating_sub(r.start);
        // A shortcut is part of the input's step (an undo goes back to before it).
        if marklore_core::rules::has_input_rule_match(&self.doc, &self.caret, typed_len) {
            let before_rule = cfg.formula_edit.display_uses_popover().then(|| self.snapshot());
            let cur = self.caret.clone();
            if let Some(res) = self.doc.mutate_opt(|d| marklore_core::rules::apply_input_rule(d, &cur, typed_len)) {
                self.caret = res.caret;
                self.edited_span(lo.min(res.lo), hi.max(res.old_hi), cx);
                self.undo.close();
                if let Some(before) = before_rule.filter(|_| self.doc.is_math_display(&self.caret.path)) {
                    self.open_math_display_from_rule(self.caret.path.clone(), (!composing).then_some(before), pre_input, cx);
                }
                return;
            }
        }
        let cur = self.caret.clone();
        if let Some((source, before)) = typed_markdown
            && let Some(caret) = self.doc.mutate_opt(|d| marklore_core::rules::apply_typed_markdown(d, &cur, &source, &before))
        {
            let flat = self.flat_cached(&caret.path).unwrap_or_else(|| Flat::from_inlines(&[]));
            self.stored_marks = Some(if caret.at < flat.text.len() { flat.marks_at(flat.next(caret.at)) } else { Default::default() });
            self.caret = caret;
        }
        self.edited_span(lo, hi, cx);
    }

    /// What the input method replaces: its range, else the composition, else
    /// the selection (deleted first: it may span blocks), else nothing at the
    /// caret. Also the top-level blocks the edit may touch.
    fn input_range(&mut self, range_utf16: Option<Range<usize>>) -> (Range<usize>, (usize, usize)) {
        let block = self.caret.path.block;
        if let Some(r) = range_utf16 {
            return (range_from_utf16(&self.flat().text, r), (block, block + 1));
        }
        if let Some(m) = self.marked.clone() {
            return (m, (block, block + 1));
        }
        if let Some(r) = self.source_selection() {
            self.anchor = None;
            *self.sel_edge_mut() = Default::default();
            return (r, (block, block + 1));
        }
        let span = self.take_selection();
        (self.caret.at..self.caret.at, span.unwrap_or((block, block + 1)))
    }

    fn enter_text_input(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        self.flush_drag_move(cx);
        let unfocused_in_lib = self.library_root.is_some() && !self.focus.is_focused(window);
        if self.editable && !unfocused_in_lib {
            self.commit_pending_source(cx);
        }
        if unfocused_in_lib
            || !self.enter_edit(EditGate::EditableIme, cx)
            || self.touches_raw_html_slot()
            || (self.caret_in_closed_block() && self.node_selection().is_none() && self.selection_range().is_none())
        {
            return false;
        }
        self.finish_drag(cx);
        true
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(&mut self, range_utf16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let f = self.flat();
        let r = range_from_utf16(&f.text, range_utf16);
        actual.replace(range_to_utf16(&f.text, r.clone()));
        Some(f.text[r].to_string())
    }

    fn selected_text_range(&mut self, _ignore: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let f = self.flat();
        // A selection over several blocks shows the input method the caret.
        let r = self.sel_in_block().unwrap_or(self.caret.at..self.caret.at);
        Some(UTF16Selection {
            range: range_to_utf16(&f.text, r),
            reversed: self.anchor.as_ref().is_some_and(|a| (&a.path, a.at) > (&self.caret.path, self.caret.at)),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let f = self.flat();
        self.marked.as_ref().map(|m| range_to_utf16(&f.text, m.clone()))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(cx);
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enter_text_input(window, cx) {
            return;
        }
        // Typing `$` in Edit mode (when popover is enabled for inline formulas
        // and not escaped by `\`) opens the inline formula popover immediately.
        // At its place beside a block, whatever that block is, as in an empty paragraph.
        let beside = self.gap_at_caret().is_some();
        let cfg = crate::settings::current();
        if cfg.type_markdown
            && cfg.formula_edit.inline_uses_popover()
            && text == "$"
            && range_utf16.is_none()
            && self.marked.is_none()
            && self.cells.sel.is_none()
            && self.node_selection().is_none()
            && (beside
                || (!self.doc.is_code(&self.caret.path)
                    && !self.doc.is_frontmatter(&self.caret.path)
                    && !self.is_local_raw_block_cached(&self.caret.path)
                    && !self.doc.is_math_display(&self.caret.path)))
        {
            let can_open = if beside {
                true
            } else {
                match self.sel() {
                    Some((s, e)) => s.path == e.path,
                    None => self.flat_cached(&self.caret.path).is_some_and(|f| {
                        !f.marks_at(self.caret.at).src && !self.stored_marks.unwrap_or(marklore_core::rules::inline_code_sides(&f, self.caret.at).0).code
                            && !crate::mathpop::is_escaped_dollar(&f.text, self.caret.at)
                    }),
                }
            };
            if can_open {
                let snap = self.snapshot();
                let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
                let (s, e) = self.sel().unwrap_or_else(|| (self.caret.clone(), self.caret.clone()));
                if let Some(c) = self.doc.mutate_opt(|d| marklore_core::rules::insert_inline_formula(d, &s, &e)) {
                    let lo = gap_block.map_or(s.path.block, |gb| gb.min(s.path.block));
                    let hi = gap_block.map_or(e.path.block + 1, |gb| (gb + 1).max(e.path.block + 1));
                    self.stored_marks = None;
                    self.anchor = None;
                    self.edited_span(lo, hi, cx);
                    self.open_math_inline(c.path, c.at, Some(snap), cx);
                    return;
                }
            }
        }
        self.commit_input(range_utf16, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enter_text_input(window, cx) {
            return;
        }
        let clean: String = text.chars().filter(|&c| !matches!(c, '\n' | '\r')).collect();
        if clean.is_empty() {
            if let Some(composition) = self.composition_before.take() {
                self.restore(composition.before, cx);
            }
            return;
        }
        let mut over_node = None;
        let first = self.composition_before.is_none();
        if first {
            // A display formula's source uses the code editor's typing history.
            let joins_display_edit = self.is_math_open(&self.caret.path)
                && self.undo.recent_in(&self.caret.path);
            self.composition_before = Some(Composition { before: self.snapshot(), joins_display_edit });
            // The composition's step holds a block selected whole too.
            over_node = self.take_node_selection(NodeEdit::ReplaceInline);
        }
        self.type_over_cells();
        let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
        let (r, (mut lo, mut hi)) = self.input_range(range_utf16);
        if let Some((nlo, nhi)) = over_node {
            lo = lo.min(nlo);
            hi = hi.max(nhi);
        }
        if let Some(gb) = gap_block {
            lo = lo.min(gb);
            hi = hi.max(gb + 1);
        }
        let path = self.caret.path.clone();
        if first && self.stored_marks.is_none() {
            self.stored_marks = Some(marklore_core::rules::inline_code_sides(&self.flat(), r.start).0);
        }
        let marks = self.stored_marks;
        let end = self.doc.mutate(|d| {
            marklore_core::rules::replace_range_with_marks(d, &path, r.start, r.end, &clean, marks)
        }).at;
        self.marked = Some(r.start..end);
        let caret_at = match &new_selected_utf16 {
            Some(sel) => r.start + utf16_to_byte(&clean, sel.end),
            None => end,
        };
        self.caret = Caret { path, at: caret_at.min(end) };
        self.anchor = new_selected_utf16
            .map(|sel| Caret { path: self.caret.path.clone(), at: r.start + utf16_to_byte(&clean, sel.start) })
            .filter(|anchor| *anchor != self.caret);
        self.edited_span(lo, hi, cx);
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, _element: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let (bounds, lay) = self.active.as_ref()?;
        let f = self.flat();
        let r = range_from_utf16(&f.text, range_utf16);
        let rect = lay.rects(r.clone()).into_iter().next().unwrap_or_else(|| lay.caret_rect(r.start, self.upstream));
        Some(Bounds { origin: bounds.origin + rect.origin, size: rect.size })
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let (bounds, lay) = self.active.as_ref()?;
        let at = lay.index_for(p - bounds.origin);
        Some(byte_to_utf16(&self.flat().text, at))
    }
}

#[cfg(all(test, feature = "shot"))]
mod tests {
    use super::*;

    /// Shift+Right, Left, Backspace and Delete each take a whole emoji with
    /// its skin tone.
    #[test]
    fn arrows_backspace_and_delete_take_one_visible_character() {
        let thumbs = "\u{1F44D}\u{1F3FD}";
        let n = thumbs.len();
        let source = format!("a{thumbs}{thumbs}b\n");
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), &source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.move_to(Caret { path: TextPath::top(0), at: 1 }, false, cx);
                    e.step(true, true, cx);
                    assert_eq!((e.anchor.as_ref().map(|a| a.at), e.caret.at), (Some(1), 1 + n));
                    e.move_to(Caret { path: TextPath::top(0), at: 1 + 2 * n }, false, cx);
                    e.step(false, false, cx);
                    assert_eq!(e.caret.at, 1 + n);
                    e.delete_back(cx);
                    assert_eq!(e.doc.save(), format!("a{thumbs}b\n"));
                    assert_eq!(e.caret.at, 1);
                    e.delete_forward(cx);
                    assert_eq!(e.doc.save(), "ab\n");
                });
            })
            .unwrap();
    }

    /// Left over an emoji of two characters stops at the edge of the code
    /// before it, still outside the code; Right the same from the other side.
    #[test]
    fn a_step_to_the_edge_of_inline_code_takes_one_visible_character() {
        let heart = "\u{2764}\u{FE0F}";
        let source = format!("{heart}`code`{heart}\n");
        let n = heart.len();
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), &source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    for (from, forward, edge) in [(2 * n + 4, false, n + 4), (0, true, n)] {
                        e.move_to(Caret { path: TextPath::top(0), at: from }, false, cx);
                        e.step(forward, false, cx);
                        assert_eq!(e.caret.at, edge);
                        assert!(e.stored_marks.is_some_and(|m| !m.code), "text typed at {edge} stays outside the code");
                    }
                });
            })
            .unwrap();
    }

    /// The column Up and Down keep ends when the text column moves: after
    /// the window got narrower, Down goes on from where the caret stands.
    #[test]
    fn the_kept_column_ends_when_the_text_column_moves() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("a.md".into(), "abcdefgh\n\nab\n\nabcdefgh\n".into(), None, style, "test", 18, std::path::PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.move_to(Caret { path: TextPath::top(0), at: 6 }, false, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.vertical(true, false, cx)));
        vcx.simulate_resize(gpui::size(gpui::px(800.0), gpui::px(700.0)));
        vcx.run_until_parked();
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.vertical(true, false, cx)));
        let caret = vcx.update(|_, cx| ed.read(cx).caret.clone());
        assert_eq!((caret.path.block, caret.at), (2, 2));
    }

    /// Up and Down, with Shift too, keep the column the first press started
    /// from over a shorter block between; a move to the side ends it.
    #[test]
    fn up_and_down_keep_the_column_over_a_short_block() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("a.md".into(), "abcdefgh\n\nab\n\nabcdefgh\n".into(), None, style, "test", 18, std::path::PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        let mut press = |f: &dyn Fn(&mut Editor, &mut Context<Editor>)| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| f(e, cx)));
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                (e.anchor.as_ref().map(|a| (a.path.block, a.at)), e.caret.path.block, e.caret.at)
            })
        };
        press(&|e, cx| e.move_to(Caret { path: TextPath::top(0), at: 6 }, false, cx));
        assert_eq!(press(&|e, cx| e.vertical(true, false, cx)), (None, 1, 2));
        assert_eq!(press(&|e, cx| e.vertical(true, false, cx)), (None, 2, 6));
        assert_eq!(press(&|e, cx| e.vertical(false, false, cx)), (None, 1, 2));
        assert_eq!(press(&|e, cx| e.vertical(false, false, cx)), (None, 0, 6));
        assert_eq!(press(&|e, cx| e.vertical(true, true, cx)), (Some((0, 6)), 1, 2));
        assert_eq!(press(&|e, cx| e.vertical(true, true, cx)), (Some((0, 6)), 2, 6));
        press(&|e, cx| e.move_to(Caret { path: TextPath::top(2), at: 6 }, false, cx));
        assert_eq!(press(&|e, cx| e.step(false, false, cx)), (None, 2, 5));
        assert_eq!(press(&|e, cx| e.vertical(false, false, cx)), (None, 1, 2));
        assert_eq!(press(&|e, cx| e.vertical(false, false, cx)), (None, 0, 5));
    }
}
