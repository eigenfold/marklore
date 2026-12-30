//! Custom Windows title-bar controls, drag-region tracking, and hit-test
//! classification matching Electron's frameless Windows chrome (`desktop/main.mjs`,
//! `src/app.js`, `src/layout.css`).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, KeyBinding, MouseButton, Pixels, Point, Window,
    WindowControlArea, actions, canvas, div, px,
};
use marklore_core::i18n::t;

use crate::icons::Icon;
use crate::shell::Shell;
use crate::shell_style::winchrome as css;

actions!(window_chrome, [ToggleFullScreen]);

pub fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [KeyBinding::new("f11", ToggleFullScreen, None)]);
}

/// Formats the taskbar / window title to match Electron (`src/app.js`).
pub fn window_title(active_name: Option<&str>, dirty: bool) -> String {
    match active_name.filter(|name| !name.is_empty()) {
        Some(name) if dirty => format!("● {name} — Marklore"),
        Some(name) => format!("{name} — Marklore"),
        None => "Marklore".to_string(),
    }
}

/// Electron hides the system title bar and draws its own controls on Windows.
pub const fn own_window_controls() -> bool {
    cfg!(target_os = "windows")
}

/// Both Windows (custom controls) and macOS (native traffic lights inside a
/// full-bleed unified bar) use `TitlebarOptions::appears_transparent`.
pub const fn transparent_titlebar() -> bool {
    cfg!(any(target_os = "windows", target_os = "macos"))
}

pub fn traffic_light_position() -> Option<Point<Pixels>> {
    #[cfg(target_os = "macos")]
    {
        Some(gpui::point(px(css::MACOS_TRAFFIC_LIGHT_X), px(css::MACOS_TRAFFIC_LIGHT_Y)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub const fn topbar_left_inset_for(is_macos: bool, fullscreen: bool) -> f32 {
    if is_macos && !fullscreen {
        css::MACOS_TRAFFIC_LIGHT_INSET
    } else {
        0.0
    }
}

pub const fn topbar_left_inset(fullscreen: bool) -> f32 {
    topbar_left_inset_for(cfg!(target_os = "macos"), fullscreen)
}

/// Logical hit-test classification for a point in the window.
#[cfg(any(feature = "shot", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitZone {
    TopResize,
    Caption,
    FullScreenButton,
    MinButton,
    MaxButton,
    CloseButton,
    Client,
}

#[cfg(any(feature = "shot", test))]
impl HitZone {
    #[cfg(feature = "shot")]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopResize => "top-resize",
            Self::Caption => "caption",
            Self::FullScreenButton => "fullscreen-button",
            Self::MinButton => "min-button",
            Self::MaxButton => "max-button",
            Self::CloseButton => "close-button",
            Self::Client => "client",
        }
    }

    /// Corresponding Windows `WM_NCHITTEST` return value (`gpui-fast-windows/src/events.rs`).
    pub const fn wm_nchittest(self, fullscreen: bool) -> &'static str {
        if fullscreen {
            return "HTCLIENT";
        }
        match self {
            Self::TopResize => "HTTOP",
            Self::Caption => "HTCAPTION",
            Self::FullScreenButton | Self::Client => "HTCLIENT",
            Self::MinButton => "HTMINBUTTON",
            Self::MaxButton => "HTMAXBUTTON",
            Self::CloseButton => "HTCLOSE",
        }
    }
}

/// Painted bounds (in logical window coordinates) of the top-bar regions.
#[derive(Clone, Debug, Default)]
pub struct ChromeHitBounds {
    pub topbar: Option<Bounds<Pixels>>,
    pub drag_space: Option<Bounds<Pixels>>,
    pub tabs_strip: Option<Bounds<Pixels>>,
    pub mode_switch: Option<Bounds<Pixels>>,
    pub fullscreen_btn: Option<Bounds<Pixels>>,
    pub min_btn: Option<Bounds<Pixels>>,
    pub max_btn: Option<Bounds<Pixels>>,
    pub close_btn: Option<Bounds<Pixels>>,
}

#[derive(Clone, Default)]
pub struct WinChromeState {
    pub bounds: Rc<RefCell<ChromeHitBounds>>,
    pub last_title: String,
    #[cfg(feature = "shot")]
    pub scripted_fullscreen: Option<bool>,
}

impl WinChromeState {
    pub fn reset_frame(&self) {
        *self.bounds.borrow_mut() = ChromeHitBounds::default();
    }
}

#[cfg(any(feature = "shot", test))]
fn contains(bounds: Option<Bounds<Pixels>>, pt: Point<Pixels>) -> bool {
    bounds.is_some_and(|b| b.contains(&pt))
}

