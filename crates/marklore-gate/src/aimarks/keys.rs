//! Keyboard focus order, stepping, and DESIGN.md focus rings for AI marks
//! panel, non-input mark card, proposals menu, reject menu, and review bar.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    App, Bounds, ClickEvent, Context, CursorStyle, Div, Hsla, KeyDownEvent, MouseButton, Pixels,
    Stateful, WeakEntity, Window, canvas, div, px,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::icons::{self, Icon};
use crate::shell::Shell;
use crate::shell_style::{focus, layout, radius, space, typography, ui_font};
use crate::theme::{self, Palette, ProposalPalette};
use crate::tooltip::Tooltip;

use super::proposals::ChangeState;
use super::review_doc::ChangeKind;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarBtnTone {
    Secondary,
    Primary,
    DangerSecondary,
    Accepted,
    Rejected,
}

pub(crate) fn with_shot_probe<E: ParentElement>(el: E, name: &'static str) -> E {
    #[cfg(feature = "shot")]
    {
        el.child(crate::chromefont::probe(name))
    }
    #[cfg(not(feature = "shot"))]
    {
        let _ = name;
        el
    }
}

pub(crate) fn bar_color_for(kind: ChangeKind, rejected: bool, pp: &ProposalPalette, p: &Palette) -> Hsla {
    if rejected {
        p.muted
    } else {
        match kind {
            ChangeKind::Add => pp.add_bar,
            ChangeKind::Del => pp.del_bar,
            ChangeKind::Mix => pp.mix_bar,
        }
    }
}

pub(crate) fn state_pill(state: ChangeState, cx: &App) -> Option<gpui::AnyElement> {
    let pp = theme::proposal_palette();
    let xs = typography::CHROME_XS;
    let (label, bg, ink) = match state {
        ChangeState::Pending => return None,
        ChangeState::Accepted => (marklore_core::i18n::t("已接受"), pp.add_bg, pp.add_ink),
        ChangeState::Rejected => (marklore_core::i18n::t("已拒绝"), pp.dropped_bg, pp.dropped_ink),
    };
    Some(
        div()
            .flex_none()
            .px(px(space::S2))
            .py(px(space::INSET_HAIR))
            .rounded(px(radius::PILL))
            .bg(bg)
            .font(ui_font(cx))
            .text_color(ink)
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .child(label)
            .into_any_element(),
    )
}

