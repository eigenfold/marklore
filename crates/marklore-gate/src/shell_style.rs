//! Chrome design tokens (`DESIGN.md` §3–§9) and legacy layout constants.
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use gpui::{App, BoxShadow, Font, FontFallbacks, Hsla, Styled, TextRun, Window, font, point, px};
use marklore_core::font_catalog::{
    FAMILY_SANS_SC, UI_MACOS_STACK, UI_WINDOWS_FALLBACKS, UI_WINDOWS_LATIN,
};

use crate::theme::{Theme, palette_for};

static UI_FONT_CACHE: OnceLock<Mutex<Option<((u64, u64), Font)>>> = OnceLock::new();

/// Returns the cached UI font if `ui_font` has already resolved it for the current
/// settings/font revisions (read-only contexts without `&App`).
pub(crate) fn cached_ui_font() -> Option<Font> {
    let rev = (crate::settings::revision(), crate::fonts::revision());
    UI_FONT_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(cached_rev, _)| *cached_rev == rev)
        .map(|(_, f)| f.clone())
}

pub(crate) fn ui_font_candidates(
    is_macos: bool,
    custom: Option<&str>,
    s: &crate::settings::Settings,
    noto_sans_ready: bool,
) -> Vec<String> {
    let mut stack: Vec<String> = match custom {
        Some(list) => list.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect(),
        None if is_macos => {
            let mut v = Vec::new();
            if s.ui_font == crate::settings::UiFont::System && !s.ui_family.is_empty() {
                v.push(s.ui_family.clone());
            }
            v.push(UI_MACOS_STACK[0].to_string());
            if noto_sans_ready {
                v.push(FAMILY_SANS_SC.to_string());
            }
            v.extend(UI_MACOS_STACK[1..].iter().copied().map(str::to_owned));
            v
        }
        None => {
            let mut v = Vec::new();
            if s.ui_font == crate::settings::UiFont::System && !s.ui_family.is_empty() {
                v.push(s.ui_family.clone());
            }
            v.push(UI_WINDOWS_LATIN.to_string());
            if noto_sans_ready {
                v.push(FAMILY_SANS_SC.to_string());
            }
            v.extend(UI_WINDOWS_FALLBACKS.iter().copied().map(str::to_owned));
            v
        }
    };
    stack.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    stack
}

/// UI font stack (`DESIGN.md` §4): `"Segoe UI"` + `"Microsoft YaHei"` on Windows,
/// `"PingFang SC"` on macOS, plus downloaded `Noto Sans SC` or custom family.
pub(crate) fn ui_font(cx: &App) -> Font {
    let rev = (crate::settings::revision(), crate::fonts::revision());
    if let Some((cached_rev, font)) = UI_FONT_CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap().as_ref()
        && *cached_rev == rev
    {
        return font.clone();
    }

    let s = crate::settings::current();
    let custom = std::env::var("MARKLORE_UI_FONT").ok();
    let stack = ui_font_candidates(
        cfg!(target_os = "macos"),
        custom.as_deref(),
        &s,
        crate::fonts::is_ready("noto-sans-sc"),
    );

    let installed = cx.text_system().all_font_names();
    let mut available = stack
        .into_iter()
        .filter(|name| installed.iter().any(|f| f.eq_ignore_ascii_case(name)));
    let mut ui = font(available.next().unwrap_or_else(|| ".SystemUIFont".to_string()));
    let rest: Vec<String> = available.collect();
    if !rest.is_empty() {
        ui.fallbacks = Some(FontFallbacks::from_fonts(rest));
    }
    *UI_FONT_CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some((rev, ui.clone()));
    ui
}

/// Chrome monospace font (`DESIGN.md` §4): `"Consolas"` for hex inputs, tooltip
/// paths, and the `Aa` case toggle.
#[allow(dead_code)]
pub(crate) fn mono_font(cx: &App) -> Font {
    static FONT: OnceLock<Font> = OnceLock::new();
    FONT.get_or_init(|| {
        let installed = cx.text_system().all_font_names();
        let primary = ["Consolas", "Cascadia Mono", "Menlo"]
            .into_iter()
            .find(|name| installed.iter().any(|f| f.eq_ignore_ascii_case(name)))
            .unwrap_or("Consolas");
        font(primary)
    })
    .clone()
}

/// OpenType features by tag and value (0 off, 1 on).
#[cfg(feature = "fast")]
pub(crate) fn font_features(features: &[([u8; 4], u32)]) -> gpui::FontFeatures {
    gpui::FontFeatures::new(
        features.iter().map(|&(tag, value)| (gpui::FontFeatureTag::expect_valid(tag), value)),
    )
}

/// OpenType features by tag and value (0 off, 1 on).
#[cfg(not(feature = "fast"))]
pub(crate) fn font_features(features: &[([u8; 4], u32)]) -> gpui::FontFeatures {
    gpui::FontFeatures(std::sync::Arc::new(
        features.iter().map(|(tag, value)| (String::from_utf8_lossy(tag).into_owned(), *value)).collect(),
    ))
}

/// OpenType tabular figures (`tnum=1`) for chrome numeric counters (`DESIGN.md` §4).
pub(crate) fn tabular_nums() -> gpui::FontFeatures {
    static TNUM: std::sync::LazyLock<gpui::FontFeatures> =
        std::sync::LazyLock::new(|| font_features(&[(*b"tnum", 1)]));
    TNUM.clone()
}

/// Width one line of chrome text takes in a row: whole pixels, rounded up as its element does.
pub(crate) fn chrome_text_width(text: &'static str, step: typography::TypeStep, window: &Window, cx: &App) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: Font { weight: step.weight, ..ui_font(cx) },
        color: crate::theme::palette().ink,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(window.text_system().shape_line(text.into(), px(step.size), &[run], None).width.ceil())
}

/// Chrome typography scale (`DESIGN.md` §4).
#[allow(dead_code)]
pub(crate) mod typography {
    use gpui::FontWeight;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct TypeStep {
        pub size: f32,
        pub line_height: f32,
        pub weight: FontWeight,
        pub weight_strong: FontWeight,
    }

    pub const CHROME_XS: TypeStep = TypeStep {
        size: 11.0,
        line_height: 16.0,
        weight: FontWeight::NORMAL,
        weight_strong: FontWeight::NORMAL,
    };

    pub const CHROME_SM: TypeStep = TypeStep {
        size: 12.0,
        line_height: 16.0,
        weight: FontWeight::NORMAL,
        weight_strong: FontWeight::NORMAL,
    };

    pub const CHROME_MD: TypeStep = TypeStep {
        size: 13.0,
        line_height: 20.0,
        weight: FontWeight::NORMAL,
        weight_strong: FontWeight::SEMIBOLD,
    };

    pub const CHROME_LG: TypeStep = TypeStep {
        size: 16.0,
        line_height: 24.0,
        weight: FontWeight::SEMIBOLD,
        weight_strong: FontWeight::SEMIBOLD,
    };

    pub const EYEBROW_TRACKING_EM: f32 = 0.06;
}