/// Pure hit-test mirroring `gpui-fast-windows` `handle_hit_test_msg` + GPUI
/// `window_control_hitboxes` + top resize frame.
#[cfg(any(feature = "shot", test))]
pub fn hit_test_point(
    b: &ChromeHitBounds,
    pt: Point<Pixels>,
    fullscreen: bool,
    maximized: bool,
    modal_open: bool,
    top_resize_px: f32,
) -> HitZone {
    if modal_open {
        return HitZone::Client;
    }
    if fullscreen {
        if contains(b.fullscreen_btn, pt) {
            return HitZone::FullScreenButton;
        }
        if contains(b.close_btn, pt) {
            return HitZone::CloseButton;
        }
        return HitZone::Client;
    }
    if !maximized && top_resize_px > 0.0 && f32::from(pt.y) >= 0.0 && f32::from(pt.y) <= top_resize_px
    {
        return HitZone::TopResize;
    }
    if contains(b.min_btn, pt) {
        return HitZone::MinButton;
    }
    if contains(b.max_btn, pt) {
        return HitZone::MaxButton;
    }
    if contains(b.close_btn, pt) {
        return HitZone::CloseButton;
    }
    if contains(b.fullscreen_btn, pt) {
        return HitZone::FullScreenButton;
    }
    if contains(b.drag_space, pt) {
        return HitZone::Caption;
    }
    HitZone::Client
}

/// Verifies that the tab strip, mode switch, and right-hand window controls do
/// not overlap and that the close button sits flush at the right viewport edge.
#[cfg(any(feature = "shot", test))]
pub fn check_no_overlap(b: &ChromeHitBounds, viewport_w: f32) -> Result<(), String> {
    if let (Some(tabs), Some(mode)) = (b.tabs_strip, b.mode_switch) {
        if f32::from(tabs.right()) > f32::from(mode.left()) + 0.5 {
            return Err(format!(
                "tabs right ({:.1}) overlaps mode switch left ({:.1})",
                f32::from(tabs.right()),
                f32::from(mode.left())
            ));
        }
    }
    let controls = [b.fullscreen_btn, b.min_btn, b.max_btn, b.close_btn];
    let first_ctrl = controls.iter().flatten().next().copied();
    if let (Some(mode), Some(ctrl)) = (b.mode_switch, first_ctrl) {
        if f32::from(mode.right()) > f32::from(ctrl.left()) + 0.5 {
            return Err(format!(
                "mode switch right ({:.1}) overlaps window controls left ({:.1})",
                f32::from(mode.right()),
                f32::from(ctrl.left())
            ));
        }
    }
    let present: Vec<Bounds<Pixels>> = controls.into_iter().flatten().collect();
    for pair in present.windows(2) {
        if f32::from(pair[0].right()) > f32::from(pair[1].left()) + 0.5 {
            return Err(format!(
                "window control overlap: {:.1} > {:.1}",
                f32::from(pair[0].right()),
                f32::from(pair[1].left())
            ));
        }
    }
    if let Some(close) = b.close_btn {
        let gap = (viewport_w - f32::from(close.right())).abs();
        if gap > 1.0 {
            return Err(format!(
                "close button right ({:.1}) is not flush with viewport ({viewport_w:.1})",
                f32::from(close.right())
            ));
        }
    }
    Ok(())
}

