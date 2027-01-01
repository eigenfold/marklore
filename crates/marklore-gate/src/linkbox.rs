//! Floating link box (Ctrl+K or "编辑链接" / "添加链接…") matching
//! Electron's `rich-link-box` (`src/rich/links.js` & `src/rich/rich.css`):
//! prefilled address field, Enter to apply, Escape to cancel, and buttons to
//! apply, open, or remove an existing link.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, Focusable, KeyBinding, MouseButton, Pixels, Size, Window,
    actions, div, point, px, size,
};
use marklore_core::Document;
use marklore_core::edit::{Caret, TextPath};

use crate::editor::{Editor, OpenDisposition, on_open_click};
use crate::find::FindInputEvent;
use crate::floating::{AnchoredOverlay, FloatSlot, FloatSpec, Popup, Side};
use crate::shell_style::focus::{self, Kind};

actions!(
    link_box,
    [
        LinkBoxTab,
        LinkBoxShiftTab,
        LinkBoxActivate,
        LinkBoxOpenNewTab,
        LinkBoxCancel,
        LinkBoxSwallow
    ]
);

struct LinkBoxKeysBound;
impl gpui::Global for LinkBoxKeysBound {}

pub(crate) fn ensure_keys_bound(cx: &mut App) {
    if cx.has_global::<LinkBoxKeysBound>() {
        return;
    }
    cx.set_global(LinkBoxKeysBound);
    let lb = Some("LinkBox && !LinkInput");
    let lbi = Some("LinkBox > LinkInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", LinkBoxTab, lb),
        KeyBinding::new("shift-tab", LinkBoxShiftTab, lb),
        KeyBinding::new("enter", LinkBoxActivate, lb),
        KeyBinding::new("ctrl-enter", LinkBoxOpenNewTab, lb),
        KeyBinding::new("space", LinkBoxActivate, lb),
        KeyBinding::new("escape", LinkBoxCancel, lb),
        // Overrides find::bind_keys LinkInput tab/shift-tab when inside LinkBox.
        KeyBinding::new("tab", LinkBoxTab, lbi),
        KeyBinding::new("shift-tab", LinkBoxShiftTab, lbi),
    ]);
    for key in [
        "backspace",
        "delete",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
        "ctrl-z",
        "ctrl-y",
        "ctrl-shift-z",
        "ctrl-f",
        "ctrl-k",
        "ctrl-b",
        "ctrl-i",
        "ctrl-s",
    ] {
        crate::keys::bind_keys(cx, [KeyBinding::new(key, LinkBoxSwallow, lb)]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkBoxFocus {
    Input,
    Apply,
    Open,
    Remove,
}

impl LinkBoxFocus {
    #[cfg(feature = "shot")]
    fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Apply => "apply",
            Self::Open => "open",
            Self::Remove => "remove",
        }
    }
}

pub(crate) fn link_box_stops(existing: bool, has_href: bool) -> Vec<LinkBoxFocus> {
    let mut stops = vec![LinkBoxFocus::Input, LinkBoxFocus::Apply];
    if has_href {
        stops.push(LinkBoxFocus::Open);
    }
    if existing {
        stops.push(LinkBoxFocus::Remove);
    }
    stops
}

pub(crate) fn step_link_box_focus(
    stops: &[LinkBoxFocus],
    current: Option<LinkBoxFocus>,
    forward: bool,
) -> Option<LinkBoxFocus> {
    if stops.is_empty() {
        return None;
    }
    let ix = current.and_then(|c| stops.iter().position(|&s| s == c));
    let next = match ix {
        Some(i) if forward => (i + 1) % stops.len(),
        Some(i) => (i + stops.len() - 1) % stops.len(),
        None if forward => 0,
        None => stops.len() - 1,
    };
    Some(stops[next])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget {
    pub path: TextPath,
    pub range: Range<usize>,
    pub existing: bool,
    pub href: String,
    pub title: String,
}

pub struct LinkBoxState {
    pub target: LinkTarget,
    pub anchor_rect: Bounds<Pixels>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) focus: FocusHandle,
    pub(crate) focused_control: Option<LinkBoxFocus>,
    /// Measured size and kept side (`floating.rs`).
    pub(crate) slot: FloatSlot,
}