/// Chrome spacing grid (`DESIGN.md` §5): `4 px` multiples only (`2 px` strictly
/// for inner track/thumb insets).
#[allow(dead_code)]
pub(crate) mod space {
    pub const S0: f32 = 0.0;
    pub const INSET_HAIR: f32 = 2.0;
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 20.0;
    pub const S6: f32 = 24.0;
}

/// Chrome component layout geometry (`DESIGN.md` §5 & §11).
#[allow(dead_code)]
pub(crate) mod layout {
    pub const TOPBAR_H: f32 = 40.0;
    pub const TOPBAR_PAD_X: f32 = 8.0;
    pub const TOPBAR_GAP: f32 = 4.0;
    pub const CONTROL_H: f32 = 32.0;
    pub const ROW_H: f32 = 28.0;

    pub const SIDEBAR_W_WIDE: f32 = 224.0;
    pub const SIDEBAR_W_MED: f32 = 188.0;
    pub const SIDEBAR_W_OVERLAY: f32 = 212.0;
    pub const SIDEBAR_BREAK_WIDE: f32 = 1000.0;
    pub const SIDEBAR_BREAK_OVERLAY: f32 = 760.0;

    pub const PANEL_PAD_Y: f32 = 12.0;
    pub const PANEL_PAD_X: f32 = 8.0;
    pub const PANEL_HEADER_GAP: f32 = 8.0;

    pub const MODAL_VIEWPORT_INSET: f32 = 16.0;
    /// A pinned modal card's top: this share of the viewport height, at
    /// least `MODAL_VIEWPORT_INSET`; the card grows downward from it.
    pub const MODAL_TOP_SHARE: f32 = 0.2;
    pub const POPUP_CLAMP_MARGIN: f32 = 8.0;
    /// Every anchored popup sits this far from its anchor (`floating.rs`).
    pub const POPUP_GAP: f32 = super::space::S2;
    pub const TOOLTIP_CLAMP_MARGIN: f32 = 12.0;
    pub const TOAST_BOTTOM_INSET: f32 = 24.0;

    /// The formula popover (`mathpop.rs`): an inline formula's card and a
    /// display formula's (bounded so empty/short formulas stay compact).
    pub const MATH_POP_INLINE_W: f32 = 300.0;
    pub const MATH_POP_DISPLAY_MIN_W: f32 = 320.0;
    pub const MATH_POP_DISPLAY_MAX_W: f32 = 440.0;

    /// The image bar (`imgedit.rs`): its width and its label column.
    pub const IMAGE_BAR_W: f32 = 360.0;
    pub const IMAGE_BAR_LABEL_W: f32 = 56.0;

    /// Find bar sizing (`find.rs`, `DESIGN.md` §11).
    pub const FIND_INPUT_W: f32 = 200.0;
    pub const FIND_INPUT_MIN_W: f32 = 64.0;
    pub const FIND_CHROME_W: f32 = 192.0;
    pub const FIND_EDIT_CHROME_W: f32 = 284.0;
    pub const FIND_READ_CHROME_W: f32 = 204.0;
    pub const FIND_REPLACE_ROW_OFFSET: f32 = ROW_H + super::space::S1;
    pub const FIND_MIN_TOTAL_W: f32 = 280.0;

    /// Settings & dialog responsive thresholds (`settings_ui.rs`, `dialog.rs`).
    pub const SETTINGS_W: f32 = 640.0;
    pub const SETTINGS_H: f32 = 520.0;
    pub const SETTINGS_MIN_W: f32 = 280.0;
    pub const SETTINGS_MIN_H: f32 = 240.0;
    pub const SETTINGS_NARROW_W: f32 = 560.0;
    pub const SETTINGS_SIDEBAR_W: f32 = 168.0;
    pub const SETTINGS_SIDEBAR_NARROW_W: f32 = 128.0;
    pub const SETTINGS_CONTROL_W: f32 = 224.0;
    pub const DIALOG_W: f32 = 440.0;
    pub const SPLIT_DIVIDER_W: f32 = 5.0;

    /// Backlink badge geometry (`backlinks.rs`, `editor/render.rs`, `DESIGN.md` §5 & §7).
    /// When the editor's right margin holds `BACKLINK_BADGE_MARGIN_MIN` (8 px gap
    /// + badge + 12 px scrollbar lane), badges hang in the right margin outside
    /// the text column. Narrower viewports pre-reserve `BACKLINK_BADGE_SLOT_W` on
    /// badgeable blocks from frame 0 so badge arrival never reflows text.
    pub const BACKLINK_BADGE_H: f32 = 20.0;
    pub const BACKLINK_BADGE_MARGIN_MIN: f32 = 64.0;
    pub const BACKLINK_BADGE_SLOT_W: f32 = 56.0;

    /// Pinned floating link preview window geometry (`linkpreview/float_win.rs`).
    pub const PEEK_WIN_DEFAULT_W: f32 = 420.0;
    pub const PEEK_WIN_DEFAULT_H: f32 = 540.0;
    pub const PEEK_WIN_MIN_W: f32 = 280.0;
    pub const PEEK_WIN_MIN_H: f32 = 200.0;
    pub const PEEK_WIN_MAX_W: f32 = 840.0;
    pub const PEEK_WIN_MARGIN: f32 = 12.0;
    pub const PEEK_WIN_TOP_MIN: f32 = 48.0;
    pub const PEEK_WIN_TOP_DEFAULT: f32 = 52.0;
    pub const PEEK_WIN_TOP_EDIT: f32 = 84.0;
    pub const PEEK_WIN_HEADER_H: f32 = 36.0;
    pub const PEEK_WIN_FOOTER_H: f32 = 28.0;
    pub const PEEK_WIN_EDGE_HIT: f32 = 8.0;
    pub const PEEK_WIN_CORNER_HIT: f32 = 16.0;
    pub const PEEK_WIN_OUTER_PAD: f32 = 4.0;
    pub const PEEK_WIN_SNAP_PX: f32 = 12.0;
    pub const PEEK_WIN_DOCK_GAP: f32 = 8.0;
    pub const PEEK_WIN_NUDGE_PX: f32 = 24.0;
    pub const PEEK_WIN_HIDE_PATH_W: f32 = 360.0;
    pub const PEEK_WIN_HIDE_HINT_W: f32 = 340.0;
    pub const PEEK_WIN_RESIZE_CUE: f32 = 12.0;
}

/// Floating corner-toggle and overlay-dock clearances passed from `Shell` to `Editor`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ChromeInsets {
    pub left_toggle_clear: f32,
    pub right_toggle_clear: f32,
    pub left_overlay_w: f32,
    pub right_overlay_w: f32,
    pub editor_w: f32,
    pub preview_w: f32,
}

pub(crate) fn left_toggle_clearance(count: usize) -> f32 {
    match count {
        0 => 0.0,
        1 => space::S2 + crate::icons::STANDARD_BOX + space::S2,
        _ => space::S2 + crate::icons::STANDARD_BOX + space::S1 + crate::icons::STANDARD_BOX + space::S2,
    }
}

pub(crate) fn right_toggle_clearance(count: usize) -> f32 {
    match count {
        0 => 0.0,
        1 => space::S3 + crate::icons::STANDARD_BOX + space::S2,
        _ => space::S3 + crate::icons::STANDARD_BOX + space::S1 + crate::icons::STANDARD_BOX + space::S2,
    }
}