/// Attaches an invisible full-bleed canvas that records the parent's painted bounds.
pub fn track_bounds(
    slot: Rc<RefCell<ChromeHitBounds>>,
    set: impl Fn(&mut ChromeHitBounds, Bounds<Pixels>) + 'static,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, _, _| {
            set(&mut slot.borrow_mut(), bounds);
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Width of `window_controls` in the top bar; nothing where the system draws its own.
pub fn window_controls_width(fullscreen: bool) -> f32 {
    if !own_window_controls() {
        return 0.0;
    }
    let buttons = if fullscreen { 2.0 } else { 4.0 };
    css::GROUP_ML + css::GROUP_PL + css::GROUP_BORDER + buttons * css::CONTROL_W
}

/// Renders the right-hand Windows title-bar controls (`fullScreen`, `min`,
/// `max`/`restore`, `close`). In full screen only `fullScreen` (exit) and
/// `close` remain, matching Electron (`src/layout.css`).
pub fn window_controls(
    shell: &Shell,
    window: &Window,
    cx: &Context<Shell>,
) -> Option<AnyElement> {
    if !own_window_controls() {
        return None;
    }
    let p = crate::theme::palette();
    let maximized = window.is_maximized();
    let fullscreen = shell.is_fullscreen_ui(window);
    let slot = shell.win_chrome.bounds.clone();

    let nc_button = |id: &'static str,
                     tip: &'static str,
                     area: Option<WindowControlArea>,
                     record: fn(&mut ChromeHitBounds, Bounds<Pixels>)| {
        div()
            .id(id)
            .flex_none()
            .w(px(css::CONTROL_W))
            .h_full()
            .relative()
            // The icon is a plain child when motion is off (reduced motion,
            // scripted runs): keep it centred as before the tint face.
            .flex()
            .items_center()
            .justify_center()
            .when_some(area, |d, area| d.window_control_area(area))
            .tooltip(crate::tooltip::Tooltip::text(tip))
            .child(track_bounds(slot.clone(), record))
    };

    let fs_icon = if fullscreen { Icon::ExitFullScreen } else { Icon::FullScreen };
    let fs_btn = nc_button(
        "win-ctrl-fullscreen",
        if fullscreen {
            t("退出全屏 · F11")
        } else {
            t("全屏 · F11")
        },
        None,
        |b, bounds| b.fullscreen_btn = Some(bounds),
    )
    .cursor_pointer()
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(|s, _, w, cx| s.toggle_fullscreen(w, cx)));

    let min_btn = (!fullscreen).then(|| {
        nc_button(
            "win-ctrl-min",
            t("最小化"),
            Some(WindowControlArea::Min),
            |b, bounds| b.min_btn = Some(bounds),
        )
    });
    let max_icon = if maximized { Icon::Restore } else { Icon::Maximize };
    let max_btn = (!fullscreen).then(|| {
        nc_button(
            "win-ctrl-max",
            if maximized { t("还原") } else { t("最大化") },
            Some(WindowControlArea::Max),
            |b, bounds| b.max_btn = Some(bounds),
        )
    });
    let mut close_btn = nc_button(
        "win-ctrl-close",
        t("关闭"),
        (!fullscreen).then_some(WindowControlArea::Close),
        |b, bounds| b.close_btn = Some(bounds),
    );
    if fullscreen {
        close_btn = close_btn
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|s, _, w, cx| {
                if s.request_tray_close(w, cx) {
                    w.remove_window();
                }
            }));
    }

    Some(
        div()
            .id("window-controls")
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .ml(px(css::GROUP_ML))
            .pl(px(css::GROUP_PL))
            .border_l_1()
            .border_color(p.line)
            .child(crate::motion::icon_button_tint(
                fs_btn, "win-ctrl-fullscreen", fs_icon, css::CONTROL_ICON, p.muted, p.ink, p.hover, p.pressed,
            ))
            .children(min_btn.map(|btn| {
                crate::motion::icon_button_tint(
                    btn, "win-ctrl-min", Icon::Minimize, css::CONTROL_ICON, p.muted, p.ink, p.hover, p.pressed,
                )
            }))
            .children(max_btn.map(|btn| {
                crate::motion::icon_button_tint(
                    btn, "win-ctrl-max", max_icon, css::CONTROL_ICON, p.muted, p.ink, p.hover, p.pressed,
                )
            }))
            .child(crate::motion::icon_button_tint(
                close_btn, "win-ctrl-close", Icon::Close, css::CONTROL_ICON, p.muted, p.win_close_fg, p.win_close_hover, p.win_close_pressed,
            ))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{bounds, point, size};

    fn sample_bounds() -> ChromeHitBounds {
        ChromeHitBounds {
            topbar: Some(bounds(point(px(0.0), px(0.0)), size(px(1400.0), px(40.0)))),
            tabs_strip: Some(bounds(point(px(8.0), px(0.0)), size(px(500.0), px(40.0)))),
            drag_space: Some(bounds(point(px(508.0), px(0.0)), size(px(450.0), px(40.0)))),
            mode_switch: Some(bounds(point(px(1000.0), px(6.0)), size(px(150.0), px(28.0)))),
            fullscreen_btn: Some(bounds(point(px(1264.0), px(0.0)), size(px(34.0), px(40.0)))),
            min_btn: Some(bounds(point(px(1298.0), px(0.0)), size(px(34.0), px(40.0)))),
            max_btn: Some(bounds(point(px(1332.0), px(0.0)), size(px(34.0), px(40.0)))),
            close_btn: Some(bounds(point(px(1366.0), px(0.0)), size(px(34.0), px(40.0)))),
        }
    }

    #[test]
    fn hit_test_classifies_caption_controls_resize_and_client() {
        let b = sample_bounds();
        let top = css::TOP_RESIZE_FRAME_PX;

        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(4.0)), false, false, false, top),
            HitZone::TopResize
        );
        // Maximized disables the top resize border so caption/buttons reach the top edge.
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(4.0)), false, true, false, top),
            HitZone::Caption
        );
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(20.0)), false, false, false, top),
            HitZone::Caption
        );
        assert_eq!(
            hit_test_point(&b, point(px(120.0), px(20.0)), false, false, false, top),
            HitZone::Client
        );
        assert_eq!(
            hit_test_point(&b, point(px(1050.0), px(20.0)), false, false, false, top),
            HitZone::Client
        );
        assert_eq!(
            hit_test_point(&b, point(px(1280.0), px(20.0)), false, false, false, top),
            HitZone::FullScreenButton
        );
        assert_eq!(
            hit_test_point(&b, point(px(1315.0), px(20.0)), false, false, false, top),
            HitZone::MinButton
        );
        assert_eq!(
            hit_test_point(&b, point(px(1350.0), px(20.0)), false, false, false, top),
            HitZone::MaxButton
        );
        assert_eq!(
            hit_test_point(&b, point(px(1380.0), px(20.0)), false, false, false, top),
            HitZone::CloseButton
        );
        // An open L3 modal occludes drag and window controls.
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(20.0)), false, false, true, top),
            HitZone::Client
        );
        assert_eq!(
            hit_test_point(&b, point(px(1380.0), px(20.0)), false, false, true, top),
            HitZone::Client
        );
        // Editor body stays Client.
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(200.0)), false, false, false, top),
            HitZone::Client
        );
    }

    #[test]
    fn no_overlap_accepts_flush_controls_and_rejects_collisions() {
        let b = sample_bounds();
        assert!(check_no_overlap(&b, 1400.0).is_ok());

        let mut bad = sample_bounds();
        bad.tabs_strip = Some(bounds(point(px(8.0), px(0.0)), size(px(1010.0), px(40.0))));
        assert!(check_no_overlap(&bad, 1400.0).is_err());

        let mut not_flush = sample_bounds();
        not_flush.close_btn = Some(bounds(point(px(1358.0), px(0.0)), size(px(34.0), px(40.0))));
        assert!(check_no_overlap(&not_flush, 1400.0).is_err());
    }

    #[test]
    fn window_title_matches_electron_format() {
        assert_eq!(window_title(None, false), "Marklore");
        assert_eq!(window_title(Some(""), true), "Marklore");
        assert_eq!(window_title(Some("note.md"), false), "note.md — Marklore");
        assert_eq!(window_title(Some("note.md"), true), "● note.md — Marklore");
    }

    #[test]
    fn fullscreen_hit_test_disables_drag_and_resize() {
        let mut b = sample_bounds();
        b.min_btn = None;
        b.max_btn = None;
        let top = css::TOP_RESIZE_FRAME_PX;
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(2.0)), true, false, false, top).wm_nchittest(true),
            "HTCLIENT"
        );
        assert_eq!(
            hit_test_point(&b, point(px(600.0), px(20.0)), true, false, false, top),
            HitZone::Client
        );
        assert_eq!(
            hit_test_point(&b, point(px(1280.0), px(20.0)), true, false, false, top),
            HitZone::FullScreenButton
        );
        assert_eq!(
            hit_test_point(&b, point(px(1380.0), px(20.0)), true, false, false, top),
            HitZone::CloseButton
        );
    }

    #[test]
    fn floating_zones_and_narrow_topbar_budget_stay_intact() {
        use crate::shell_style::{
            layout, left_toggle_clearance, right_toggle_clearance, space, tabs,
        };

        let ui = crate::shell_style::ui_scale_for(12);
        let box_sz = ui.row_h;
        assert_eq!(ui.topbar_h, 40.0);
        assert_eq!(left_toggle_clearance(1, ui), space::S2 + box_sz + space::S2);
        assert_eq!(right_toggle_clearance(1, ui), space::S3 + box_sz + space::S2);

        // At 760 px viewport, right-side controls + mode switch + new button + drag spacer
        // must leave positive room so tabs shrink instead of colliding.
        let controls_w =
            css::GROUP_ML + css::GROUP_PL + css::GROUP_BORDER + 4.0 * css::CONTROL_W;
        let right_tools_w = 3.0 * box_sz + 2.0 * tabs::GAP + space::S2 + 1.0;
        let mode_w = 3.0 * 48.0 + space::S1;
        let fixed_w = layout::TOPBAR_PAD_X
            + tabs::SPACER_MIN
            + box_sz
            + mode_w
            + right_tools_w
            + controls_w
            + 6.0 * layout::TOPBAR_GAP;
        assert!(
            760.0 - fixed_w >= 250.0,
            "narrow topbar left only {} px for tabs",
            760.0 - fixed_w
        );
    }

    #[test]
    fn macos_titlebar_tokens_and_insets_match_platform_rules() {
        assert_eq!(own_window_controls(), cfg!(target_os = "windows"));
        assert_eq!(
            transparent_titlebar(),
            cfg!(any(target_os = "windows", target_os = "macos"))
        );
        assert_eq!(traffic_light_position().is_some(), cfg!(target_os = "macos"));
        assert_eq!(topbar_left_inset_for(true, false), 76.0);
        assert_eq!(topbar_left_inset_for(true, true), 0.0);
        assert_eq!(topbar_left_inset_for(false, false), 0.0);
        assert_eq!(topbar_left_inset_for(false, true), 0.0);
    }
}
