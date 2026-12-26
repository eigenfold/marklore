use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, FontWeight, MouseButton, Pixels, Point, SharedString, Size, TextRun, Window, deferred, div, px, size};
use marklore_core::i18n::t;
use crate::desktop::AssociationStatus;
use crate::floating::{FloatSpec, Side, place_floating};
use crate::icons::{self, Icon};
use crate::settings::Settings;
use crate::shell::Shell;
use crate::shell_style::elevation::{self, Elevation, z};
use crate::shell_style::{layout, radius, space, ui_font};

use super::{OpenSelect, SettingsPanelState, info_note};

fn place_select_popup(anchor: Bounds<Pixels>, option_count: usize, viewport: Size<Pixels>) -> (Point<Pixels>, Pixels) {
    let est_h = (option_count as f32 * crate::shell_style::ui_scale().select_row_est_h + 8.0).min(280.0);
    let spec = FloatSpec {
        gap: space::INSET_HAIR,
        min_width: 160.0,
        clamp_x: (true, false),
        inside: false,
        ..FloatSpec::in_window(anchor, size(anchor.size.width, px(est_h)), viewport, Side::Below)
    };
    (place_floating(spec).origin, spec.width())
}

pub(super) fn render_select_popup(sel: &OpenSelect, viewport: Size<Pixels>, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let (origin, width) = place_select_popup(sel.anchor, sel.options.len(), viewport);

    let md = crate::shell_style::ui_scale().md;
    let xs = crate::shell_style::ui_scale().xs;
    let mut list = elevation::apply_depth(
        div()
            .id("settings-select-popup")
            .debug_selector(|| "settings-select-popup".into())
            .occlude()
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .w(width)
            .max_h(px(280.0))
            .overflow_y_scroll()
            .p(px(space::S1))
            .rounded(px(radius::MD))
            .bg(p.paper)
            .font(ui_font(cx))
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("settings-select"))
                }
                #[cfg(not(feature = "shot"))]
                d
            }),
        Elevation::L2,
        crate::theme::current(),
    )
    .flex()
    .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    for (ix, opt) in sel.options.iter().enumerate() {
        if let Some(group) = &opt.group
            && sel.starts_group(ix)
        {
            list = list.child(
                div()
                    .w_full()
                    .px(px(crate::shell_style::space::S2))
                    .pt(px(if ix == 0 { crate::shell_style::space::S1 } else { crate::shell_style::space::S2 }))
                    .pb(px(crate::shell_style::space::S1))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight_strong)
                    .text_color(p.muted)
                    .child(group.clone()),
            );
        }
        let selected = !opt.disabled && ix == sel.selected_ix;
        let highlighted = !opt.disabled && ix == sel.highlighted_ix;
        let key = sel.row_key;
        let val = opt.value.clone();
        let row = div()
            .id(("select-opt", ix))
            .w_full()
            .min_h(px(crate::shell_style::ui_scale().row_h))
            .px(px(crate::shell_style::space::S2))
            .py(px(crate::shell_style::space::S1))
            .rounded(px(crate::shell_style::radius::SM))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(crate::shell_style::space::S1))
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .text_color(if opt.disabled {
                p.muted
            } else if selected {
                p.accent
            } else {
                p.ink
            })
            .when(opt.disabled, |d| d.opacity(0.65))
            .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
            .when(highlighted, |d| d.bg(p.hover))
            .when(!opt.disabled, |d| {
                d.cursor_pointer()
                    .hover(|st| st.bg(p.hover))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.clear_settings_kb_focus(window, cx);
                        shell.pick_settings_select(key, &val, window, cx);
                    }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(opt.label.clone()),
            )
            .when(selected, |d| {
                d.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.accent).flex_none())
            });
        list = list.child(row);
    }

    deferred(
        div()
            .id("settings-select-backdrop")
            .debug_selector(|| "settings-select-backdrop".into())
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|shell, _, _, cx| {
                shell.close_settings_select(cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|shell, _, _, cx| {
                shell.close_settings_select(cx);
                cx.stop_propagation();
            }))
            .child(list.track_scroll(&sel.scroll).child(crate::smooth_scroll::wheel_for_handle(
                "settings-select-smooth",
                sel.scroll.clone(),
                None,
            ))),
    )
    .with_priority(crate::shell_style::elevation::z::MODAL_SELECT)
    .into_any_element()
}