/// The editing toolbar's pane overlay, on the 4 px grid.
pub(crate) mod editing_toolbar {
    use super::*;

    pub const TOP: f32 = 4.0;
    pub const CONTROL: f32 = 28.0;
    pub const SOURCE_TOP: f32 = 48.0;
    pub const STYLE_WIDTH: f32 = 76.0;
    pub const STYLE_WIDTH_EN: f32 = 100.0;
    pub const FIND_CLEARANCE: f32 = 40.0;

    pub fn surface<E: Styled>(el: E, theme: Theme) -> E {
        let p = palette_for(theme);
        // GPUI can paint a translucent fill and shadow, but has no backdrop blur.
        el.bg(p.bg.opacity(0.94))
            .border_1()
            .border_color(p.line)
            .shadow(vec![BoxShadow {
                color: gpui::black().opacity(0x1a as f32 / 255.0),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(10.0),
                spread_radius: px(0.0),
                inset: false,
            }])
    }
}

/// Keyboard focus indicators (`DESIGN.md` §10), drawn only after keyboard
/// input: every control's focus look comes from `focus::ring`.
pub(crate) mod focus {
    use gpui::{Div, Window, div};

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        /// Buttons, icon buttons, chips, swatches, switches: a `1 px` ring
        /// `2 px` outside the control.
        Button,
        /// Menu and list rows: a `2 px` inset box on the hover fill.
        Row,
        /// Tabs, and the title bar of a large surface (a preview card): a
        /// `2 px` line along the bottom edge, inside.
        Line,
    }

    pub const OUTSET: f32 = space::INSET_HAIR;
    pub const RING_W: f32 = 1.0;
    pub const LINE_W: f32 = 2.0;

    /// A focused control shows its indicator only after keyboard input.
    pub fn visible(window: &Window) -> bool {
        window.last_input_was_keyboard()
    }

    /// Outset, corner radius and stroke of `kind` on a control of `radius`:
    /// a ring outside a control is concentric with it (`radius + OUTSET`).
    pub const fn geometry(radius: f32, kind: Kind) -> (f32, f32, f32) {
        match kind {
            Kind::Button => (OUTSET, radius + OUTSET, RING_W),
            Kind::Row => (0.0, radius, LINE_W),
            Kind::Line => (0.0, 0.0, LINE_W),
        }
    }

    /// The indicator for a control of corner `radius`: an absolute overlay,
    /// so the control must be `relative()`; it never changes layout.
    pub fn ring(radius: f32, kind: Kind) -> Div {
        let accent = crate::theme::palette().accent;
        let (out, r, stroke) = geometry(radius, kind);
        match kind {
            Kind::Line => div().absolute().left_0().right_0().bottom_0().h(px(stroke)).bg(accent),
            Kind::Row => div().absolute().inset_0().rounded(px(r)).border_2().border_color(accent),
            Kind::Button => div()
                .absolute()
                .inset(px(-out))
                .rounded(px(r))
                .border_1()
                .border_color(accent),
        }
    }
}

/// A `2 px` frame that is not a focus indicator (a picked swatch): with
/// `focus::ring`, the only place `border_2` is spelled.
pub(crate) fn frame_2<E: Styled>(el: E, color: Hsla) -> E {
    el.border_2().border_color(color)
}

/// Chrome border radii (`DESIGN.md` §6).
#[allow(dead_code)]
pub(crate) mod radius {
    pub const SM: f32 = 4.0;
    pub const MD: f32 = 8.0;
    pub const LG: f32 = 12.0;
    pub const PILL: f32 = 999.0;

    /// Nested corner radius: `max(r-sm, outer_radius - container_padding)`.
    pub const fn concentric(outer: f32, pad: f32) -> f32 {
        let inner = outer - pad;
        if inner > SM { inner } else { SM }
    }
}

/// Chrome elevation levels (`DESIGN.md` §7): border OR shadow, never both.
#[allow(dead_code)]
pub(crate) mod elevation {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Elevation {
        L0,
        L1,
        L2,
        L3,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct DepthSpec {
        pub border_px: f32,
        pub border_color: Option<Hsla>,
        pub shadow_offset_y: f32,
        pub shadow_blur: f32,
        pub shadow_color: Option<Hsla>,
    }

    pub mod z {
        pub const DOCKED: usize = 0;
        pub const FLOAT_COMPACT: usize = 1;
        pub const FLOAT_MENU: usize = 2;
        pub const FLOAT_CARD: usize = 3;
        pub const MODAL: usize = 10;
        pub const MODAL_SELECT: usize = 15;
        pub const TOAST: usize = 20;
    }

    pub fn depth(level: Elevation, theme: Theme) -> DepthSpec {
        let p = palette_for(theme);
        if theme.is_dark() || level == Elevation::L0 {
            return DepthSpec {
                border_px: 1.0,
                border_color: Some(p.line),
                shadow_offset_y: 0.0,
                shadow_blur: 0.0,
                shadow_color: None,
            };
        }
        match level {
            Elevation::L0 => unreachable!(),
            Elevation::L1 => DepthSpec {
                border_px: 0.0,
                border_color: None,
                shadow_offset_y: 4.0,
                shadow_blur: 12.0,
                shadow_color: Some(p.shadow_l1),
            },
            Elevation::L2 => DepthSpec {
                border_px: 0.0,
                border_color: None,
                shadow_offset_y: 8.0,
                shadow_blur: 24.0,
                shadow_color: Some(p.shadow_l2),
            },
            Elevation::L3 => DepthSpec {
                border_px: 0.0,
                border_color: None,
                shadow_offset_y: 16.0,
                shadow_blur: 40.0,
                shadow_color: Some(p.shadow_l3),
            },
        }
    }

    pub fn box_shadows(level: Elevation, theme: Theme) -> Vec<BoxShadow> {
        let spec = depth(level, theme);
        match spec.shadow_color {
            Some(color) => vec![BoxShadow {
                color,
                offset: point(px(0.0), px(spec.shadow_offset_y)),
                blur_radius: px(spec.shadow_blur),
                spread_radius: px(0.0),
                inset: false,
            }],
            None => Vec::new(),
        }
    }

    /// Applies the single depth treatment (border OR shadow) for `level` and `theme`.
    pub fn apply_depth<E: Styled>(el: E, level: Elevation, theme: Theme) -> E {
        let spec = depth(level, theme);
        if let Some(border_color) = spec.border_color {
            let el = el.border_1().border_color(border_color);
            if matches!(level, Elevation::L2 | Elevation::L3) {
                // A fully transparent shadow draws nothing, but without a shadow
                // primitive under it the renderer let the editor's cached tiles
                // cover floating cards and modals in the dark theme.
                el.shadow(vec![BoxShadow {
                    color: gpui::transparent_black(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(0.0),
                    inset: false,
                }])
            } else {
                el
            }
        } else {
            el.shadow(box_shadows(level, theme))
        }
    }
}

/// Chrome durations, easings, and interaction delays (`DESIGN.md` §9 & §11).
#[allow(dead_code)]
pub(crate) mod motion {
    use super::*;

    pub const TAB_SWITCH_MS: u64 = 0;
    pub const FAST_MS: u64 = 100;
    pub const BASE_MS: u64 = 140;
    pub const SLOW_MS: u64 = 180;

