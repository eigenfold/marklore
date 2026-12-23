//! Editable display formulas (`Block::MathDisplay`, `$$…$$` blocks) in the
//! gate: opening by click or Enter into Electron's `.prose pre` / `[data-params="$$"]`
//! source box with muted non-editable `$$` lines, closing via Escape / click
//! elsewhere / arrowing out / Shift+Enter, rendered closed formulas and
//! `.math-error` fallback boxes, and `$$` + Enter creation.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Entity, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, Window, canvas, div, point, px,
};
use marklore_core::edit::{Caret, Flat, TextPath};

use crate::editor::Editor;
use crate::formula::formula_element;
use crate::textblock::{TextBlock, formula};

#[derive(Default)]
pub struct MathEditState {
    pub open: Option<TextPath>,
    pub closed_sole: bool,
    pub pressed: Option<(TextPath, Point<Pixels>, bool)>,
    pub hits: Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>,
    pub(crate) atom_hits: Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>,
}

pub(crate) fn bounds_recorder<F>(f: F) -> AnyElement
where
    F: Fn(Bounds<Pixels>) + 'static,
{
    canvas(
        |_, _, _| (),
        move |bounds, _, _, _| {
            f(bounds);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

/// Visual tokens for the open display math editor box (`.prose pre` +
/// `#rich pre[data-params="$$"]`) and closed error box (`.prose .math-error`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MathEditorPalette {
    pub box_bg: Hsla,
    pub box_border: Hsla,
    pub text_ink: Hsla,
    pub delim_muted: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    pub err_ink: Hsla,
    pub err_bg: Hsla,
}

pub fn math_editor_palette_for(theme: crate::theme::Theme) -> MathEditorPalette {
    let p = crate::theme::palette_for(theme);
    MathEditorPalette {
        box_bg: p.panel,
        box_border: p.line,
        text_ink: p.reading_ink,
        delim_muted: p.muted,
        caret: p.accent,
        selection: p.selection,
        err_ink: p.danger,
        err_bg: Hsla { a: 0.06, ..p.danger },
    }
}

impl Editor {
    pub(crate) fn is_math_open(&self, path: &TextPath) -> bool {
        self.math_edit.open.as_ref() == Some(path) && self.doc.is_math_display(path)
    }

    pub(crate) fn render_math_display(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        tex: &str,
        _window: &Window,
    ) -> AnyElement {
        let s = &self.style;
        let pal = math_editor_palette_for(crate::theme::current());
        let hits = self.math_edit.hits.clone();
        let hit_path = path.clone();
        let paint_rev = self.doc_rev();

        if self.is_math_open(path) {
            let mut math_style = s.clone();
            math_style.font = s.mono.clone();
            math_style.size = s.size * 0.85;
            math_style.line_height = 1.6;
            math_style.color = pal.text_ink;
            math_style.caret = pal.caret;
            math_style.selection = pal.selection;

            let (lead, tail) = self.doc.math_display_delims(path);
            let flat = Flat::from_code(tex);
            let text = TextBlock::new(this.clone(), path.clone(), math_style.clone())
                .with_flat(flat)
                .as_code(Rc::new(Vec::new()));
            let line_h = px(f32::from(math_style.size) * math_style.line_height);
            let ed_click = this.clone();
            let click_path = path.clone();

            let mut col = div()
                .w_full()
                .relative()
                .flex()
                .flex_col()
                .rounded(px(7.0))
                .border_1()
                .border_color(pal.box_border)
                .bg(pal.box_bg)
                .p(px(18.0))
                .cursor(CursorStyle::IBeam)
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ed_click.update(cx, |e, cx| {
                        if !e.preview_hit_is_stale(paint_rev) {
                            e.click_math_padding(&click_path, ev, window, cx);
                        }
                    });
                });

            if !lead.is_empty() {
                col = col.child(
                    div()
                        .font(math_style.font.clone())
                        .text_size(math_style.size)
                        .line_height(line_h)
                        .text_color(pal.delim_muted)
                        .child(lead),
                );
            }
            col = col.child(text);
            if !tail.is_empty() {
                col = col.child(
                    div()
                        .font(math_style.font.clone())
                        .text_size(math_style.size)
                        .line_height(line_h)
                        .text_color(pal.delim_muted)
                        .child(tail),
                );
            }
            return col
                .child(bounds_recorder(move |b| {
                    hits.borrow_mut().push((hit_path.clone(), b));
                }))
                .into_any_element();
        }

        let shown_tex = self.display_preview(path).unwrap_or(tex);
        let pop_el = self.display_pop(path);
        let pop_open = pop_el.is_some();
        let pop_anchor = self.note_display_pop_size(path);
        let empty_pop = pop_open && shown_tex.trim().is_empty();
        let inner = if empty_pop {
            let p = crate::theme::palette();
            let xs = crate::shell_style::typography::CHROME_XS;
            div()
                .relative()
                .w_full()
                .h(px(crate::shell_style::layout::ROW_H))
                .rounded(px(crate::shell_style::radius::SM))
                .bg(p.panel)
                .flex()
                .justify_center()
                .items_center()
                .text_size(px(xs.size))
                .line_height(px(xs.line_height))
                .text_color(pal.delim_muted)
                .child(marklore_core::i18n::t("块级公式"))
                .when(cfg!(feature = "shot"), |d| {
                    #[cfg(feature = "shot")]
                    {
                        d.child(crate::chromefont::probe("math-empty-hint"))
                    }
                    #[cfg(not(feature = "shot"))]
                    d
                })
                .into_any_element()
        } else if shown_tex.trim().is_empty() {
            div()
                .w_full()
                .min_h(px(f32::from(s.size) * s.line_height))
                .into_any_element()
        } else if let Some(f) = formula(&self.formulas, shown_tex, true) {
            div()
                .w_full()
                .flex()
                .justify_center()
                .items_center()
                .child(formula_element(f, f32::from(s.size), true, s.color, s.cjk.clone()))
                .into_any_element()
        } else {
            crate::formula::render_math_error_block(shown_tex, &s)
        };

        let ed_down = this.clone();
        let down_path = path.clone();
        div()
            .w_full()
            .relative()
            // `--pad-math-y`: 0.125 em above and below (compact while empty popover is open).
            .py(px(if empty_pop {
                crate::shell_style::space::S1
            } else {
                f32::from(s.size) * 0.125
            }))
            .rounded(px(3.0))
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                ed_down.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.press_math_display(&down_path, ev, window, cx);
                    }
                });
            })
            .child(inner)
            .children(pop_el)
            .child(bounds_recorder(move |b| {
                if let Some(slot) = &pop_anchor {
                    slot.set(Some(Bounds { origin: point(px(0.0), px(0.0)), size: b.size }));
                }
                hits.borrow_mut().push((hit_path.clone(), b));
            }))
            .into_any_element()
    }

    fn click_math_padding(
        &mut self,
        path: &TextPath,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_cached_hit_positions();
        let Some((bounds, lay)) = self.painted.get(path) else {
            return;
        };
        if bounds.contains(&ev.position) {
            return;
        }
        let local = ev.position - bounds.origin;
        let y = local
            .y
            .max(px(0.0))
            .min((bounds.size.height - px(1.0)).max(px(0.0)));
        let at = lay.index_for(point(local.x, y));
        self.click(
            Caret {
                path: path.clone(),
                at,
            },
            ev.modifiers.shift,
            ev.click_count,
            None,
            window,
            cx,
        );
    }

    fn press_math_display(
        &mut self,
        path: &TextPath,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_link_tooltip(true, cx);
        self.clear_pointer_competing_scroll();
        if !ev.modifiers.shift && self.on_math_pop_display(path) {
            return;
        }
        window.focus(&self.focus, cx);
        let from_read = self.modes.preview_click_count(ev.button, ev.click_count) == 2
            && !ev.modifiers.shift
            && self.modes.is_read();
        if from_read {
            self.set_mode(crate::modes::Mode::Edit, window, cx);
        }
        self.marked = None;
        self.pressed = None;
        self.math_edit.pressed = None;

        if ev.modifiers.shift {
            self.shift_click_atom(path, false, cx);
            return;
        }
        if from_read && self.editable {
            if crate::settings::current().formula_edit.display_uses_popover() {
                self.open_math_display(path.clone(), None, cx);
            } else {
                self.open_math_block(path.clone(), true, cx);
            }
            return;
        }
        if self.editable {
            self.apply_node_landing_opts(path.clone(), false, cx);
        }
        self.math_edit.pressed = Some((path.clone(), ev.position, false));
    }

    pub(crate) fn drag_math_display(
        &mut self,
        path: &TextPath,
        ev: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        let Some((p, down_pos, dragged)) = self.math_edit.pressed.as_mut() else {
            return;
        };
        if p != path {
            return;
        }
        if !*dragged {
            let dx = f32::from(ev.position.x - down_pos.x).abs();
            let dy = f32::from(ev.position.y - down_pos.y).abs();
            if dx <= 4.0 && dy <= 4.0 {
                return;
            }
            let forward = ev.position.y >= down_pos.y;
            *dragged = true;
            self.dragging = true;
            self.pressed = Some(self.start_atom_drag(path, forward, false, cx));
            return;
        }
        self.drag_over_block(path, cx);
    }

    /// Opens the display formula at `path` for editing (`end`: caret at end).
    pub(crate) fn open_math_block(
        &mut self,
        path: TextPath,
        end: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editable || self.marked.is_some() || !self.doc.is_math_display(&path) {
            return false;
        }
        self.math_edit.closed_sole = false;
        let at = if end {
            self.doc.math_display_tex(&path).map_or(0, str::len)
        } else {
            0
        };
        self.move_to(Caret { path, at }, false, cx);
        true
    }

    pub(crate) fn release_atom_press(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some((path, _, false)) = self.math_edit.pressed.take() {
            self.dragging = false;
            self.autoscroll = None;
            if self.doc.is_math_display(&path) {
                if !self.editable {
                    return false;
                }
                if crate::settings::current().formula_edit.display_uses_popover() {
                    return self.open_math_display(path, None, cx);
                }
                return self.open_math_block(path, true, cx);
            }
            if self.is_diagram_atom(&path) {
                if self.diagram_should_open_viewer(&path, window) {
                    let _ = self.open_diagram_viewer(&path, window, cx);
                } else {
                    self.open_diagram_source(&path, window, cx);
                }
                return true;
            }
            if self.editable && self.doc.is_local_raw_block(&path) {
                self.open_raw_block(path, window, cx);
                return true;
            }
        }
        false
    }

    pub(crate) fn sync_open_math(&mut self) {
        let uses_pop = crate::settings::current().formula_edit.display_uses_popover();
        if let Some(open) = &self.math_edit.open {
            if uses_pop || *open != self.caret.path || !self.doc.is_math_display(open) {
                let old = self.math_edit.open.take().unwrap();
                self.remeasure_block_keeping_reading_line(old.block);
                self.active = None;
            }
        }
        if !uses_pop
            && !self.dragging
            && self.math_edit.open.is_none()
            && self.doc.is_math_display(&self.caret.path)
            && !self.math_edit.closed_sole
            && self.block_gap.is_none()
            && self.anchor.is_none()
            && !self.sel_edge().head_before
            && !self.sel_edge().head_after
        {
            let b = self.caret.path.block;
            self.math_edit.open = Some(self.caret.path.clone());
            self.remeasure_block_keeping_reading_line(b);
            self.active = None;
        }
    }

    /// An arrow key without Shift (`go`): a display formula it reaches from
    /// outside stays drawn and selected whole, as ProseMirror's
    /// `selectHorizontally` / `selectVertically` selects the node; Enter or a
    /// click opens it (Electron's `openSelected`).
    pub(crate) fn arrow(&mut self, cx: &mut Context<Self>, go: impl FnOnce(&mut Self, &mut Context<Self>)) {
        let was = self.math_edit.open.clone();
        go(self, cx);
        if self.math_edit.open.is_some() && self.math_edit.open != was {
            self.close_math_quiet();
            self.math_edit.closed_sole = true;
            cx.notify();
        }
    }

    pub(crate) fn close_math_quiet(&mut self) {
        self.math_edit.pressed = None;
        if let Some(old) = self.math_edit.open.take() {
            self.remeasure_block_keeping_reading_line(old.block);
            self.active = None;
        }
    }

    pub(crate) fn close_math_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.math_edit.open.take() else {
            return;
        };
        self.remeasure_block_keeping_reading_line(open.block);
        self.anchor = None;
        self.stored_marks = None;
        self.active = None;
        self.upstream = false;

        let len_of = |p: &TextPath| self.doc.flat(p).map_or(0, |f| f.text.len());
        let all_places: Vec<TextPath> = (0..self.doc.blocks.len())
            .flat_map(|b| self.doc.places_in(b))
            .collect();
        let next = all_places
            .iter()
            .find(|p| **p > open && !self.doc.is_math_display(p))
            .map(|p| Caret { path: p.clone(), at: 0 })
            .or_else(|| {
                all_places
                    .iter()
                    .rev()
                    .find(|p| **p < open && !self.doc.is_math_display(p))
                    .map(|p| Caret { path: p.clone(), at: len_of(p) })
            });

        match next {
            Some(c) => self.caret = c,
            None => self.math_edit.closed_sole = true,
        }
        window.focus(&self.focus, cx);
        self.request_reveal();
        cx.notify();
    }

    pub(crate) fn try_enter_display_math(&mut self, cx: &mut Context<Self>) -> bool {
        // Probe without mutating: undo snapshot must be pushed first.
        let p = &self.caret.path;
        if p.cell.is_some() || self.caret.at != 2 {
            return false;
        }
        let Some(f) = self.doc.flat(p) else {
            return false;
        };
        if !matches!(self.doc.node(p), Some(marklore_core::Block::Paragraph(_)))
            || !f.atoms.is_empty()
            || f.text != "$$"
        {
            return false;
        }
        // Snapshot before replacement so undo restores the `$$` paragraph.
        let uses_pop = crate::settings::current().formula_edit.display_uses_popover();
        let before = uses_pop.then(|| self.snapshot());
        if !uses_pop {
            self.checkpoint_isolated();
        }
        let block = self.caret.path.block;
        let Some(next) = self.doc.enter_display_math(&self.caret) else {
            return false;
        };
        self.math_edit.closed_sole = false;
        self.anchor = None;
        self.caret = next.clone();
        self.edited(block, cx);
        if uses_pop {
            self.open_math_display(next.path, before, cx);
        }
        true
    }

    pub(crate) fn exit_math_display(&mut self, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() || !self.doc.is_math_display(&self.caret.path) {
            return;
        }
        self.block_gap = None;
        self.quote_gap = None;
        self.stored_marks = None;
        self.checkpoint_isolated();
        let block = self.caret.path.block;
        if let Some(next) = self.doc.exit_math_display(&self.caret) {
            self.anchor = None;
            self.caret = next;
            self.edited(block, cx);
        }
    }

    /// Up or Down from the first or last line when a display formula is
    /// involved, matching `codeedit.rs::code_vertical`.
    pub(crate) fn math_vertical(&self, down: bool, select: bool) -> Option<Caret> {
        let here = self.caret.path.clone();
        let len_of = |p: &TextPath| self.doc.flat(p).map_or(0, |f| f.text.len());
        if self.doc.is_math_display(&here) {
            if select {
                return Some(Caret {
                    at: if down { len_of(&here) } else { 0 },
                    path: here,
                });
            }
            let Some(next) = self.place_beside(down) else {
                return Some(Caret {
                    at: if down { len_of(&here) } else { 0 },
                    path: here,
                });
            };
            if next.cell.is_some() {
                return Some(Caret {
                    at: if down { 0 } else { len_of(&next) },
                    path: next,
                });
            }
            let x = self
                .active
                .as_ref()
                .map(|(b, lay)| b.origin.x + lay.caret_rect(self.caret.at, self.upstream).origin.x);
            let at = match (x, self.painted.get(&next)) {
                (Some(x), Some((b, lay))) => {
                    let y = if down {
                        px(1.0)
                    } else {
                        (b.size.height - px(1.0)).max(px(1.0))
                    };
                    lay.index_for(point(x - b.origin.x, y))
                }
                _ if down => 0,
                _ => len_of(&next),
            };
            return Some(Caret { path: next, at });
        }

        if select {
            return None;
        }
        let next = self.place_beside(down)?;
        if !self.doc.is_math_display(&next) {
            return None;
        }
        Some(Caret { path: next, at: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn math_editor_palette_matches_electron_css_in_light_and_dark() {
        let l = math_editor_palette_for(Theme::Light);
        let d = math_editor_palette_for(Theme::Dark);
        let lp = crate::theme::palette_for(Theme::Light);
        let dp = crate::theme::palette_for(Theme::Dark);

        assert_eq!(l.box_bg, lp.panel);
        assert_eq!(l.box_border, lp.line);
        assert_eq!(l.text_ink, lp.reading_ink);
        assert_eq!(l.delim_muted, lp.muted);
        assert_eq!(l.err_ink, lp.danger);
        assert!((l.err_bg.a - 0.06).abs() < 1e-4);

        assert_eq!(d.box_bg, dp.panel);
        assert_eq!(d.box_border, dp.line);
        assert_eq!(d.text_ink, dp.reading_ink);
        assert_eq!(d.delim_muted, dp.muted);
        assert_eq!(d.err_ink, dp.danger);
        assert!((d.err_bg.a - 0.06).abs() < 1e-4);

        assert_ne!(l.box_bg, d.box_bg);
        assert_ne!(l.box_border, d.box_border);
        assert_ne!(l.text_ink, d.text_ink);
        assert_ne!(l.delim_muted, d.delim_muted);
        assert_ne!(l.err_ink, d.err_ink);
    }
}