/// Info tooltip limits (DESIGN §11 "Info icons").
const INFO_TIP_MAX_W: f32 = 280.0;
const INFO_TIP_MAX_LINES: usize = 3;

/// Finds the narrowest wrap width `<= max_inner` that keeps the wrapped line
/// count at `base_lines` (when `base_lines` is in `2..=max_lines`), balancing
/// line lengths so the final line does not end with a single orphan character.
fn balanced_wrap_width(
    max_inner: f32,
    max_lines: usize,
    mut line_count_at: impl FnMut(f32) -> usize,
) -> Option<f32> {
    if max_inner <= 1.0 || max_lines <= 1 {
        return None;
    }
    let probe_max = (max_inner - 1.0).max(1.0);
    let base_lines = line_count_at(probe_max);
    if base_lines <= 1 || base_lines > max_lines {
        return None;
    }
    let mut lo = (probe_max / (base_lines as f32 + 1.0)).max(1.0);
    if line_count_at(lo) <= base_lines {
        lo = 1.0;
    }
    let mut hi = probe_max;
    for _ in 0..10 {
        let mid = (lo + hi) * 0.5;
        if line_count_at(mid) <= base_lines {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some((hi.ceil() + 2.0).min(max_inner))
}

fn info_tooltip_layout(
    note: &str,
    max_inner: f32,
    window: &mut Window,
    cx: &App,
) -> (Option<f32>, usize) {
    let sm = crate::shell_style::ui_scale().sm;
    let text = SharedString::from(note.to_owned());
    let run = [TextRun {
        len: note.len(),
        font: ui_font(cx),
        color: crate::theme::palette().ink,
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let measure = |w: f32| -> usize {
        window
            .text_system()
            .shape_text(text.clone(), px(sm.size), &run, Some(px(w.max(1.0))), None)
            .map(|lines| lines.iter().map(|l| l.wrap_boundaries.len() + 1).sum::<usize>().max(1))
            .unwrap_or(1)
    };
    let line_count = measure((max_inner - 1.0).max(1.0));
    let balanced = balanced_wrap_width(max_inner, INFO_TIP_MAX_LINES, measure);
    (balanced, line_count)
}

fn place_info_tooltip(
    anchor: Bounds<Pixels>,
    balanced_inner: Option<f32>,
    line_count: usize,
    pinned: bool,
    border_px: f32,
    viewport: Size<Pixels>,
) -> (Point<Pixels>, f32) {
    let h_chrome = 2.0 * (space::S2 + border_px);
    let v_chrome = 2.0 * (space::S1 + border_px);
    let box_w = balanced_inner.map_or(INFO_TIP_MAX_W, |w| (w + h_chrome).ceil().min(INFO_TIP_MAX_W));
    let shown = if pinned { line_count } else { line_count.min(INFO_TIP_MAX_LINES) };
    let est_h = shown as f32 * crate::shell_style::ui_scale().sm.line_height + v_chrome;
    let origin = place_floating(FloatSpec {
        inset: layout::TOOLTIP_CLAMP_MARGIN,
        inside: false,
        ..FloatSpec::in_window(anchor, size(px(box_w), px(est_h)), viewport, Side::Below)
    })
    .origin;
    (origin, box_w)
}

pub(super) fn render_info_tooltip(
    key: &'static str,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &AssociationStatus,
    viewport: Size<Pixels>,
    window: &mut Window,
    cx: &Context<Shell>,
) -> Option<AnyElement> {
    let note = info_note(key, s, assoc);
    if note.is_empty() {
        return None;
    }
    let anchor = panel.info_anchors.borrow().get(key).copied()?;
    let border_px = elevation::depth(Elevation::L1, crate::theme::current()).border_px;
    let max_inner = INFO_TIP_MAX_W - 2.0 * (space::S2 + border_px);
    let (balanced_inner, line_count) = info_tooltip_layout(&note, max_inner, window, cx);
    // On hover a longer text shows its first lines and how to see the rest;
    // opened by a click, keyboard focus or a search hit, it shows all of it.
    let pinned = panel.info_hover != Some(key);
    let more = !pinned && line_count > INFO_TIP_MAX_LINES;
    let (origin, box_w) = place_info_tooltip(anchor, balanced_inner, line_count, pinned, border_px, viewport);

    let xs = crate::shell_style::ui_scale().xs;
    // Hovered, a longer text keeps its first line (the status); clamping
    // applies to each hard line, so the rest is left out rather than cut.
    let text = if more { note.lines().next().unwrap_or_default().to_owned() } else { note.into_owned() };
    let contents = div()
        .when(!pinned, |d| d.line_clamp(INFO_TIP_MAX_LINES - usize::from(more)))
        .child(text);
    let contents = div().child(contents).when(more, |d| {
        d.child(
            div()
                .text_size(px(xs.size))
                .line_height(px(xs.line_height))
                .text_color(crate::theme::palette().muted)
                .child(t("单击图标查看全部")),
        )
    });
    Some(
        deferred(
            crate::tooltip::surface(contents.into_any_element(), cx)
                .id("settings-info-tooltip")
                .debug_selector(|| "settings-info-tooltip".into())
                .occlude()
                .absolute()
                .left(origin.x)
                .top(origin.y)
                .max_w(px(box_w)),
        )
        .with_priority(z::MODAL_SELECT)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::balanced_wrap_width;

    #[test]
    fn balanced_wrap_width_prevents_orphan_last_line() {
        let chars_per_line = |w: f32| (w / 12.0).floor().max(1.0) as usize;
        let lines_for = |total_chars: usize| move |w: f32| total_chars.div_ceil(chars_per_line(w));

        // Fits on 1 line at max width -> no narrowing needed.
        assert_eq!(balanced_wrap_width(262.0, 3, lines_for(18)), None);

        // 22 chars wrap 21+1 at 262 px; balancing narrows to ~11+11 chars.
        let w2 = balanced_wrap_width(262.0, 3, lines_for(22)).expect("2-line balance");
        assert!(w2 >= 132.0 && w2 <= 140.0, "got {w2}");
        assert_eq!(lines_for(22)(w2), 2);

        // 30 chars wrap 21+9 at 262 px? Wait: 21*2 = 42 > 30, 30 chars fit in 2 lines (21+9),
        // balanced to 15+15 (~180 px). 44 chars take 3 lines (21+21+2), balanced to ~15+15+14 (~180 px).
        let w3 = balanced_wrap_width(262.0, 3, lines_for(44)).expect("3-line balance");
        assert!(w3 >= 180.0 && w3 <= 190.0, "got {w3}");
        assert_eq!(lines_for(44)(w3), 3);

        // Exceeds max_lines -> no balancing.
        assert_eq!(balanced_wrap_width(262.0, 3, lines_for(80)), None);
    }

    #[test]
    fn characterize_settings_select_placement() {
        use gpui::{Bounds, point, px, size};
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Room below: 2 px gap below anchor, width matches 224 px trigger (min 160 px on narrow trigger).
        assert_eq!(
            super::place_select_popup(b(400.0, 200.0, 224.0, 32.0), 3, vp),
            (point(px(400.0), px(234.0)), px(224.0))
        );
        assert_eq!(
            super::place_select_popup(b(400.0, 200.0, 100.0, 32.0), 3, vp),
            (point(px(400.0), px(234.0)), px(160.0))
        );

        // No room below (3 options -> est_h = 98; 754 + 98 = 852 > 792): flips above (720 - 98 - 2 = 620).
        assert_eq!(
            super::place_select_popup(b(400.0, 720.0, 224.0, 32.0), 3, vp),
            (point(px(400.0), px(620.0)), px(224.0))
        );

        // Near left window edge: clamped to 8 px; near right window edge: keeps anchor X (no right clamp).
        assert_eq!(
            super::place_select_popup(b(2.0, 200.0, 224.0, 32.0), 3, vp),
            (point(px(8.0), px(234.0)), px(224.0))
        );
        assert_eq!(
            super::place_select_popup(b(880.0, 200.0, 224.0, 32.0), 3, vp),
            (point(px(880.0), px(234.0)), px(224.0))
        );

        // Long list (20 options -> est_h capped at 280): flips above when room above, stays below when neither fits.
        assert_eq!(
            super::place_select_popup(b(400.0, 600.0, 224.0, 32.0), 20, vp),
            (point(px(400.0), px(318.0)), px(224.0))
        );
        assert_eq!(
            super::place_select_popup(b(400.0, 240.0, 224.0, 32.0), 20, size(px(1000.0), px(500.0))),
            (point(px(400.0), px(274.0)), px(224.0))
        );
    }

    #[test]
    fn characterize_settings_info_tooltip_placement() {
        use gpui::{Bounds, point, px, size};
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Room below (2 lines, balanced 150.4 -> box_w = ceil(150.4 + 16) = 167; 8 px gap).
        assert_eq!(
            super::place_info_tooltip(b(300.0, 200.0, 24.0, 24.0), Some(150.4), 2, false, 0.0, vp),
            (point(px(300.0), px(232.0)), 167.0)
        );

        // No room below (3 lines, dark border 1 px -> v_chrome = 10, est_h = 58; 768 + 58 > 788): flips above (736 - 58 - 8 = 670).
        assert_eq!(
            super::place_info_tooltip(b(300.0, 736.0, 24.0, 24.0), None, 3, false, 1.0, vp),
            (point(px(300.0), px(670.0)), 280.0)
        );

        // Near left and right window edges (12 px margin, clamped against balanced or full 280 px box_w).
        assert_eq!(
            super::place_info_tooltip(b(4.0, 200.0, 24.0, 24.0), None, 2, false, 0.0, vp),
            (point(px(12.0), px(232.0)), 280.0)
        );
        assert_eq!(
            super::place_info_tooltip(b(900.0, 200.0, 24.0, 24.0), None, 2, false, 0.0, vp),
            (point(px(708.0), px(232.0)), 280.0)
        );
        assert_eq!(
            super::place_info_tooltip(b(900.0, 200.0, 24.0, 24.0), Some(150.0), 2, false, 0.0, vp),
            (point(px(822.0), px(232.0)), 166.0)
        );

        // Long tip text (10 lines, light border 0 -> v_chrome = 8):
        // hovered (!pinned) truncates to 3 lines (est_h = 56, fits below y=700);
        // pinned expands to all 10 lines (est_h = 168, flips above y=700 to 700 - 168 - 8 = 524);
        // in a short viewport where neither side fits, stays below.
        assert_eq!(
            super::place_info_tooltip(b(300.0, 700.0, 24.0, 24.0), None, 10, false, 0.0, vp),
            (point(px(300.0), px(732.0)), 280.0)
        );
        assert_eq!(
            super::place_info_tooltip(b(300.0, 700.0, 24.0, 24.0), None, 10, true, 0.0, vp),
            (point(px(300.0), px(524.0)), 280.0)
        );
        assert_eq!(
            super::place_info_tooltip(b(300.0, 260.0, 24.0, 24.0), None, 30, true, 0.0, size(px(1000.0), px(560.0))),
            (point(px(300.0), px(292.0)), 280.0)
        );
    }
}