    pub const FAST: Duration = Duration::from_millis(FAST_MS);
    pub const BASE: Duration = Duration::from_millis(BASE_MS);
    pub const SLOW: Duration = Duration::from_millis(SLOW_MS);

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct CubicBezier(pub f32, pub f32, pub f32, pub f32);

    pub const EASE_GEOMETRY: CubicBezier = CubicBezier(0.22, 1.0, 0.36, 1.0);
    pub const EASE_OPACITY: CubicBezier = CubicBezier(0.0, 0.0, 0.58, 1.0);

    pub const TOOLTIP_HOVER_MS: u64 = 500;
    pub const INFO_TOOLTIP_HOVER_MS: u64 = 300;
    pub const LINK_PREVIEW_REST_MS: u64 = 700;
    pub const LINK_PREVIEW_CTRL_MS: u64 = 250;
    pub const LINK_PREVIEW_CTRL: Duration = Duration::from_millis(LINK_PREVIEW_CTRL_MS);
    pub const LINK_PREVIEW_FOCUS_DELAY_MS: u64 = 220;
    pub const LINK_PREVIEW_REST_SLOP_PX: f32 = 4.0;
    pub const LINK_PREVIEW_SELECTION_QUIET_MS: u64 = 1000;
    pub const LINK_PREVIEW_LEAVE_GRACE_MS: u64 = 240;
    /// A previewable link under the pointer (`DESIGN.md`, link hover): its
    /// 12 % accent tint fades in and out over `FAST`; its 2 px underline fills
    /// with accent over the last `LINK_HOVER_PROGRESS` of the dwell.
    pub const LINK_HOVER_TINT: Duration = FAST;
    pub const LINK_HOVER_PROGRESS: Duration =
        Duration::from_millis(LINK_PREVIEW_REST_MS - LINK_PREVIEW_CTRL_MS);
    /// Tint alpha (0x1f), underline width, how much accent the underline's
    /// unfilled part mixes into the reading paper, and the tint's overhang.
    pub const LINK_HOVER_TINT_ALPHA: f32 = 0x1f as f32 / 255.0;
    pub const LINK_HOVER_UNDERLINE_PX: f32 = 2.0;
    pub const LINK_HOVER_UNDERLINE_BASE_MIX: f32 = 0.4;
    pub const LINK_HOVER_TINT_PAD_PX: f32 = 2.0;
    /// Every link-preview card (body links, tree, backlinks, search) fades in.
    pub const LINK_PREVIEW_CARD_IN: Duration = BASE;
    pub const BACKLINKS_OPEN_MS: u64 = 250;
    pub const BACKLINKS_LEAVE_GRACE_MS: u64 = 240;
    pub const SUBMENU_OPEN_MS: u64 = 120;
    pub const SUBMENU_CLOSE_GRACE_MS: u64 = 200;
    pub const TOAST_DURATION_MS: u64 = 5000;
    pub const FONT_PROGRESS_MS: u64 = 150;
    pub const SETTINGS_HIGHLIGHT_MS: u64 = 1600;
    pub const SPLIT_SYNC_FAST_MS: u64 = 40;
    pub const SPLIT_SYNC_SLOW_MS: u64 = 160;
    pub const SPLIT_SYNC_CAP_MIN_MS: u64 = 80;
    pub const INDEX_EXCERPT_HOVER_MS: u64 = 120;
    pub const INDEX_EXCERPT_HOVER: Duration = Duration::from_millis(INDEX_EXCERPT_HOVER_MS);
    pub const PEEK_RETARGET_KEY_MS: u64 = 80;
    pub const PEEK_RETARGET_KEY: Duration = Duration::from_millis(PEEK_RETARGET_KEY_MS);
    pub const PEEK_RETARGET_HOVER_MS: u64 = 120;
    pub const PEEK_RETARGET_HOVER: Duration = Duration::from_millis(PEEK_RETARGET_HOVER_MS);
    pub const RESIZE_SETTLE_MS: u64 = 80;
    pub const RESIZE_SETTLE: Duration = Duration::from_millis(RESIZE_SETTLE_MS);
    pub const PEEK_RESIZE_REMEASURE_MS: u64 = 32;
    pub const PEEK_LIVE_REFRESH_MS: u64 = 240;
    pub const PEEK_LIVE_REFRESH: Duration = Duration::from_millis(PEEK_LIVE_REFRESH_MS);

    pub const fn effective_ms(ms: u64, reduce_motion: bool) -> u64 {
        if reduce_motion { 0 } else { ms }
    }