/// Resolves the link editing target for Ctrl+K:
/// - Inside an existing link (selection within one link, or caret inside a link):
///   edits that whole link (`existing: true`).
/// - Non-empty single-block selection not inside a single link: creates a new
///   link over that selection (`existing: false`).
/// - Multi-block selection or caret outside any link: `None`.
pub(crate) fn resolve_link_target_with(
    doc: &Document,
    caret: &Caret,
    sel: Option<(Caret, Caret)>,
    flat: impl FnOnce(&TextPath) -> Option<marklore_core::edit::Flat>,
) -> Option<LinkTarget> {
    if doc.is_code(&caret.path) || doc.is_frontmatter(&caret.path) {
        return None;
    }
    if let Some((s, e)) = sel {
        if s.path != e.path || s.at >= e.at {
            return None;
        }
        let flat = flat(&s.path)?;
        if let Some((r, meta)) = flat
            .link_ranges()
            .into_iter()
            .find(|(r, _)| r.start <= s.at && e.at <= r.end)
        {
            return Some(LinkTarget {
                path: s.path,
                range: r,
                existing: true,
                href: meta.dest,
                title: meta.title,
            });
        }
        return Some(LinkTarget {
            path: s.path,
            range: s.at..e.at,
            existing: false,
            href: String::new(),
            title: String::new(),
        });
    }

    let flat = flat(&caret.path)?;
    flat.link_span_at(caret.at).map(|(r, meta)| LinkTarget {
        path: caret.path.clone(),
        range: r,
        existing: true,
        href: meta.dest.clone(),
        title: meta.title.clone(),
    })
}

#[cfg(test)]
pub fn resolve_link_target(
    doc: &Document,
    caret: &Caret,
    sel: Option<(Caret, Caret)>,
) -> Option<LinkTarget> {
    resolve_link_target_with(doc, caret, sel, |p| doc.flat(p))
}

/// How the link box is placed (`floating.rs`): below the link text, else
/// above it, clear of `avoid`.
pub(crate) fn link_box_spec<'a>(
    anchor: Bounds<Pixels>,
    box_sz: Size<Pixels>,
    viewport: Bounds<Pixels>,
    avoid: &'a [Bounds<Pixels>],
) -> FloatSpec<'a> {
    FloatSpec::new(anchor, box_sz, viewport, Side::Below).avoid(avoid)
}

impl Editor {
    pub(crate) fn link_box_bounds(&self) -> Option<Bounds<Pixels>> {
        self.link_box.as_ref().and_then(|b| b.bounds.get())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn linkbox_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.link_box.is_some() && self.link_input.read(cx).is_focused(window)
    }

