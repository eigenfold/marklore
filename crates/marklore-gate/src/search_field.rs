//! Shared search, filter, and suggestion query field chrome, events, and
//! result-list cursor hand-off built on [`FindInput`] and [`step_list_cursor`].

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, Focusable, MouseButton, SharedString, Stateful, Window,
    div, px,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::icons::{self, Icon};
use crate::shell_style::{focus, radius, search as css, space};

use super::{FindInput, FindInputEvent};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SearchEvent {
    Query(String),
    Cleared,
    Submit(String),
    Cancel,
    StepList(bool),
    Tab,
}

impl FindInput {
    pub(crate) fn new_search(
        id: impl Into<SharedString>,
        key_ctx: &'static str,
        placeholder: impl Into<SharedString>,
        clear_on_escape: bool,
        on_search: impl Fn(SearchEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let on_event = Rc::new(move |ev, window: &mut Window, cx: &mut App| {
            let committed = |cx: &App| {
                weak.upgrade().and_then(|e| {
                    let f = e.read(cx);
                    f.marked.is_none().then(|| f.committed_text().into_owned())
                })
            };
            match ev {
                FindInputEvent::Changed => {
                    if let Some(q) = committed(cx) {
                        on_search(SearchEvent::Query(q), window, cx);
                    }
                }
                FindInputEvent::Submit => {
                    if let Some(q) = committed(cx) {
                        on_search(SearchEvent::Submit(q), window, cx);
                    }
                }
                FindInputEvent::Cancel => {
                    if clear_on_escape
                        && let Some(e) = weak.upgrade()
                        && !e.read(cx).committed_text().is_empty()
                    {
                        e.update(cx, |f, cx| f.set_text("", cx));
                        on_search(SearchEvent::Cleared, window, cx);
                    } else {
                        on_search(SearchEvent::Cancel, window, cx);
                    }
                }
                FindInputEvent::Up | FindInputEvent::Down => {
                    on_search(SearchEvent::StepList(ev == FindInputEvent::Down), window, cx);
                }
                FindInputEvent::Tab => on_search(SearchEvent::Tab, window, cx),
                FindInputEvent::ShiftSubmit => {}
            }
        });
        Self::new_inner(id.into(), key_ctx, placeholder.into(), false, None, Some(on_event), cx)
    }
}

pub(crate) fn clear_and_focus(input: &Entity<FindInput>, window: &mut Window, cx: &mut App) -> bool {
    let had_text = !input.read(cx).committed_text().is_empty() || !input.read(cx).text.is_empty();
    if had_text {
        input.update(cx, |f, cx| f.set_text("", cx));
    }
    window.focus(&input.read(cx).focus_handle(cx), cx);
    had_text
}

/// Steps a focus-owning result list (`None` = search field focused): `Down`
/// enters row 0, `Down` clamps at the end, and `Up` from row 0 returns `None`.
pub(crate) fn step_results_or_field(current: Option<usize>, down: bool, len: usize) -> Option<usize> {
    let first = step_list_cursor(None, ListStep::Edge(false), len, |_| true, ListEdge::Clamp)?;
    let Some(cur) = current else { return Some(first) };
    if !down && cur <= first {
        return None;
    }
    step_list_cursor(Some(cur), ListStep::By(if down { 1 } else { -1 }), len, |_| true, ListEdge::Clamp)
}

#[derive(Clone, Copy)]
enum Tone {
    Recessed { hover_border: bool },
    FloatingBar,
    CodeToolbar,
}

type ClearSpec = (ElementId, bool, Box<dyn Fn(&mut Window, &mut App)>);

pub(crate) struct SearchField {
    id: ElementId,
    input: Entity<FindInput>,
    focused: bool,
    height: Option<f32>,
    tone: Tone,
    clear: Option<ClearSpec>,
}

impl SearchField {
    pub(crate) fn new(id: impl Into<ElementId>, input: Entity<FindInput>, focused: bool) -> Self {
        Self { id: id.into(), input, focused, height: Some(crate::shell_style::ui_scale().row_h), tone: Tone::Recessed { hover_border: false }, clear: None }
    }

    pub(crate) fn new_with_ui(id: impl Into<ElementId>, input: Entity<FindInput>, focused: bool, ui: crate::shell_style::UiScale) -> Self {
        Self { id: id.into(), input, focused, height: Some(ui.row_h), tone: Tone::Recessed { hover_border: false }, clear: None }
    }

    pub(crate) fn control_height(mut self) -> Self { self.height = Some(crate::shell_style::ui_scale().control_h); self }
    pub(crate) fn hover_border(mut self) -> Self { self.tone = Tone::Recessed { hover_border: true }; self }
    pub(crate) fn floating_bar(mut self) -> Self { self.tone = Tone::FloatingBar; self }
    pub(crate) fn code_toolbar(mut self) -> Self { self.tone = Tone::CodeToolbar; self.height = None; self }

    pub(crate) fn clear_button(
        mut self,
        id: impl Into<ElementId>,
        focused: bool,
        on_clear: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.clear = Some((id.into(), focused, Box::new(on_clear)));
        self
    }

    pub(crate) fn render(self, cx: &App) -> Stateful<Div> {
        let p = crate::theme::palette();
        let (bg, border, hover_muted) = match self.tone {
            Tone::Recessed { hover_border } => (p.bg, if self.focused { p.accent } else { p.line }, hover_border && !self.focused),
            Tone::FloatingBar => (p.bg, if self.focused { p.accent } else { gpui::transparent_black() }, false),
            Tone::CodeToolbar => (p.code_toolbar_field_bg, p.code_toolbar_field_border, false),
        };
        let show_clear = self.clear.is_some() && !self.input.read(cx).committed_text().is_empty();
        let mut el = div()
            .id(self.id)
            .relative()
            .rounded(px(radius::SM))
            .border_1()
            .border_color(border)
            .when(hover_muted, |d| d.hover(move |st| st.border_color(p.muted)))
            .bg(bg)
            .flex()
            .items_center();
        if let Some(h) = self.height {
            el = el.h(px(h));
        }
        el = match (self.tone, self.clear.is_some()) {
            (Tone::CodeToolbar, _) => el.px(px(space::S1)).py(px(1.0)),
            (_, true) => el.pl(px(css::BOX_PAD_LEFT)).pr(px(css::BOX_PAD_RIGHT)).gap(px(css::BOX_GAP)),
            (_, false) => el.px(px(css::BOX_PAD_LEFT)),
        };
        el = el.child(self.input.clone());
        if let Some((clear_id, clear_focused, on_clear)) = self.clear.filter(|_| show_clear) {
            let inp = self.input;
            el = el.child(
                icons::compact_icon_box(clear_id, Icon::Close, p.muted)
                    .relative()
                    .cursor_pointer()
                    .hover(move |st| st.bg(p.hover))
                    .active(move |st| st.bg(p.pressed))
                    .when(clear_focused, |d| d.child(focus::ring(radius::SM, focus::Kind::Button)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        clear_and_focus(&inp, window, cx);
                        on_clear(window, cx);
                    }),
            );
        }
        el
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_list_handoff_enters_clamps_and_returns_to_field() {
        assert_eq!(step_results_or_field(None, true, 0), None);
        assert_eq!(step_results_or_field(None, true, 3), Some(0));
        assert_eq!(step_results_or_field(Some(0), true, 3), Some(1));
        assert_eq!(step_results_or_field(Some(2), true, 3), Some(2));
        assert_eq!(step_results_or_field(Some(2), false, 3), Some(1));
        assert_eq!(step_results_or_field(Some(0), false, 3), None);
    }
}