    pub const fn effective_duration(ms: u64, reduce_motion: bool) -> Duration {
        Duration::from_millis(effective_ms(ms, reduce_motion))
    }
}

/// Shared `L1` toast frame builder used by both shell and editor toasts (`DESIGN.md` §11).
#[allow(dead_code)]
pub(crate) fn toast_frame(theme: Theme, cx: &App) -> gpui::Div {
    let p = palette_for(theme);
    let md = typography::CHROME_MD;
    elevation::apply_depth(
        gpui::div()
            .px(px(space::S4))
            .py(px(space::S2))
            .bg(p.toast_bg)
            .text_color(p.toast_fg)
            .rounded(px(radius::MD))
            .font(ui_font(cx))
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .flex()
            .items_center()
            .gap(px(space::S3)),
        elevation::Elevation::L1,
        theme,
    )
}

pub(super) mod sidebar {
    use gpui::FontWeight;
    // style.css .dock and its 1000/800 media rules, layout.css #sidebar at 760.
    pub const OVERLAY_MAX: f32 = 760.;
    #[allow(dead_code)]
    pub const SHADOW_X: f32 = 6.;
    #[allow(dead_code)]
    pub const SHADOW_BLUR: f32 = 18.;
    pub fn width(viewport: f32) -> f32 {
        if viewport <= OVERLAY_MAX { 212. } else if viewport <= 800. { 170. }
        else if viewport <= 1000. { 188. } else { WIDTH_DEFAULT }
    }
    // The library dock's dragged width (backlog T46): bounds, the reading
    // pane it always leaves, the hit strip, snaps and keyboard steps.
    pub const WIDTH_DEFAULT: f32 = 224.;
    pub const WIDTH_MIN: f32 = 180.;
    pub const WIDTH_MAX: f32 = 400.;
    pub const READING_MIN: f32 = 520.;
    pub const HANDLE_HIT: f32 = super::space::S2;
    pub const HANDLE_LINE: f32 = super::space::INSET_HAIR;
    pub const WIDTH_GRID: f32 = super::space::S1;
    pub const WIDTH_SNAP: f32 = super::space::S2;
    pub const WIDTH_KEY_STEP: f32 = super::space::S4;
    pub const WIDTH_KEY_STEP_BIG: f32 = 48.;
    // DESIGN.md §5: sidebars 12 px vertical / 8 px horizontal, 8 px header gap.
    pub const PANEL_X: f32 = super::layout::PANEL_PAD_X;
    pub const PANEL_TOP: f32 = super::layout::PANEL_PAD_Y;
    pub const PANEL_BOTTOM: f32 = super::layout::PANEL_PAD_Y;
    pub const GAP: f32 = super::layout::PANEL_HEADER_GAP;
    pub const HEADER_HEIGHT: f32 = 32.;
    pub const HEADER_LEFT: f32 = 30.;
    pub const HEADER_RIGHT: f32 = 5.;
    pub const HEADER_FONT: f32 = 11.;
    pub const HEADER_WEIGHT: FontWeight = FontWeight::NORMAL;
    pub const HEADER_TRACKING: f32 = HEADER_FONT * 0.06;
    // layout.css .panel-controls, style.css .icon and .ui-icon.
    #[allow(dead_code)]
    pub const TOGGLE_LEFT: f32 = 4.;
    #[allow(dead_code)]
    pub const TOGGLE_SIZE: f32 = 32.;
    #[allow(dead_code)]
    pub const TOGGLE_ICON: f32 = 18.;
    // library-index.css #tree, summary, .file and their children.
    pub const ROW: f32 = super::layout::ROW_H;
    pub const STEP: f32 = 12.;
    pub const GUIDE: f32 = 1.;
    pub const RADIUS: f32 = super::radius::SM;
    pub const ROW_Y: f32 = super::space::S1;
    pub const ROW_LEFT: f32 = 3.;
    pub const FOLDER_RIGHT: f32 = 4.;
    pub const NOTE_RIGHT: f32 = 6.;
    pub const FOLDER_LINE: f32 = 20.;
    pub const NOTE_LINE: f32 = 20.;
    pub const ARROW_COL: f32 = 16.;
    pub const ARROW_HEIGHT: f32 = 14.;
    pub const ARROW_SIZE: f32 = crate::icons::COMPACT_GLYPH;
    pub const ARROW_GAP: f32 = 2.;
    #[allow(dead_code)]
    pub const FONT: f32 = 12.; // layout.css --navigation-size (settings default).
    pub const ROW_WEIGHT: FontWeight = FontWeight::NORMAL; // layout.css #tree summary / .file
}

pub(super) mod tabs {
    use gpui::FontWeight;
    use super::{layout, radius, space};
    use crate::icons;
    pub const BAR_HEIGHT: f32 = layout::TOPBAR_H;
    pub const SMALL_BAR: f32 = 720.;
    /// Up to this width the "临时窗口" label is only its icon.
    pub const TEMPORARY_ICON_ONLY: f32 = 900.;
    pub fn bar_padding(_w: f32) -> f32 { layout::TOPBAR_PAD_X }
    pub fn bar_gap(_w: f32) -> f32 { layout::TOPBAR_GAP }
    pub const GAP: f32 = space::S1;
    pub const SPACER_MIN: f32 = space::S4;
    pub const RULE_HEIGHT: f32 = space::S4;
    pub const RULE_MARGIN: f32 = space::S1;
    pub const BORDER: f32 = 1.;
    pub fn nav_width(w: f32) -> f32 { if w <= SMALL_BAR { icons::STANDARD_BOX } else { icons::COMPACT_BOX } }
    pub const NAV_HEIGHT: f32 = icons::STANDARD_BOX;
    pub const NAV_ICON: f32 = icons::STANDARD_GLYPH;
    pub const DISABLED_OPACITY: f32 = 0.45;
    pub const OVERFLOW_EPSILON: f32 = 1.;
    pub const BROWSE_FRACTION: f32 = 0.7;
    pub const BASIS: f32 = 180.;
    pub const HEIGHT: f32 = layout::CONTROL_H;
    pub const MIN: f32 = 28.;
    pub const ACTIVE_MIN: f32 = 100.;
    pub fn min_width(active: bool, viewport: f32) -> f32 {
        if active && viewport > SMALL_BAR { ACTIVE_MIN } else { MIN }
    }
    pub const RADIUS: f32 = radius::MD;
    #[allow(dead_code)]
    pub const FONT: f32 = 11.;
    pub const LABEL_WEIGHT: FontWeight = FontWeight::NORMAL;
    pub const ACTIVE_WEIGHT: FontWeight = FontWeight::NORMAL;
    #[allow(dead_code)]
    pub const LINE: f32 = FONT * 1.5;
    pub const LABEL_Y: f32 = space::S1;
    pub const LABEL_LEFT: f32 = space::S3;
    pub const LABEL_RIGHT: f32 = space::S1;
    pub const NARROW: f32 = 84.;
    pub const NARROW_LEFT: f32 = 7.;
    pub const NARROW_RIGHT: f32 = 3.;
    pub const FADE: f32 = 9.;
    pub const INITIAL_ONLY: f32 = 32.;
    #[allow(dead_code)]
    pub const INITIAL_FONT: f32 = FONT + 1.;
    #[allow(dead_code)]
    pub const INITIAL_LINE: f32 = INITIAL_FONT * 1.3;
    pub const CLOSE: f32 = icons::COMPACT_BOX;
    pub const CLOSE_MARGIN: f32 = space::S1;
    pub const CLOSE_ICON: f32 = icons::COMPACT_GLYPH;
    pub const BUTTON_RADIUS: f32 = radius::SM;
    pub const GROUP_CHIP_H: f32 = 20.0;
    pub const GROUP_CHIP_MAX_W: f32 = 120.0;
    pub const GROUP_CHIP_MIN_W: f32 = 48.0;
    pub const GROUP_CHIP_PAD_X: f32 = space::S2;
    pub const GROUP_CHIP_ML: f32 = space::S1;
    pub const GROUP_CHIP_RADIUS: f32 = radius::MD;
    pub const GROUP_LINE_H: f32 = space::INSET_HAIR;
    pub const GROUP_LINE_BOTTOM: f32 = 1.0;
    pub const GROUP_LINE_INSET: f32 = space::INSET_HAIR;
    pub const GROUP_LINE_RADIUS: f32 = 1.0;
    pub const GROUP_SWATCH_SIZE: f32 = 24.0;
    pub const GROUP_MENU_SWATCH_SIZE: f32 = 20.0;
    pub const GROUP_DOT_SIZE: f32 = space::S2;
    pub const GROUP_DIALOG_INPUT_H: f32 = layout::CONTROL_H;
    #[allow(dead_code)]
    pub const THEME_BUTTON: f32 = icons::STANDARD_BOX;
    #[allow(dead_code)]
    pub const THEME_ICON: f32 = icons::STANDARD_GLYPH;
}

/// Windows custom title-bar window controls matching Electron `src/layout.css`
/// (`.window-controls` and `.window-button`).
#[allow(dead_code)]
pub(crate) mod winchrome {
    use super::space;