    pub(crate) fn open_link_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.enter_edit(crate::editor::EditGate::Format, cx) {
            return false;
        }
        if !self.editable && self.sel().is_none() {
            return false;
        }
        let Some(target) = resolve_link_target_with(&self.doc, &self.caret, self.sel(), |p| self.flat_cached(p)) else {
            return false;
        };
        self.open_link_box_for(target, window, cx)
    }

    pub(crate) fn open_link_box_for(
        &mut self,
        target: LinkTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_format() || self.marked.is_some() || self.has_l3_modal() {
            return false;
        }
        ensure_keys_bound(cx);
        self.close_ctx_menu(false, window, cx);
        self.close_breadcrumb_menu(cx);
        self.dismiss_link_preview(false, cx);
        self.dismiss_link_tooltip(false, cx);

        let anchor_rect = self
            .painted
            .get(&target.path)
            .map(|(bounds, lay)| {
                let r = lay
                    .rects(target.range.clone())
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| lay.caret_rect(target.range.start, false));
                Bounds {
                    origin: bounds.origin + r.origin,
                    size: r.size,
                }
            })
            .unwrap_or_else(|| {
                let vb = self.list.viewport_bounds();
                Bounds::new(
                    point(vb.origin.x + px(40.0), vb.origin.y + px(40.0)),
                    size(px(120.0), px(24.0)),
                )
            });

        let href = target.href.clone();
        let input = self.link_input.clone();
        input.update(cx, |inp, cx| {
            inp.set_text(&href, cx);
            inp.select_all_text(cx);
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);

        self.link_box = Some(LinkBoxState {
            target,
            anchor_rect,
            bounds: Rc::new(Cell::new(None)),
            focus: cx.focus_handle(),
            focused_control: None,
            slot: FloatSlot::default(),
        });
        self.open_link_picker(cx);
        cx.notify();
        true
    }

    pub(crate) fn close_link_box(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_link_picker(cx);
        if self.link_box.take().is_some() {
            if restore_focus {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn apply_link_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.link_input.read(cx).marked.is_some() {
            return;
        }
        let Some(state) = self.link_box.take() else {
            return;
        };
        self.close_link_picker(cx);
        let href = self.link_field_target(cx);
        if href.is_empty() {
            if state.target.existing {
                self.apply_remove_link(&state.target.path, state.target.range, cx);
            }
        } else if !(state.target.existing && href == state.target.href) {
            self.checkpoint_isolated();
            if self.doc.mutate_if(|d| {
                d.set_link(
                    &state.target.path,
                    state.target.range.start,
                    state.target.range.end,
                    &href,
                    &state.target.title,
                )
            }) {
                self.caret = Caret {
                    path: state.target.path.clone(),
                    at: state.target.range.end,
                };
                self.anchor = None;
                self.edited(state.target.path.block, cx);
            }
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn remove_link_from_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.link_box.take() else {
            return false;
        };
        self.close_link_picker(cx);
        let removed = if state.target.existing {
            self.apply_remove_link(&state.target.path, state.target.range, cx)
        } else {
            false
        };
        window.focus(&self.focus, cx);
        cx.notify();
        removed
    }

    pub(crate) fn apply_remove_link(
        &mut self,
        path: &TextPath,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_format() || self.marked.is_some() {
            return false;
        }
        let has_link = self
            .flat_cached(path)
            .is_some_and(|f| f.link_span_at(range.start).is_some());
        if !has_link {
            return false;
        }
        self.checkpoint_isolated();
        if self.doc.mutate_if(|d| d.remove_link(path, range.start, range.end)) {
            self.edited(path.block, cx);
            return true;
        }
        false
    }

    pub(crate) fn step_link_box_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.link_input.read(cx).marked.is_some() {
            return;
        }
        let Some(state) = &mut self.link_box else {
            return;
        };
        let existing = state.target.existing;
        let has_href = existing && !state.target.href.is_empty();
        let stops = link_box_stops(existing, has_href);
        let current = if self.link_input.read(cx).is_focused(window) {
            Some(LinkBoxFocus::Input)
        } else if state.focus.is_focused(window) {
            state.focused_control
        } else {
            None
        };
        let Some(next) = step_link_box_focus(&stops, current, forward) else {
            return;
        };
        match next {
            LinkBoxFocus::Input => {
                state.focused_control = None;
                let fh = self.link_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            ctrl => {
                state.focused_control = Some(ctrl);
                let fh = state.focus.clone();
                window.focus(&fh, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn activate_link_box_control(
        &mut self,
        disposition: OpenDisposition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ctrl = self.link_box.as_ref().and_then(|b| b.focused_control);
        if disposition == OpenDisposition::NewTab && ctrl != Some(LinkBoxFocus::Open) {
            return;
        }
        match ctrl {
            Some(LinkBoxFocus::Apply) => self.apply_link_box(window, cx),
            Some(LinkBoxFocus::Open) => {
                if let Some(href) = self.link_box.as_ref().map(|b| b.target.href.clone()) {
                    self.close_link_box(true, window, cx);
                    self.open_link(&href, disposition, window, cx);
                }
            }
            Some(LinkBoxFocus::Remove) => {
                self.remove_link_from_box(window, cx);
            }
            Some(LinkBoxFocus::Input) | None => {}
        }
    }

    pub(crate) fn on_link_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Submit => {
                if self.link_picker.open {
                    if let Some(ix) = self.link_picker.active {
                        self.choose_link_picker(ix, window, cx);
                        return;
                    }
                }
                if self.toolbar.is_link_form() {
                    self.submit_toolbar_form(window, cx);
                } else {
                    self.apply_link_box(window, cx);
                }
            }
            FindInputEvent::Cancel => {
                if self.link_picker.open {
                    self.close_link_picker(cx);
                } else if self.toolbar.is_link_form() {
                    self.close_editing_tools(window, cx);
                } else {
                    self.close_link_box(true, window, cx);
                }
            }
            FindInputEvent::Changed => {
                self.toolbar_form_changed(cx);
                self.refresh_link_picker(cx);
            }
            FindInputEvent::Up => self.step_link_picker(false, cx),
            FindInputEvent::Down => self.step_link_picker(true, cx),
            FindInputEvent::Tab => {
                if self.toolbar.form.is_some() {
                    self.step_toolbar_form_focus(true, window, cx);
                } else {
                    self.step_link_box_focus(true, window, cx);
                }
            }
            FindInputEvent::ShiftSubmit => {}
        }
    }

    pub(crate) fn render_link_box(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.link_box.as_ref()?;
        let p = crate::theme::palette();
        let paper = p.paper;
        let ink = p.ink;
        let hover_bg = p.hover;

        let existing = state.target.existing;
        let has_href = existing && !state.target.href.is_empty();
        let est_w = if existing {
            if has_href { 424.0 } else { 376.0 }
        } else {
            320.0
        };
        let est = size(
            px(est_w),
            px(crate::shell_style::ui_scale().row_h + 2.0 * crate::shell_style::space::S1),
        );
        let viewport = self.popup_viewport(window);
        let avoid = self.popup_avoid(Popup::LinkBox);
        let spec = link_box_spec(state.anchor_rect, est, viewport, &avoid);
        let danger = p.danger;
        let danger_soft = p.danger_soft;
        let md = crate::shell_style::ui_scale().md;
        let active_ctrl = (state.focus.is_focused(window) && focus::visible(window))
            .then_some(state.focused_control)
            .flatten();

        let btn = |id: &'static str, label: &'static str, ctrl: LinkBoxFocus| {
            div()
                .id(id)
                .relative()
                .flex_none()
                .h(px(crate::shell_style::ui_scale().row_h))
                .px(px(crate::shell_style::space::S2))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(ink)
                .hover(move |s| s.bg(hover_bg))
                .when(active_ctrl == Some(ctrl), |d| {
                    d.child(focus::ring(crate::shell_style::radius::SM, Kind::Button))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };

        let apply_btn = btn("linkbox-apply", marklore_core::i18n::t("应用"), LinkBoxFocus::Apply)
            .on_click(cx.listener(|e, _, window, cx| e.apply_link_box(window, cx)));

        let mut panel = div()
            .id("rich-link-box")
            .key_context("LinkBox")
            .track_focus(&state.focus)
            .on_action(cx.listener(|e, _: &LinkBoxTab, w, cx| {
                cx.stop_propagation();
                e.step_link_box_focus(true, w, cx);
            }))
            .on_action(cx.listener(|e, _: &LinkBoxShiftTab, w, cx| {
                cx.stop_propagation();
                e.step_link_box_focus(false, w, cx);
            }))
            .on_action(cx.listener(|e, _: &LinkBoxActivate, w, cx| {
                cx.stop_propagation();
                e.activate_link_box_control(OpenDisposition::Default, w, cx);
            }))
            .on_action(cx.listener(|e, _: &LinkBoxOpenNewTab, w, cx| {
                cx.stop_propagation();
                e.activate_link_box_control(OpenDisposition::NewTab, w, cx);
            }))
            .on_action(cx.listener(|e, _: &LinkBoxCancel, w, cx| {
                cx.stop_propagation();
                e.close_link_box(true, w, cx);
            }))
            .on_action(|_: &LinkBoxSwallow, _, cx| cx.stop_propagation())
            .on_key_down(crate::dialog::keep_commands_inside)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(crate::shell_style::space::S1))
            .p(px(crate::shell_style::space::S1))
            .bg(paper)
            .rounded(px(crate::shell_style::radius::MD))
            .font(crate::shell_style::ui_font(cx))
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .text_color(ink)
            .child(self.render_link_query_field(window, cx))
            .child(apply_btn);

        if has_href {
            let href = state.target.href.clone();
            let open_btn = btn("linkbox-open", marklore_core::i18n::t("打开"), LinkBoxFocus::Open);
            let open_btn = on_open_click(open_btn, cx.listener(move |e, ev: &gpui::ClickEvent, window, cx| {
                e.close_link_box(true, window, cx);
                e.open_link(&href, OpenDisposition::of_click(ev), window, cx);
            }));
            panel = panel.child(open_btn);
        }

        if existing {
            let remove_btn = btn("linkbox-remove", marklore_core::i18n::t("移除"), LinkBoxFocus::Remove)
                .text_color(danger)
                .hover(move |s| s.bg(danger_soft))
                .on_click(cx.listener(|e, _, window, cx| {
                    e.remove_link_from_box(window, cx);
                }));
            panel = panel.child(remove_btn);
        }

        let slot = &state.slot;
        Some(AnchoredOverlay::new(Popup::LinkBox, slot, spec).track_bounds(state.bounds.clone(), "link-box").render(panel, cx))
    }
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "open-toolbar-form" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().cloned().ok_or_else(|| "no active note".to_string())?;
                    ed.update(cx, |e, cx| e.open_toolbar_form_by_name(arg, w, cx))?;
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "toolbar-form-focus" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                    Ok(ed.read(cx).toolbar_form_focus_state(w, cx))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "linkbox-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let Some(ed) = s.editor() else {
                        return Err("no active note".into());
                    };
                    let e = ed.read(cx);
                    let Some(lb) = &e.link_box else {
                        return Ok("closed".into());
                    };
                    let focused = if e.link_input.read(cx).is_focused(w) {
                        "input"
                    } else if lb.focus.is_focused(w) {
                        lb.focused_control.map(|c| c.name()).unwrap_or("box")
                    } else {
                        "other"
                    };
                    Ok(format!(
                        "open existing={} href={:?} focus={focused}",
                        lb.target.existing, lb.target.href
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floating;

    #[test]
    fn resolve_link_target_handles_selection_and_caret() {
        let doc = Document::open("hello [link text](https://example.com \"T\") tail\n");
        let p = doc.text_paths()[0].clone();
        let f = doc.flat(&p).unwrap();
        let hello_start = 0;
        let hello_end = "hello".len();
        let link_start = f.text.find("link").unwrap();
        let link_mid = link_start + 3;
        let link_end = link_start + "link text".len();

        // Plain selection -> new link target.
        let t_new = resolve_link_target(
            &doc,
            &Caret { path: p.clone(), at: hello_end },
            Some((
                Caret { path: p.clone(), at: hello_start },
                Caret { path: p.clone(), at: hello_end },
            )),
        )
        .unwrap();
        assert!(!t_new.existing);
        assert_eq!(t_new.range, hello_start..hello_end);
        assert_eq!(t_new.href, "");

        // Caret strictly inside existing link -> edits that link.
        let t_caret = resolve_link_target(&doc, &Caret { path: p.clone(), at: link_mid }, None).unwrap();
        assert!(t_caret.existing);
        assert_eq!(t_caret.range, link_start..link_end);
        assert_eq!(t_caret.href, "https://example.com");
        assert_eq!(t_caret.title, "T");

        // Selection inside existing link -> edits the whole link.
        let t_sel_in = resolve_link_target(
            &doc,
            &Caret { path: p.clone(), at: link_mid + 2 },
            Some((
                Caret { path: p.clone(), at: link_start + 1 },
                Caret { path: p.clone(), at: link_mid + 2 },
            )),
        )
        .unwrap();
        assert!(t_sel_in.existing);
        assert_eq!(t_sel_in.range, link_start..link_end);

        // Caret at exact end edge or outside -> None.
        assert!(resolve_link_target(&doc, &Caret { path: p.clone(), at: link_end }, None).is_none());
        assert!(resolve_link_target(&doc, &Caret { path: p.clone(), at: 2 }, None).is_none());

        // Multi-block selection -> None.
        let multi_doc = Document::open("one\n\ntwo\n");
        let ps = multi_doc.text_paths();
        assert!(
            resolve_link_target(
                &multi_doc,
                &Caret { path: ps[1].clone(), at: 2 },
                Some((
                    Caret { path: ps[0].clone(), at: 0 },
                    Caret { path: ps[1].clone(), at: 2 },
                )),
            )
            .is_none()
        );
    }

    #[test]
    fn link_box_places_below_and_flips_or_clamps_near_edges() {
        let vp = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(780.0)));
        let sz = size(px(360.0), px(36.0));
        let place = |a: Bounds<Pixels>| floating::place_floating(link_box_spec(a, sz, vp, &[])).origin;
        let p = place(Bounds::new(point(px(120.0), px(200.0)), size(px(80.0), px(22.0))));
        assert_eq!(p, point(px(120.0), px(230.0)));

        // Near bottom -> flips above.
        let p_bot = place(Bounds::new(point(px(120.0), px(740.0)), size(px(80.0), px(22.0))));
        assert_eq!(p_bot, point(px(120.0), px(696.0)));

        // Near right edge -> clamps inside viewport margin.
        let p_right = place(Bounds::new(point(px(900.0), px(200.0)), size(px(80.0), px(22.0))));
        assert_eq!(p_right, point(px(1000.0 - 360.0 - 8.0), px(230.0)));
    }

    #[test]
    fn link_box_stops_and_step_cover_new_and_existing_links() {
        let new_stops = link_box_stops(false, false);
        assert_eq!(new_stops, vec![LinkBoxFocus::Input, LinkBoxFocus::Apply]);
        assert_eq!(step_link_box_focus(&new_stops, Some(LinkBoxFocus::Input), true), Some(LinkBoxFocus::Apply));
        assert_eq!(step_link_box_focus(&new_stops, Some(LinkBoxFocus::Apply), true), Some(LinkBoxFocus::Input));
        assert_eq!(step_link_box_focus(&new_stops, Some(LinkBoxFocus::Input), false), Some(LinkBoxFocus::Apply));

        let ex_stops = link_box_stops(true, true);
        assert_eq!(
            ex_stops,
            vec![LinkBoxFocus::Input, LinkBoxFocus::Apply, LinkBoxFocus::Open, LinkBoxFocus::Remove]
        );
        assert_eq!(step_link_box_focus(&ex_stops, Some(LinkBoxFocus::Apply), true), Some(LinkBoxFocus::Open));
        assert_eq!(step_link_box_focus(&ex_stops, Some(LinkBoxFocus::Remove), true), Some(LinkBoxFocus::Input));
        assert_eq!(step_link_box_focus(&ex_stops, Some(LinkBoxFocus::Input), false), Some(LinkBoxFocus::Remove));
    }
}