pub(crate) fn note_pill(note: &str, cx: &App) -> gpui::AnyElement {
    let p = theme::palette();
    let xs = typography::CHROME_XS;
    div()
        .flex_none()
        .px(px(space::S2))
        .py(px(space::INSET_HAIR))
        .rounded(px(radius::PILL))
        .bg(p.panel)
        .font(ui_font(cx))
        .text_color(p.muted)
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .child(note.to_owned())
        .into_any_element()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PanelFocus {
    Close,
    RunStop,
    RunDismiss,
    Mark(String),
    RemoveMark(String),
    CopyAsk,
    StartRun,
}

impl PanelFocus {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Close => "close".into(),
            Self::RunStop => "run-stop".into(),
            Self::RunDismiss => "run-dismiss".into(),
            Self::Mark(id) => format!("mark:{id}"),
            Self::RemoveMark(id) => format!("remove:{id}"),
            Self::CopyAsk => "copy-ask".into(),
            Self::StartRun => "start-run".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CardFocus {
    FollowUp,
    Remove,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ReviewFocus {
    PrevProposal,
    NextProposal,
    ExitReview,
    LookRendered,
    LookSource,
    ScopeFull,
    ScopeChanges,
    PrevChange,
    NextChange,
    AcceptOne,
    RejectOne,
    RejectOneMore,
    AcceptAll,
    RejectAll,
    RejectAllMore,
}

impl ReviewFocus {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PrevProposal => "prev-proposal",
            Self::NextProposal => "next-proposal",
            Self::ExitReview => "exit-review",
            Self::LookRendered => "look-rendered",
            Self::LookSource => "look-source",
            Self::ScopeFull => "scope-full",
            Self::ScopeChanges => "scope-changes",
            Self::PrevChange => "prev-change",
            Self::NextChange => "next-change",
            Self::AcceptOne => "accept-one",
            Self::RejectOne => "reject-one",
            Self::RejectOneMore => "reject-one-more",
            Self::AcceptAll => "accept-all",
            Self::RejectAll => "reject-all",
            Self::RejectAllMore => "reject-all-more",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewScrollDir {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// A keyboard-selected row: the shared `focus::ring` row box.
pub(crate) fn row_focus_ring_el() -> Div {
    focus::ring(radius::SM, focus::Kind::Row)
}

/// A keyboard-focused button: the shared `focus::ring` outset ring.
pub(crate) fn apply_outer_focus<E: Styled + ParentElement>(el: E, focused: bool) -> E {
    if focused {
        el.relative().child(focus::ring(radius::SM, focus::Kind::Button))
    } else {
        el
    }
}

pub(crate) fn key_shell(
    shell: &WeakEntity<Shell>,
    f: impl Fn(&mut Shell, &KeyDownEvent, &mut Window, &mut Context<Shell>) + 'static,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let shell = shell.clone();
    move |ev, window, cx| {
        let _ = shell.update(cx, |s, cx| f(s, ev, window, cx));
    }
}

pub(crate) fn click_shell(
    shell: &WeakEntity<Shell>,
    f: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let shell = shell.clone();
    move |_, window, cx| {
        let _ = shell.update(cx, |s, cx| f(s, window, cx));
    }
}

pub(crate) fn action_shell<A>(
    shell: &WeakEntity<Shell>,
    f: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let shell = shell.clone();
    move |_, window, cx| {
        let _ = shell.update(cx, |s, cx| f(s, window, cx));
    }
}

pub(crate) fn measure(cell: Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(|_, _, _| (), move |bounds, _, _, _| cell.set(Some(bounds)))
        .absolute()
        .inset_0()
}

pub(crate) fn bar_btn_styled(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    tone: BarBtnTone,
    height: f32,
    disabled: bool,
    focused: bool,
) -> Stateful<Div> {
    let p = theme::palette();
    let pp = theme::proposal_palette();
    let md = typography::CHROME_MD;
    let (bg, border, fg, hover_bg, active_bg) = match tone {
        BarBtnTone::Primary => (p.accent, p.accent, p.paper, p.accent_hover, p.accent_hover),
        BarBtnTone::Secondary => (p.paper, p.line, p.ink, p.hover, p.pressed),
        BarBtnTone::DangerSecondary => (p.paper, p.line, p.danger, p.danger_soft, p.danger_soft),
        BarBtnTone::Accepted => (pp.add_bg, pp.add_bar, pp.add_ink, pp.add_bg, p.pressed),
        BarBtnTone::Rejected => (pp.del_bg, pp.del_bar, pp.del_ink, pp.del_bg, p.pressed),
    };
    let b = div()
        .id(id)
        .flex_none()
        .h(px(height))
        .px(px(space::S3))
        .rounded(px(radius::SM))
        .border_1()
        .bg(bg)
        .border_color(border)
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(md.size))
        .line_height(px(md.line_height))
        .child(label.into());
    let b = if disabled {
        b.opacity(0.45).cursor(CursorStyle::Arrow)
    } else {
        b.cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
    };
    apply_outer_focus(b, focused)
}

pub(crate) fn bar_btn(
    id: &'static str,
    label: &'static str,
    primary: bool,
    pressed: bool,
    disabled: bool,
    focused: bool,
) -> Stateful<Div> {
    let tone = if primary {
        BarBtnTone::Primary
    } else if pressed {
        BarBtnTone::Accepted
    } else {
        BarBtnTone::Secondary
    };
    bar_btn_styled(id, label, tone, layout::ROW_H, disabled, focused)
}

pub(crate) fn seg_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    disabled: bool,
    focused: bool,
) -> Stateful<Div> {
    let p = theme::palette();
    let sm = typography::CHROME_SM;
    let mut b = div()
        .id(id)
        .flex_none()
        .h(px(layout::ROW_H - space::S1))
        .px(px(space::S2))
        .rounded(px(radius::SM))
        .border_1()
        .flex()
        .items_center()
        .text_size(px(sm.size))
        .line_height(px(sm.line_height))
        .child(label);
    if active {
        b = b.bg(p.tab_active).border_color(p.line).text_color(p.ink);
    } else {
        b = b.border_color(gpui::transparent_black()).text_color(p.muted);
    }
    let b = if disabled {
        b.opacity(0.45).cursor(CursorStyle::Arrow)
    } else {
        b.cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!active, |d| d.hover(|s| s.text_color(p.ink)).active(|s| s.bg(p.pressed)))
    };
    apply_outer_focus(b, focused)
}

pub(crate) fn bar_icon_btn(
    id: &'static str,
    name: Icon,
    title: &'static str,
    disabled: bool,
    focused: bool,
) -> Stateful<Div> {
    let p = theme::palette();
    let b = icons::compact_icon_box(id, name, p.muted)
        .tooltip(Tooltip::text(title));
    let b = if disabled {
        b.opacity(0.45).cursor(CursorStyle::Arrow)
    } else {
        b.cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .active(|s| s.bg(p.pressed))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    };
    apply_outer_focus(b, focused)
}

pub(crate) fn more_btn(
    id: &'static str,
    title: &'static str,
    disabled: bool,
    focused: bool,
) -> Stateful<Div> {
    bar_icon_btn(id, Icon::ChevronDown, title, disabled, focused)
}

pub(crate) fn step_wrap<T: PartialEq + Clone>(
    order: &[T],
    current: Option<&T>,
    backward: bool,
) -> Option<T> {
    let cur = current.and_then(|c| order.iter().position(|x| x == c));
    step_list_cursor(cur, ListStep::By(if backward { -1 } else { 1 }), order.len(), |_| true, ListEdge::Wrap)
        .map(|ix| order[ix].clone())
}

pub(crate) fn reconcile_focus<T: PartialEq + Clone>(
    order: &[T],
    current: Option<&T>,
    fallback_first: bool,
) -> Option<T> {
    if let Some(cur) = current
        && order.contains(cur)
    {
        return Some(cur.clone());
    }
    if fallback_first {
        order.first().cloned()
    } else {
        None
    }
}

pub(crate) fn step_index(len: usize, cur: usize, delta: isize, wrap: bool) -> usize {
    let edge = if wrap { ListEdge::Wrap } else { ListEdge::Clamp };
    step_list_cursor(Some(cur), ListStep::By(delta), len, |_| true, edge).unwrap_or(0)
}

pub(crate) fn panel_focus_order(
    has_running_run: bool,
    has_finished_run: bool,
    run_busy: bool,
    mark_ids: &[String],
    waiting_count: usize,
) -> Vec<PanelFocus> {
    let mut order = vec![PanelFocus::Close];
    if has_running_run && !run_busy {
        order.push(PanelFocus::RunStop);
    } else if has_finished_run && !run_busy {
        order.push(PanelFocus::RunDismiss);
    }
    for id in mark_ids {
        order.push(PanelFocus::Mark(id.clone()));
        order.push(PanelFocus::RemoveMark(id.clone()));
    }
    if waiting_count > 0 {
        order.push(PanelFocus::CopyAsk);
        let start_disabled = run_busy || has_running_run;
        if !start_disabled {
            order.push(PanelFocus::StartRun);
        }
    }
    order
}

/// Navigates the mark list by `delta` (wrapping on ±1, clamping on page jumps)
/// or jumps directly to the first (`edge == Some(false)`) / last (`Some(true)`).
pub(crate) fn step_panel_marks(
    current: Option<&PanelFocus>,
    mark_ids: &[String],
    delta: isize,
    jump_edge: Option<bool>,
) -> Option<PanelFocus> {
    let cur_ix = match current {
        Some(PanelFocus::Mark(id)) | Some(PanelFocus::RemoveMark(id)) => {
            mark_ids.iter().position(|x| x == id)
        }
        _ => None,
    };
    let step = jump_edge.map_or(ListStep::By(delta), ListStep::Edge);
    let edge = if delta.abs() == 1 { ListEdge::Wrap } else { ListEdge::Clamp };
    step_list_cursor(cur_ix, step, mark_ids.len(), |_| true, edge)
        .map(|ix| PanelFocus::Mark(mark_ids[ix].clone()))
}

pub(crate) fn card_focus_order(replied: bool) -> Vec<CardFocus> {
    if replied {
        vec![CardFocus::FollowUp, CardFocus::Remove, CardFocus::Close]
    } else {
        vec![CardFocus::Remove, CardFocus::Close]
    }
}

pub(crate) fn review_focus_order(
    multi_proposals: bool,
    is_note: bool,
    change_count: usize,
    busy: bool,
) -> Vec<ReviewFocus> {
    let mut order = Vec::with_capacity(15);
    if multi_proposals {
        order.push(ReviewFocus::PrevProposal);
        order.push(ReviewFocus::NextProposal);
    }
    order.push(ReviewFocus::ExitReview);
    order.push(ReviewFocus::LookRendered);
    order.push(ReviewFocus::LookSource);
    if !is_note {
        order.push(ReviewFocus::ScopeFull);
        order.push(ReviewFocus::ScopeChanges);
        if change_count >= 2 {
            order.push(ReviewFocus::PrevChange);
            order.push(ReviewFocus::NextChange);
        }
        if !busy {
            order.push(ReviewFocus::AcceptOne);
            order.push(ReviewFocus::RejectOne);
            order.push(ReviewFocus::RejectOneMore);
        }
    }
    if !busy {
        order.push(ReviewFocus::AcceptAll);
        order.push(ReviewFocus::RejectAll);
        order.push(ReviewFocus::RejectAllMore);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_arrows_and_tab_visit_marks_and_actions_in_visual_order() {
        let marks = vec!["m1".to_string(), "m2".to_string(), "m3".to_string()];
        let order = panel_focus_order(false, true, false, &marks, 2);
        assert_eq!(
            order,
            vec![
                PanelFocus::Close,
                PanelFocus::RunDismiss,
                PanelFocus::Mark("m1".into()),
                PanelFocus::RemoveMark("m1".into()),
                PanelFocus::Mark("m2".into()),
                PanelFocus::RemoveMark("m2".into()),
                PanelFocus::Mark("m3".into()),
                PanelFocus::RemoveMark("m3".into()),
                PanelFocus::CopyAsk,
                PanelFocus::StartRun,
            ]
        );

        // Down/Up wraps through marks; Home/End jump to ends; PageDown clamps.
        let mut cur = Some(PanelFocus::Mark("m1".into()));
        cur = step_panel_marks(cur.as_ref(), &marks, 1, None);
        assert_eq!(cur, Some(PanelFocus::Mark("m2".into())));
        cur = step_panel_marks(cur.as_ref(), &marks, -1, None);
        assert_eq!(cur, Some(PanelFocus::Mark("m1".into())));
        cur = step_panel_marks(cur.as_ref(), &marks, -1, None);
        assert_eq!(cur, Some(PanelFocus::Mark("m3".into())));
        assert_eq!(
            step_panel_marks(cur.as_ref(), &marks, 0, Some(false)),
            Some(PanelFocus::Mark("m1".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("m1".into())), &marks, 5, None),
            Some(PanelFocus::Mark("m3".into()))
        );

        // Running run disables StartRun, keeps RunStop.
        let running = panel_focus_order(true, false, false, &marks, 2);
        assert!(running.contains(&PanelFocus::RunStop));
        assert!(!running.contains(&PanelFocus::StartRun));

        // Removing the focused mark reconciles safely.
        let after_remove = panel_focus_order(false, false, false, &["m2".into()], 1);
        assert_eq!(
            reconcile_focus(&after_remove, Some(&PanelFocus::Mark("m1".into())), true),
            Some(PanelFocus::Close)
        );
    }

    #[test]
    fn review_tab_order_skips_disabled_controls_and_wraps() {
        let edit_order = review_focus_order(true, false, 3, false);
        assert_eq!(
            edit_order,
            vec![
                ReviewFocus::PrevProposal,
                ReviewFocus::NextProposal,
                ReviewFocus::ExitReview,
                ReviewFocus::LookRendered,
                ReviewFocus::LookSource,
                ReviewFocus::ScopeFull,
                ReviewFocus::ScopeChanges,
                ReviewFocus::PrevChange,
                ReviewFocus::NextChange,
                ReviewFocus::AcceptOne,
                ReviewFocus::RejectOne,
                ReviewFocus::RejectOneMore,
                ReviewFocus::AcceptAll,
                ReviewFocus::RejectAll,
                ReviewFocus::RejectAllMore,
            ]
        );
        assert_eq!(step_wrap(&edit_order, None, false), Some(ReviewFocus::PrevProposal));
        assert_eq!(
            step_wrap(&edit_order, Some(&ReviewFocus::RejectAllMore), false),
            Some(ReviewFocus::PrevProposal)
        );
        assert_eq!(
            step_wrap(&edit_order, Some(&ReviewFocus::PrevProposal), true),
            Some(ReviewFocus::RejectAllMore)
        );

        // Note proposal disables Scope*, Prev/NextChange, and *One actions.
        let note_order = review_focus_order(false, true, 1, false);
        assert_eq!(
            note_order,
            vec![
                ReviewFocus::ExitReview,
                ReviewFocus::LookRendered,
                ReviewFocus::LookSource,
                ReviewFocus::AcceptAll,
                ReviewFocus::RejectAll,
                ReviewFocus::RejectAllMore,
            ]
        );
    }

    #[test]
    fn characterize_aimarks_step_wrap_index_and_panel_marks() {
        // step_wrap: empty, single, absent, and missing current stop.
        let empty: [CardFocus; 0] = [];
        assert_eq!(step_wrap(&empty, None, false), None);
        assert_eq!(step_wrap(&empty, Some(&CardFocus::Close), true), None);

        let single = [CardFocus::Close];
        assert_eq!(step_wrap(&single, None, false), Some(CardFocus::Close));
        assert_eq!(step_wrap(&single, None, true), Some(CardFocus::Close));
        assert_eq!(step_wrap(&single, Some(&CardFocus::Close), false), Some(CardFocus::Close));
        assert_eq!(step_wrap(&single, Some(&CardFocus::Close), true), Some(CardFocus::Close));
        assert_eq!(step_wrap(&single, Some(&CardFocus::FollowUp), false), Some(CardFocus::Close));

        let pair = [CardFocus::Remove, CardFocus::Close];
        assert_eq!(step_wrap(&pair, None, true), Some(CardFocus::Close));
        assert_eq!(step_wrap(&pair, Some(&CardFocus::FollowUp), false), Some(CardFocus::Remove));
        assert_eq!(step_wrap(&pair, Some(&CardFocus::FollowUp), true), Some(CardFocus::Close));

        // step_index: empty, single, wrap vs clamp at both ends.
        assert_eq!(step_index(0, 0, 1, true), 0);
        assert_eq!(step_index(0, 0, -1, false), 0);
        assert_eq!(step_index(1, 0, 1, true), 0);
        assert_eq!(step_index(1, 0, -1, true), 0);
        assert_eq!(step_index(1, 0, 1, false), 0);
        assert_eq!(step_index(1, 0, -1, false), 0);
        assert_eq!(step_index(3, 0, -1, true), 2);
        assert_eq!(step_index(3, 2, 1, true), 0);
        assert_eq!(step_index(3, 0, -1, false), 0);
        assert_eq!(step_index(3, 2, 1, false), 2);
        assert_eq!(step_index(3, 2, -5, false), 0);

        // step_panel_marks: empty, single, absent/non-mark focus, RemoveMark sibling, edges, clamp.
        let no_marks: [String; 0] = [];
        assert_eq!(step_panel_marks(None, &no_marks, 1, None), None);
        assert_eq!(step_panel_marks(None, &no_marks, 0, Some(true)), None);

        let one = ["m1".to_string()];
        assert_eq!(step_panel_marks(None, &one, 1, None), Some(PanelFocus::Mark("m1".into())));
        assert_eq!(step_panel_marks(None, &one, -1, None), Some(PanelFocus::Mark("m1".into())));
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("m1".into())), &one, 1, None),
            Some(PanelFocus::Mark("m1".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("m1".into())), &one, -1, None),
            Some(PanelFocus::Mark("m1".into()))
        );

        let marks = ["m1".to_string(), "m2".to_string(), "m3".to_string()];
        assert_eq!(step_panel_marks(None, &marks, 1, None), Some(PanelFocus::Mark("m1".into())));
        assert_eq!(step_panel_marks(None, &marks, -1, None), Some(PanelFocus::Mark("m3".into())));
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Close), &marks, -1, None),
            Some(PanelFocus::Mark("m3".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("gone".into())), &marks, 1, None),
            Some(PanelFocus::Mark("m1".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::RemoveMark("m2".into())), &marks, 1, None),
            Some(PanelFocus::Mark("m3".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("m3".into())), &marks, 1, None),
            Some(PanelFocus::Mark("m1".into()))
        );
        assert_eq!(
            step_panel_marks(Some(&PanelFocus::Mark("m2".into())), &marks, -5, None),
            Some(PanelFocus::Mark("m1".into()))
        );
        assert_eq!(
            step_panel_marks(None, &marks, 0, Some(true)),
            Some(PanelFocus::Mark("m3".into()))
        );
    }
}