    pub const CONTROL_W: f32 = 34.0;
    pub const CONTROL_ICON: f32 = 15.0;
    pub const GROUP_ML: f32 = space::S1;
    pub const GROUP_PL: f32 = space::S1;
    pub const GROUP_BORDER: f32 = 1.0;
    pub const TOP_RESIZE_FRAME_PX: f32 = 8.0;
    pub const MACOS_TRAFFIC_LIGHT_X: f32 = 14.0;
    pub const MACOS_TRAFFIC_LIGHT_Y: f32 = 13.0;
    pub const MACOS_TRAFFIC_LIGHT_INSET: f32 = 76.0;
}

pub(super) mod outline {
    // layout.css #right-sidebar, #outline, #outline button, and header clearances.
    pub const OVERLAY_MAX_RIGHT: f32 = 900.;
    pub const ROW_MIN_H: f32 = 28.;
    pub const INDENT_BASE: f32 = 13.; // 12 px padding + 1 px transparent button border.
    pub const INDENT_STEP: f32 = 12.;
    pub const ROW_Y: f32 = 4.;
    pub const ROW_RIGHT: f32 = 10.; // style.css button padding 9 px + 1 px border.
    pub const ROW_BORDER: f32 = 1.;
    pub const HEADER_RIGHT_ONE: f32 = 36.;
    pub const HEADER_RIGHT_TWO: f32 = 68.;
    pub const HEADER_LEFT_TWO: f32 = 68.;
    #[allow(dead_code)]
    pub const TOGGLE_RIGHT: f32 = 14.;
    #[allow(dead_code)]
    pub const TOGGLE_GAP: f32 = 2.;
}

pub(super) mod breadcrumb {
    // breadcrumb.css .note-breadcrumb, .bc-item, .bc-sep, .breadcrumb-menu.
    #[allow(dead_code)]
    pub const FONT: f32 = 11.;
    pub const LINE: f32 = 20.;
    pub const ITEM_MAX_W: f32 = 240.;
    pub const SEP_W: f32 = 16.;
    pub const SEP_BTN_W: f32 = 20.;
    pub const MENU_MAX_W: f32 = 300.;
    pub const MENU_MAX_H: f32 = 360.;
    pub const CLOSE_GRACE_MS: u64 = super::motion::SLOW_MS;
    #[allow(dead_code)]
    pub const MENU_ICON: f32 = 13.;
}

/// Library search in the sidebar (`DESIGN.md` §5, §10, §11; Electron
/// `library-search.css`, the `#file-filter` box): a `bg` field above the
/// tree, and in its place while a query is typed, one list of notes, each a
/// name row and its hit rows.
pub(crate) mod search {
    use gpui::FontWeight;

    use super::{layout, space};

    /// The field: a `28 px` recessed input with the `12 px` clear button.
    pub const BOX_H: f32 = layout::ROW_H;
    pub const BOX_PAD_LEFT: f32 = space::S2;
    pub const BOX_PAD_RIGHT: f32 = space::S1 / 2.0;
    pub const BOX_GAP: f32 = space::S1;
    /// Focus ring on a keyboard-selected row, inside its box (§10 list row).
    pub const RING: f32 = space::INSET_HAIR;
    /// Space between notes (`.text-note` margin), none inside one.
    pub const NOTE_GAP: f32 = space::S2;
    /// `.text-note-name`: `4 px 8 px`, `600` weight, the count `8 px` after the name.
    pub const NAME_PAD_Y: f32 = space::S1;
    pub const NAME_PAD_X: f32 = space::S2;
    pub const NAME_GAP: f32 = space::S2;
    pub const NAME_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
    /// Minimum width for the disambiguating parent folder label on duplicate titles.
    pub const FOLDER_MIN_W: f32 = space::S6 * 2.0;
    /// Display-unit budget (ASCII=1, non-ASCII=2) for left-eliding long folder paths.
    pub const FOLDER_MAX_UNITS: usize = 18;
    /// `.text-hit`: indented under the name; `2 px` vertical inset keeps hits tighter than `NOTE_GAP`.
    pub const HIT_PAD_Y: f32 = space::INSET_HAIR;
    pub const HIT_PAD_LEFT: f32 = space::S4;
    pub const HIT_NEST_INDENT: f32 = space::S3;
    pub const HIT_PAD_RIGHT: f32 = space::S2;
    pub const SECTION_TOP_GAP: f32 = space::INSET_HAIR;
    pub const HEADING_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
    /// A hit line shows at most three rows; a heading found, one.
    pub const HIT_LINES: usize = 3;
    /// `.search-info`.
    pub const INFO_PAD: f32 = space::S2;
    /// The index answers from memory: results follow typing after 60 ms
    /// (library.js `filterBox.oninput`).
    pub const TYPE_PAUSE_MS: u64 = 60;
    /// While a large library is still being read, results are refreshed
    /// about once a second.
    pub const PROGRESS_MS: u64 = 1000;
    /// Cached outside-folder filename walk TTL and result cap (`desktop/name-walk.mjs`).
    pub const OUTSIDE_MAX_AGE_SECS: u64 = 300;
    pub const OUTSIDE_LIMIT: usize = 200;
}

/// The start page (Electron's `#home`): one column on `paper`, a title,
/// three `32 px` action rows and the recent notes as `28 px` list rows.
pub(crate) mod start {
    use super::{layout, space};

    /// The column: as wide as a dialog, a little above the middle.
    pub const WIDTH: f32 = 440.0;
    pub const TOP: f32 = 96.0;
    pub const SIDE: f32 = space::S4;
    pub const SECTION_GAP: f32 = space::S6;
    pub const ACTION_H: f32 = layout::CONTROL_H;
    pub const ROW_H: f32 = layout::ROW_H;
    pub const ROW_PAD_X: f32 = space::S2;
    pub const ROW_GAP: f32 = space::S2;
    pub const LIST_GAP: f32 = space::S1;
    /// The `清除记录` text button in the recent list's header.
    pub const CLEAR_H: f32 = crate::icons::COMPACT_BOX;
    pub const CLEAR_PAD_X: f32 = space::S2;
    /// With a library open (`#home.with-library`): a wider column from the
    /// top, the actions on one row of 36 px buttons, four recent notes, then
    /// the library's contents (`startcontents.rs`).
    pub const LIB_WIDTH: f32 = 620.0;
    pub const LIB_TOP: f32 = 32.0;
    pub const LIB_ACTION_H: f32 = 36.0;
    pub const LIB_ACTION_PAD_X: f32 = space::S3;
    pub const LIB_RECENT: usize = 4;
    pub const CONTENTS_HEAD_GAP: f32 = 6.0;
    pub const LOGO_SIZE: f32 = layout::CONTROL_H;
    pub const BRAND_GAP: f32 = space::S3;
    pub const BRAND_TITLE_SIZE: f32 = space::S6;
    pub const BRAND_TITLE_LH: f32 = layout::CONTROL_H;
    pub const BRAND_SUBTITLE_GAP: f32 = space::S3;
}

/// Tab hover preview card, context menu, and drag reorder (`tab-preview.css`,
/// `tab-preview.js`, `tab-bar.js`).
pub(crate) mod tab_preview {
    use super::space;

    pub const WIDTH: f32 = 340.0;
    pub const PAD_X: f32 = space::S3;
    pub const PAD_Y: f32 = space::S2;
    pub const GAP: f32 = space::INSET_HAIR;
    pub const OFFSET_Y: f32 = space::S1;
    pub const PAGE_H: f32 = 240.0;
    pub const PAGE_PAD_X: f32 = space::S3;
    pub const PAGE_PAD_Y: f32 = space::S2;
    pub const FADE_H: f32 = 28.0;
    pub const NOTE_PX: f32 = 11.0;
    pub const MAX_BLOCKS: usize = 12;
    pub const OPEN_MS: u64 = 450;
    pub const FOLLOW_MS: u64 = 40;
    pub const FOLLOW_WINDOW_MS: u64 = 400;
    pub const DRAG_SLOP: f32 = 5.0;
    pub const DROP_LINE_W: f32 = space::INSET_HAIR;
    pub const SCROLL_ZONE: f32 = space::S6;
    pub const SCROLL_STEP: f32 = space::S2;
    pub const MENU_W: f32 = 200.0;
}

/// Folder index page (`_目录.md`, `SUMMARY.md`) list & footer metrics (`indexview.rs`).
#[allow(dead_code)]
pub(crate) mod index_page {
    use super::{layout, space};

    // Sizes at a body of 18 px; `indexrow::reading_scale` makes them follow the reading size.
    pub const FOLDER_SIZE: f32 = 16.0;
    pub const FOLDER_LH: f32 = 24.0;
    pub const NOTE_SIZE: f32 = 16.0;
    pub const NOTE_LH: f32 = 24.0;
    pub const ROW_MIN_H: f32 = layout::CONTROL_H;
    pub const TWISTY_W: f32 = 22.0;
    pub const TWISTY_H: f32 = 22.0;
    pub const INDENT_HALF: f32 = 11.0;
    pub const GUIDE_W: f32 = 1.0;
    pub const INDENT_STEP: f32 = 23.0;
    pub const RAIL_HIT: f32 = 12.0;
    pub const ROW_GAP: f32 = 6.0;
    pub const ROW_PAD_R: f32 = space::S1;
    pub const ROW_PAD_Y: f32 = space::INSET_HAIR;
    pub const ROW_PAD_Y_BELOW: f32 = 5.0;
    pub const ROW_BORDER: f32 = 1.0;
    pub const FOLDER_ICON: f32 = 16.0;
    pub const TAG_PAD_X: f32 = 6.0;
    pub const COUNT_PAD_R: f32 = 6.0;
    pub const EXCERPT_HOVER_SIZE: f32 = 14.0;
    pub const EXCERPT_HOVER_LH: f32 = 20.0;
    pub const EXCERPT_HOVER_GAP: f32 = space::S3;
    pub const EXCERPT_BELOW_SIZE: f32 = 14.0;
    pub const EXCERPT_BELOW_LH: f32 = 21.0;
    pub const EXCERPT_BELOW_MT: f32 = 1.0;
    pub const UNLISTED_LABEL_TRACKING_EM: f32 = 0.04;
    pub const POPOVER_W: f32 = 320.0;
    pub const POPOVER_MAX_H: f32 = 240.0;
    pub const DROP_GAP_PX: f32 = 1.0;
    pub const BLOCK_EDIT_EST_H: f32 = 112.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontWeight, rgb, rgba};

    #[test]
    fn typography_and_grid_tokens_match_design_spec() {
        assert_eq!(typography::CHROME_XS.size, 11.0);
        assert_eq!(typography::CHROME_XS.line_height, 16.0);
        assert_eq!(typography::CHROME_XS.weight_strong, FontWeight::NORMAL);
        assert_eq!(typography::CHROME_SM.size, 12.0);
        assert_eq!(typography::CHROME_SM.line_height, 16.0);
        assert_eq!(typography::CHROME_SM.weight_strong, FontWeight::NORMAL);
        assert_eq!(typography::CHROME_MD.size, 13.0);
        assert_eq!(typography::CHROME_MD.line_height, 20.0);
        assert_eq!(typography::CHROME_MD.weight_strong, FontWeight::SEMIBOLD);
        assert_eq!(typography::CHROME_LG.size, 16.0);
        assert_eq!(typography::CHROME_LG.line_height, 24.0);
        assert_eq!(typography::CHROME_LG.weight, FontWeight::SEMIBOLD);
        assert_eq!(sidebar::HEADER_WEIGHT, FontWeight::NORMAL);
        assert_eq!(tabs::ACTIVE_WEIGHT, FontWeight::NORMAL);
        let tnum = tabular_nums();
        let [(tag, value)] = tnum.tag_value_list() else { panic!("one feature") };
        assert_eq!((tag.to_string().as_str(), *value), ("tnum", 1));

        for s in [space::S0, space::S1, space::S2, space::S3, space::S4, space::S5, space::S6] {
            assert_eq!(s % 4.0, 0.0);
        }
        assert_eq!(space::INSET_HAIR, 2.0);

        assert_eq!(radius::SM, 4.0);
        assert_eq!(radius::MD, 8.0);
        assert_eq!(radius::LG, 12.0);
        assert_eq!(radius::PILL, 999.0);
        assert_eq!(radius::concentric(radius::MD, space::S1), radius::SM);
        assert_eq!(radius::concentric(radius::LG, space::S2), radius::SM);
        assert_eq!(radius::concentric(radius::SM, space::S1), radius::SM);
    }

    #[test]
    fn elevation_enforces_one_depth_system_per_theme() {
        use elevation::{Elevation, depth};

        for level in [Elevation::L0, Elevation::L1, Elevation::L2, Elevation::L3] {
            for theme in [Theme::Light, Theme::Dark] {
                let spec = depth(level, theme);
                let has_border = spec.border_color.is_some() && spec.border_px > 0.0;
                let has_shadow = spec.shadow_color.is_some() && spec.shadow_blur > 0.0;
                assert_ne!(has_border, has_shadow, "{level:?} in {theme:?} must use border XOR shadow");
            }
        }

        let l1 = depth(Elevation::L1, Theme::Light);
        assert_eq!(l1.shadow_offset_y, 4.0);
        assert_eq!(l1.shadow_blur, 12.0);
        assert_eq!(l1.shadow_color, Some(Hsla::from(rgba(0x00000014))));

        let l2 = depth(Elevation::L2, Theme::Light);
        assert_eq!(l2.shadow_offset_y, 8.0);
        assert_eq!(l2.shadow_blur, 24.0);
        assert_eq!(l2.shadow_color, Some(Hsla::from(rgba(0x0000001f))));

        let l3 = depth(Elevation::L3, Theme::Light);
        assert_eq!(l3.shadow_offset_y, 16.0);
        assert_eq!(l3.shadow_blur, 40.0);
        assert_eq!(l3.shadow_color, Some(Hsla::from(rgba(0x0000002e))));

        let dark_l1 = depth(Elevation::L1, Theme::Dark);
        assert_eq!(dark_l1.border_px, 1.0);
        assert_eq!(dark_l1.border_color, Some(Hsla::from(rgb(0x3d4840))));
    }

    #[test]
    fn focus_indicators_are_light_and_concentric() {
        use focus::{Kind, geometry};
        // Buttons: 1 px, 2 px out, the radius grows by the outset.
        assert_eq!(geometry(radius::SM, Kind::Button), (2.0, 6.0, 1.0));
        // Rows keep their inset 2 px box; tabs and title bars a 2 px line.
        assert_eq!(geometry(radius::SM, Kind::Row), (0.0, 4.0, 2.0));
        assert_eq!(geometry(radius::SM, Kind::Line).2, 2.0);
        assert_eq!(layout::POPUP_GAP, space::S2);
        assert_eq!((editing_toolbar::TOP, editing_toolbar::CONTROL), (4.0, 28.0));
    }

    #[test]
    fn motion_tokens_respect_reduced_motion() {
        assert_eq!(motion::TAB_SWITCH_MS, 0);
        assert_eq!(motion::FAST_MS, 100);
        assert_eq!(motion::BASE_MS, 140);
        assert_eq!(motion::SLOW_MS, 180);
        assert_eq!(motion::effective_ms(motion::BASE_MS, false), 140);
        assert_eq!(motion::effective_ms(motion::BASE_MS, true), 0);
        assert_eq!(motion::effective_duration(motion::SLOW_MS, true), Duration::ZERO);
    }

    #[test]
    fn ui_font_candidates_prefer_pingfang_on_macos() {
        let def = crate::settings::Settings::default();
        let mac = ui_font_candidates(true, None, &def, true);
        assert_eq!(mac, vec!["PingFang SC", FAMILY_SANS_SC, ".SystemUIFont"]);
        let mac_no_pack = ui_font_candidates(true, None, &def, false);
        assert_eq!(mac_no_pack, vec!["PingFang SC", ".SystemUIFont"]);
        let win = ui_font_candidates(false, None, &def, true);
        assert_eq!(win[0], UI_WINDOWS_LATIN);
        assert_eq!(win[1], FAMILY_SANS_SC);
    }

    #[test]
    fn toast_tokens_use_calm_dark_surface_and_single_l1_depth() {
        let light = palette_for(Theme::Light);
        let dark = palette_for(Theme::Dark);
        assert_eq!(light.toast_bg, Hsla::from(rgb(0x292e2d)));
        assert_eq!(light.toast_fg, Hsla::from(rgb(0xfffefa)));
        assert_eq!(dark.toast_bg, Hsla::from(rgb(0x2e3632)));
        assert_eq!(dark.toast_fg, Hsla::from(rgb(0xdbe0d8)));

        let l1_light = elevation::depth(elevation::Elevation::L1, Theme::Light);
        assert_eq!(l1_light.border_color, None);
        assert!(l1_light.shadow_color.is_some());

        let l1_dark = elevation::depth(elevation::Elevation::L1, Theme::Dark);
        assert_eq!(l1_dark.border_color, Some(dark.line));
        assert_eq!(l1_dark.shadow_color, None);
        assert_eq!(elevation::z::TOAST, 20);
    }

    #[cfg(unix)]
    #[test]
    fn design_lint_checks_categories_skips_body_and_enforces_baseline() {
        use std::process::Command;

        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let script = manifest.join("../../scripts/design-lint.sh");
        assert!(script.is_file(), "missing {}", script.display());

        // Real repository check passes against committed baseline.
        let repo_run = Command::new("bash").arg(&script).output().expect("run design-lint.sh");
        assert!(
            repo_run.status.success(),
            "repo lint failed: {}\n{}",
            String::from_utf8_lossy(&repo_run.stdout),
            String::from_utf8_lossy(&repo_run.stderr)
        );

        let dir = std::env::temp_dir().join(format!("marklore-design-lint-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Chrome fixture hits all 6 categories; comment and #[cfg(test)] lines are ignored.
        std::fs::write(
            dir.join("sample_chrome.rs"),
            r#"
// rgb(0x112233) ignored comment
fn draw() {
    let c = rgb(0x112233);
    let f = "Microsoft YaHei";
    let d = div().rounded(px(6.0)).shadow(vec![BoxShadow {
        color: c,
        offset: point(px(0.0), px(5.0)),
        blur_radius: px(12.0),
        spread_radius: px(0.0),
        inset: false,
    }]);
    let _t = std::time::Duration::from_millis(150);
    let _ok = px(8.0);
    let _ = (f, d);
}
#[cfg(test)]
mod tests {
    fn ignored() { let _ = rgb(0xffffff); }
}
"#,
        )
        .unwrap();

        // Note-body module is excluded even if it contains literals.
        std::fs::write(
            dir.join("rawdraw.rs"),
            "fn body() { let _ = (rgb(0x111111), \"Consolas\", px(5.0)); }\n",
        )
        .unwrap();

        let base_ok = dir.join("base_ok.txt");
        std::fs::write(&base_ok, "total 6\n").unwrap();
        let pass = Command::new("bash")
            .arg(&script)
            .arg("--dir")
            .arg(&dir)
            .arg("--baseline")
            .arg(&base_ok)
            .output()
            .unwrap();
        assert!(
            pass.status.success(),
            "expected pass at baseline=6, got stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&pass.stdout),
            String::from_utf8_lossy(&pass.stderr)
        );
        let stdout = String::from_utf8_lossy(&pass.stdout);
        assert!(stdout.contains("[color]:"));
        assert!(stdout.contains("[font]:"));
        assert!(stdout.contains("[radius]:"));
        assert!(stdout.contains("[shadow]:"));
        assert!(stdout.contains("[duration]:"));
        assert!(stdout.contains("[off-grid]:"));
        assert!(stdout.contains("TOTAL: 6"));
        assert!(!stdout.contains("rawdraw.rs"));

        let base_low = dir.join("base_low.txt");
        std::fs::write(&base_low, "total 5\n").unwrap();
        let fail = Command::new("bash")
            .arg(&script)
            .arg("--dir")
            .arg(&dir)
            .arg("--baseline")
            .arg(&base_low)
            .output()
            .unwrap();
        assert!(!fail.status.success(), "expected exit 1 when total > baseline");

        let base_legacy = dir.join("base_legacy.txt");
        std::fs::write(&base_legacy, "total=6\n").unwrap();
        let legacy = Command::new("bash")
            .arg(&script)
            .arg("--dir")
            .arg(&dir)
            .arg("--baseline")
            .arg(&base_legacy)
            .output()
            .unwrap();
        assert!(!legacy.status.success(), "expected exit 1 for legacy total=<N> baseline");

        // A 2 px border outside shell_style.rs fails whatever the ratchet
        // says; an allowlisted site and a comment do not.
        std::fs::write(
            dir.join("imginsert.rs"),
            "fn zone() { div().border_2(); } // border_2()\n",
        )
        .unwrap();
        let allowed = Command::new("bash")
            .arg(&script)
            .arg("--dir")
            .arg(&dir)
            .arg("--baseline")
            .arg(&base_ok)
            .output()
            .unwrap();
        assert!(allowed.status.success(), "allowlisted border_2 must pass");
        std::fs::write(dir.join("popup.rs"), "fn ring() { div().border_2(); }\n").unwrap();
        // The tree rows were allowlisted until their rings moved onto `focus::ring`.
        std::fs::write(dir.join("tree.rs"), "fn row() { div().border_2(); }\n").unwrap();
        let ring = Command::new("bash")
            .arg(&script)
            .arg("--dir")
            .arg(&dir)
            .arg("--baseline")
            .arg(&base_ok)
            .output()
            .unwrap();
        assert!(!ring.status.success(), "expected exit 1 for a new border_2");
        let stderr = String::from_utf8_lossy(&ring.stderr);
        assert!(stderr.contains("popup.rs: [border-2]"), "{stderr}");
        assert!(stderr.contains("tree.rs: [border-2]"), "{stderr}");
        assert!(!stderr.contains("imginsert.rs"), "{stderr}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
