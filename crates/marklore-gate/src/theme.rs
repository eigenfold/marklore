//! Light and dark colour palettes matching the Electron app (`src/style.css`
//! and component stylesheets), plus runtime theme state and settings parsing.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Hsla, rgb, rgba};

use crate::textblock::TextStyle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

impl Theme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    /// Parses a stored setting string as `desktop/settings-schema.mjs`:
    /// `"dark"` -> `Dark`; anything else falls back to `Light`.
    pub fn from_setting(value: &str) -> Self {
        if value == "dark" {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Theme::Dark)
    }

    pub const fn toggle(self) -> Self {
        match self {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Light,
        }
    }
}

/// Integer sRGB blend matching CSS `color-mix(in srgb, a pct_a%, b)`.
const fn mix_srgb(a: u32, pct_a: u32, b: u32) -> u32 {
    let pct_b = 100 - pct_a;
    let ar = (a >> 16) & 0xff;
    let ag = (a >> 8) & 0xff;
    let ab = a & 0xff;
    let br = (b >> 16) & 0xff;
    let bg = (b >> 8) & 0xff;
    let bb = b & 0xff;
    let r = (ar * pct_a + br * pct_b + 50) / 100;
    let g = (ag * pct_a + bg * pct_b + 50) / 100;
    let bl = (ab * pct_a + bb * pct_b + 50) / 100;
    (r << 16) | (g << 8) | bl
}

const fn with_alpha(rgb_val: u32, alpha: u8) -> u32 {
    (rgb_val << 8) | (alpha as u32)
}

#[derive(Clone, Copy)]
pub struct GroupPalette {
    pub line: Hsla,
    pub fill: Hsla,
    pub fill_hover: Hsla,
    pub ink: Hsla,
}

impl GroupPalette {
    fn build(line_rgb: u32, fill_rgb: u32, ink_rgb: u32) -> Self {
        Self {
            line: rgb(line_rgb).into(),
            fill: rgb(fill_rgb).into(),
            fill_hover: rgb(mix_srgb(fill_rgb, 82, line_rgb)).into(),
            ink: rgb(ink_rgb).into(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg_rgb: u32,
    pub bg: Hsla,
    pub paper: Hsla,
    pub reading_paper: Hsla,
    pub reading_ink: Hsla,
    pub panel: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub accent: Hsla,
    #[allow(dead_code)]
    pub accent_hover: Hsla,
    #[allow(dead_code)]
    pub accent_soft: Hsla,
    /// A matched word in library search results (`.text-hit mark`): Electron's
    /// 22 % accent wash; dark mode uses 32 %, as 22 % reads faint on the dark panel.
    pub search_mark: Hsla,
    /// 28 % accent on paper: the header row and column of the table
    /// picker's preview.
    pub accent_mid: Hsla,
    /// Search result body hit text (`library-search.css .text-hit`): 82% ink / 18% muted.
    pub search_hit_fg: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    #[allow(dead_code)]
    pub danger_soft: Hsla,
    pub win_close_hover: Hsla,
    pub win_close_pressed: Hsla,
    pub win_close_fg: Hsla,
    pub selection: Hsla,
    pub inline_code_bg: Hsla,
    pub bq_bg: Hsla,
    pub table_border: Hsla,
    pub table_hover_border: Hsla,
    pub table_row_line: Hsla,
    pub table_row_hover: Hsla,
    pub table_header_bg: Hsla,
    pub code_paper: Hsla,
    pub code_ink: Hsla,
    pub code_border: Hsla,
    pub code_toolbar_bg: Hsla,
    pub code_toolbar_fg: Hsla,
    pub code_toolbar_line: Hsla,
    pub code_toolbar_hover_bg: Hsla,
    pub code_toolbar_press_bg: Hsla,
    pub code_toolbar_active_fg: Hsla,
    pub code_toolbar_lang_hover_fg: Hsla,
    pub code_toolbar_copied_fg: Hsla,
    pub code_toolbar_field_bg: Hsla,
    pub code_toolbar_field_border: Hsla,
    pub hr: Hsla,
    pub find_match: Hsla,
    pub find_current: Hsla,
    pub find_no_results_border: Hsla,
    pub find_toggle_bg: Hsla,
    pub find_toggle_border: Hsla,
    pub tab_active: Hsla,
    pub tab_inactive: Hsla,
    pub tab_inactive_hover: Hsla,
    #[allow(dead_code)]
    pub tab_shadow: Hsla,
    pub toast_bg: Hsla,
    pub toast_fg: Hsla,
    #[allow(dead_code)]
    pub sidebar_shadow: Hsla,
    pub scrim: Hsla,
    pub shadow_popup: Hsla,
    #[allow(dead_code)]
    pub shadow_dialog: Hsla,
    pub shadow_l1: Hsla,
    pub shadow_l2: Hsla,
    pub shadow_l3: Hsla,
    pub primary_hover: Hsla,
    pub image_card_bg: Hsla,
    pub image_loading_bg: Hsla,
    pub task_box_bg: Hsla,
    pub task_box_border: Hsla,
    pub task_check_ink: Hsla,
    pub backlink_badge_bg: Hsla,
    pub backlink_badge_hover_bg: Hsla,
    pub backlink_badge_fg: Hsla,
    pub backlink_badge_missing_border: Hsla,
    pub backlink_hit_bg: Hsla,
    pub backlink_snippet_fg: Hsla,
    pub broken_link_fg: Hsla,
    pub broken_link_underline: Hsla,
    pub tab_groups: [GroupPalette; 6],
}

impl Palette {
    pub fn group(&self, color: crate::tabgroups::GroupColor) -> GroupPalette {
        self.tab_groups[color.index()]
    }
    #[allow(clippy::too_many_arguments)]
    fn build(
        bg_rgb: u32,
        paper_rgb: u32,
        reading_paper_rgb: u32,
        reading_ink_rgb: u32,
        panel_rgb: u32,
        ink_rgb: u32,
        muted_rgb: u32,
        line_rgb: u32,
        accent_rgb: u32,
        accent_hover_rgb: u32,
        hover_rgb: u32,
        pressed_rgb: u32,
        danger_rgb: u32,
        danger_hover_rgb: u32,
        danger_soft_rgba: u32,
        tab_active_rgb: u32,
        tab_inactive_rgb: u32,
        tab_inactive_hover_rgb: u32,
        toast_bg_rgb: u32,
        toast_fg_rgb: u32,
        scrim_rgba: u32,
        image_loading_rgba: u32,
        task_box_bg_rgb: u32,
        task_box_border_rgb: u32,
        task_check_ink_rgb: u32,
        tab_groups: [GroupPalette; 6],
    ) -> Self {
        let accent_hover: Hsla = rgb(accent_hover_rgb).into();
        Self {
            bg_rgb,
            bg: rgb(bg_rgb).into(),
            paper: rgb(paper_rgb).into(),
            reading_paper: rgb(reading_paper_rgb).into(),
            reading_ink: rgb(reading_ink_rgb).into(),
            panel: rgb(panel_rgb).into(),
            ink: rgb(ink_rgb).into(),
            muted: rgb(muted_rgb).into(),
            line: rgb(line_rgb).into(),
            accent: rgb(accent_rgb).into(),
            accent_hover,
            accent_soft: rgba(with_alpha(accent_rgb, 0x24)).into(),
            search_mark: rgba(with_alpha(accent_rgb, 0x38)).into(),
            accent_mid: rgb(mix_srgb(accent_rgb, 28, paper_rgb)).into(),
            search_hit_fg: rgb(mix_srgb(ink_rgb, 82, muted_rgb)).into(),
            hover: rgb(hover_rgb).into(),
            pressed: rgb(pressed_rgb).into(),
            danger: rgb(danger_rgb).into(),
            danger_hover: rgb(danger_hover_rgb).into(),
            danger_soft: rgba(danger_soft_rgba).into(),
            win_close_hover: rgb(0xc42b1c).into(),
            win_close_pressed: rgb(0xb3261a).into(),
            win_close_fg: rgb(0xffffff).into(),
            selection: rgba(with_alpha(accent_rgb, 0x3d)).into(),
            inline_code_bg: rgb(mix_srgb(ink_rgb, 8, reading_paper_rgb)).into(),
            bq_bg: rgba(with_alpha(accent_rgb, 0x12)).into(),
            table_border: rgba(with_alpha(line_rgb, 0xbf)).into(),
            table_hover_border: crate::motion::mix_color(rgb(line_rgb).into(), rgb(accent_rgb).into(), 0.28),
            table_row_line: rgba(with_alpha(line_rgb, 0xa6)).into(),
            table_row_hover: crate::motion::mix_color(rgb(reading_paper_rgb).into(), rgb(accent_rgb).into(), 0.06),
            table_header_bg: rgb(mix_srgb(accent_rgb, 5, reading_paper_rgb)).into(),
            code_paper: rgb(0x1e1e1e).into(),
            code_ink: rgb(0xd4d4d4).into(),
            code_border: rgba(with_alpha(reading_ink_rgb, 0x1a)).into(),
            code_toolbar_bg: rgb(0x252526).into(),
            code_toolbar_fg: rgb(0xbcbcbc).into(),
            code_toolbar_line: rgba(0xffffff12).into(),
            code_toolbar_hover_bg: rgba(0xffffff14).into(),
            code_toolbar_press_bg: rgba(0xffffff22).into(),
            code_toolbar_active_fg: rgb(0xffffff).into(),
            code_toolbar_lang_hover_fg: rgb(0xe6e6e6).into(),
            code_toolbar_copied_fg: rgb(0xb5cea8).into(),
            code_toolbar_field_bg: rgb(0x1b1b1c).into(),
            code_toolbar_field_border: crate::motion::mix_color(rgba(0xffffff30).into(), rgb(accent_rgb).into(), 0.60),
            hr: rgba(with_alpha(reading_ink_rgb, 0x1f)).into(),
            find_match: rgba(0xe5b93a61).into(),
            find_current: rgba(0xe58a1fb3).into(),
            find_no_results_border: rgb(mix_srgb(danger_rgb, 55, line_rgb)).into(),
            find_toggle_bg: rgba(with_alpha(accent_rgb, 0x29)).into(),
            find_toggle_border: rgba(with_alpha(accent_rgb, 0x73)).into(),
            tab_active: rgb(tab_active_rgb).into(),
            tab_inactive: rgb(tab_inactive_rgb).into(),
            tab_inactive_hover: rgb(tab_inactive_hover_rgb).into(),
            // tab-bar.css active tab: ink at 18% over the strip.
            tab_shadow: Hsla::from(rgb(ink_rgb)).opacity(0.18),
            toast_bg: rgb(toast_bg_rgb).into(),
            toast_fg: rgb(toast_fg_rgb).into(),
            // layout.css narrow #sidebar: #0001 in either theme.
            sidebar_shadow: rgba(0x00000011).into(),
            scrim: rgba(scrim_rgba).into(),
            shadow_popup: rgba(0x00000022).into(),
            shadow_dialog: rgba(0x00000028).into(),
            shadow_l1: rgba(0x00000014).into(),
            shadow_l2: rgba(0x0000001f).into(),
            shadow_l3: rgba(0x0000002e).into(),
            primary_hover: accent_hover,
            image_card_bg: rgba(with_alpha(paper_rgb, 0x80)).into(),
            image_loading_bg: rgba(image_loading_rgba).into(),
            task_box_bg: rgb(task_box_bg_rgb).into(),
            task_box_border: rgb(task_box_border_rgb).into(),
            task_check_ink: rgb(task_check_ink_rgb).into(),
            backlink_badge_bg: rgba(with_alpha(accent_rgb, 0x14)).into(),
            backlink_badge_hover_bg: rgba(with_alpha(accent_rgb, 0x29)).into(),
            backlink_badge_fg: rgb(mix_srgb(accent_rgb, 80, muted_rgb)).into(),
            backlink_badge_missing_border: rgba(with_alpha(accent_rgb, 0x59)).into(),
            backlink_hit_bg: rgba(with_alpha(accent_rgb, 0x2e)).into(),
            backlink_snippet_fg: rgb(mix_srgb(ink_rgb, 82, muted_rgb)).into(),
            broken_link_fg: rgb(mix_srgb(danger_rgb, 55, ink_rgb)).into(),
            broken_link_underline: rgba(with_alpha(danger_rgb, 0xb3)).into(),
            tab_groups,
        }
    }
}

static LIGHT: LazyLock<Palette> = LazyLock::new(|| {
    Palette::build(
        0xf6f5f1, // --bg
        0xfffefa, // --paper
        0xf5f4f0, // --reading-paper
        0x242424, // --reading-ink
        0xeeede7, // --panel
        0x292e2d, // --ink
        0x68716e, // --muted
        0xdcded6, // --line
        0x246d5d, // --accent
        0x1e5c4e, // --accent-hover
        0xe3e9df, // --hover
        0xd5dfd0, // --pressed
        0xa63b31, // --danger
        0x8e3128, // --danger-hover
        0xa63b311a, // --danger-soft
        0xfffefa, // --tab-active
        0xe4e3de, // --tab-inactive
        0xdcdcd6, // --tab-inactive-hover
        0x292e2d, // --toast-bg
        0xfffefa, // --toast-fg
        0x0000005c, // --scrim
        0x00000008,
        0xffffff,
        0x767676,
        0xffffff,
        [
            GroupPalette::build(0x3f7d6c, 0xcfe3d9, 0x245847),
            GroupPalette::build(0x5a7ea8, 0xd4dfee, 0x32527a),
            GroupPalette::build(0xb08532, 0xead9b2, 0x6e5216),
            GroupPalette::build(0xb06a72, 0xecd0d3, 0x7a3c45),
            GroupPalette::build(0x8471a8, 0xdcd3ee, 0x554379),
            GroupPalette::build(0x7d827f, 0xd9d9d3, 0x4a4f4c),
        ],
    )
});

static DARK: LazyLock<Palette> = LazyLock::new(|| {
    let paper = 0x242a27;
    let ink = 0xdbe0d8;
    let accent = 0x9ed1b7;
    let danger = 0xf8aaa0;
    let reading_ink = 0xd3d0ca;
    let mut p = Palette::build(
        0x202523, // --bg
        paper,    // --paper
        0x242428, // --reading-paper
        reading_ink,
        0x1b211e, // --panel
        ink,      // --ink
        0xa5b3a9, // --muted
        0x3d4840, // --line
        accent,   // --accent
        0x8ac4a7, // --accent-hover
        0x344338, // --hover
        0x2b382f, // --pressed
        danger,   // --danger
        0xe5958a, // --danger-hover
        0xf8aaa01f, // --danger-soft
        0x2e3632, // --tab-active
        0x232926, // --tab-inactive
        0x2b332f, // --tab-inactive-hover
        0x2e3632, // --toast-bg
        0xdbe0d8, // --toast-fg
        0x00000085, // --scrim
        with_alpha(reading_ink, 0x0a),
        0x202523,
        0xa5b3a9,
        paper,
        [
            GroupPalette::build(0x7fb8a5, 0x2b3c36, 0x94c8b6),
            GroupPalette::build(0x8aa8cf, 0x2c3542, 0xa2bbdd),
            GroupPalette::build(0xd4b06a, 0x3d3626, 0xd9bf86),
            GroupPalette::build(0xd49aa1, 0x412f34, 0xdeadb3),
            GroupPalette::build(0xab9ad0, 0x353044, 0xbdb0dd),
            GroupPalette::build(0xa3a9a5, 0x343937, 0xbcc2be),
        ],
    );
    p.search_mark = rgba(with_alpha(accent, 0x52)).into();
    p.win_close_pressed = rgb(0x9e2116).into();
    p
});

/// The active theme: one for the process, or one per thread in this crate's unit tests,
/// which run in parallel and must not see each other's `theme::set`.
#[inline]
fn with_current<R>(f: impl FnOnce(&AtomicU8) -> R) -> R {
    #[cfg(not(test))]
    {
        static CURRENT: AtomicU8 = AtomicU8::new(0);
        f(&CURRENT)
    }
    #[cfg(test)]
    {
        thread_local! {
            static CURRENT: AtomicU8 = const { AtomicU8::new(0) };
        }
        CURRENT.with(f)
    }
}

pub fn current() -> Theme {
    if with_current(|active| active.load(Ordering::Acquire)) == 1 {
        Theme::Dark
    } else {
        Theme::Light
    }
}

pub fn set(theme: Theme) {
    with_current(|active| active.store(if theme.is_dark() { 1 } else { 0 }, Ordering::Release));
}

pub fn palette() -> &'static Palette {
    palette_for(current())
}

#[derive(Clone, Copy)]
pub(crate) struct ChromeColors {
    pub panel: Hsla,
    pub paper: Hsla,
    pub line: Hsla,
}

pub(crate) fn chrome(window: &mut gpui::Window, cx: &mut gpui::App) -> ChromeColors {
    let weight = chrome_progress("chrome-theme", window, cx);
    let light = palette_for(Theme::Light);
    let dark = palette_for(Theme::Dark);
    let mix = |a, b| crate::motion::mix_color(a, b, weight);
    ChromeColors { panel: mix(light.panel, dark.panel), paper: mix(light.paper, dark.paper), line: mix(light.line, dark.line) }
}

fn chrome_progress(id: &'static str, window: &mut gpui::Window, cx: &mut gpui::App) -> f32 {
    crate::motion::progress(id, current().is_dark(),
        (crate::shell_style::motion::BASE, crate::motion::EASE), window, cx)
}

/// The editing surfaces share the shell's theme timing, with their own view IDs
/// so each cached view requests its frames while its colours are changing.
pub(crate) fn chrome_surface(
    id: &'static str,
    fill: impl Fn(&Palette) -> Hsla,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> (Hsla, Hsla) {
    let weight = chrome_progress(id, window, cx);
    if weight == 0.0 || weight == 1.0 {
        let p = palette_for(if weight == 1.0 { Theme::Dark } else { Theme::Light });
        return (fill(p), p.line);
    }
    let light = palette_for(Theme::Light);
    let dark = palette_for(Theme::Dark);
    let mix = crate::motion::mix_color;
    (mix(fill(light), fill(dark), weight), mix(light.line, dark.line, weight))
}

pub fn palette_for(theme: Theme) -> &'static Palette {
    match theme {
        Theme::Light => &LIGHT,
        Theme::Dark => &DARK,
    }
}

/// Two-tone colors of the Marklore brand mark (`src/folio.svg`: tile, book/mug).
pub fn brand_logo_colors() -> (Hsla, Hsla) {
    (rgb(0x285e50).into(), rgb(0xf5f1e5).into())
}

pub fn apply_to_text_style(style: &mut TextStyle, p: &Palette) {
    style.color = p.reading_ink;
    style.muted = p.muted;
    style.link = p.accent;
    style.code_bg = p.inline_code_bg;
    style.caret = p.accent;
    style.selection = p.selection;
}

pub fn apply_window_theme(theme: Theme, cx: &gpui::App) {
    #[cfg(windows)]
    {
        let p = palette_for(theme);
        gpui_fast_windows::window_theme::set(theme.is_dark(), p.bg_rgb);
    }
    #[cfg(target_os = "macos")]
    {
        let appearance = if theme.is_dark() {
            gpui::WindowAppearance::Dark
        } else {
            gpui::WindowAppearance::Light
        };
        cx.set_window_appearance(Some(appearance));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = theme;
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_theme_setting(contents: &str) -> Theme {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("theme=") {
            return Theme::from_setting(val.trim());
        }
    }
    Theme::Light
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_entries_match_electron_css_and_differ_between_themes() {
        let l = palette_for(Theme::Light);
        let d = palette_for(Theme::Dark);

        assert_eq!(l.bg_rgb, 0xf6f5f1);
        assert_eq!(d.bg_rgb, 0x202523);
        assert_eq!(l.paper, Hsla::from(rgb(0xfffefa)));
        assert_eq!(d.paper, Hsla::from(rgb(0x242a27)));
        assert_eq!(l.reading_paper, Hsla::from(rgb(0xf5f4f0)));
        assert_eq!(d.reading_paper, Hsla::from(rgb(0x242428)));
        assert_eq!(l.reading_ink, Hsla::from(rgb(0x242424)));
        assert_eq!(d.reading_ink, Hsla::from(rgb(0xd3d0ca)));
        assert_eq!(l.panel, Hsla::from(rgb(0xeeede7)));
        assert_eq!(d.panel, Hsla::from(rgb(0x1b211e)));
        assert_eq!(l.ink, Hsla::from(rgb(0x292e2d)));
        assert_eq!(d.ink, Hsla::from(rgb(0xdbe0d8)));
        assert_eq!(l.muted, Hsla::from(rgb(0x68716e)));
        assert_eq!(d.muted, Hsla::from(rgb(0xa5b3a9)));
        assert_eq!(l.line, Hsla::from(rgb(0xdcded6)));
        assert_eq!(d.line, Hsla::from(rgb(0x3d4840)));
        assert_eq!(l.accent, Hsla::from(rgb(0x246d5d)));
        assert_eq!(d.accent, Hsla::from(rgb(0x9ed1b7)));
        assert_eq!(l.hover, Hsla::from(rgb(0xe3e9df)));
        assert_eq!(d.hover, Hsla::from(rgb(0x344338)));
        assert_eq!(l.danger, Hsla::from(rgb(0xa63b31)));
        assert_eq!(d.danger, Hsla::from(rgb(0xf8aaa0)));
        assert_eq!(l.selection, Hsla::from(rgba(0x246d5d3d)));
        assert_eq!(d.selection, Hsla::from(rgba(0x9ed1b73d)));
        assert_eq!(l.inline_code_bg, Hsla::from(rgb(0xe5e4e0)));
        assert_eq!(d.inline_code_bg, Hsla::from(rgb(0x333336)));
        assert_eq!(l.tab_active, Hsla::from(rgb(0xfffefa)));
        assert_eq!(d.tab_active, Hsla::from(rgb(0x2e3632)));
        assert_eq!(l.tab_inactive, Hsla::from(rgb(0xe4e3de)));
        assert_eq!(d.tab_inactive, Hsla::from(rgb(0x232926)));
        assert_eq!(l.tab_inactive_hover, Hsla::from(rgb(0xdcdcd6)));
        assert_eq!(d.tab_inactive_hover, Hsla::from(rgb(0x2b332f)));

        // Every theme-sensitive entry differs between light and dark.
        assert_ne!(l.bg, d.bg);
        assert_ne!(l.paper, d.paper);
        assert_ne!(l.reading_paper, d.reading_paper);
        assert_ne!(l.reading_ink, d.reading_ink);
        assert_ne!(l.panel, d.panel);
        assert_ne!(l.ink, d.ink);
        assert_ne!(l.muted, d.muted);
        assert_ne!(l.line, d.line);
        assert_ne!(l.accent, d.accent);
        assert_ne!(l.accent_hover, d.accent_hover);
        assert_ne!(l.accent_soft, d.accent_soft);
        assert_ne!(l.hover, d.hover);
        assert_ne!(l.pressed, d.pressed);
        assert_ne!(l.danger, d.danger);
        assert_ne!(l.danger_soft, d.danger_soft);
        assert_ne!(l.toast_bg, d.toast_bg);
        assert_ne!(l.toast_fg, d.toast_fg);
        assert_ne!(l.scrim, d.scrim);
        assert_ne!(l.selection, d.selection);
        assert_ne!(l.inline_code_bg, d.inline_code_bg);
        assert_ne!(l.bq_bg, d.bq_bg);
        assert_ne!(l.table_border, d.table_border);
        assert_ne!(l.table_row_line, d.table_row_line);
        assert_ne!(l.table_header_bg, d.table_header_bg);
        assert_ne!(l.code_border, d.code_border);
        assert_ne!(l.hr, d.hr);
        assert_ne!(l.find_no_results_border, d.find_no_results_border);
        assert_ne!(l.find_toggle_bg, d.find_toggle_bg);
        assert_ne!(l.find_toggle_border, d.find_toggle_border);
        assert_ne!(l.tab_active, d.tab_active);
        assert_ne!(l.tab_inactive, d.tab_inactive);
        assert_ne!(l.tab_inactive_hover, d.tab_inactive_hover);
        assert_ne!(l.primary_hover, d.primary_hover);
        assert_ne!(l.danger_hover, d.danger_hover);
        assert_ne!(l.image_card_bg, d.image_card_bg);
        assert_ne!(l.image_loading_bg, d.image_loading_bg);
        assert_ne!(l.task_box_bg, d.task_box_bg);
        assert_ne!(l.task_box_border, d.task_box_border);
        assert_ne!(l.task_check_ink, d.task_check_ink);
        assert_ne!(l.backlink_badge_bg, d.backlink_badge_bg);
        assert_ne!(l.backlink_badge_fg, d.backlink_badge_fg);
        assert_ne!(l.backlink_hit_bg, d.backlink_hit_bg);
        assert_ne!(l.broken_link_fg, d.broken_link_fg);
        assert_ne!(l.broken_link_underline, d.broken_link_underline);

        // Code block card stays dark in both themes, matching Electron `code-blocks.css`.
        assert_eq!(l.code_paper, d.code_paper);
        assert_eq!(l.code_ink, d.code_ink);
        assert_eq!(l.code_toolbar_bg, d.code_toolbar_bg);
    }

    #[test]
    fn unknown_theme_setting_falls_back_to_light() {
        assert_eq!(parse_theme_setting("theme=dark\n"), Theme::Dark);
        assert_eq!(parse_theme_setting("zoom=120\ntheme=dark\n"), Theme::Dark);
        assert_eq!(parse_theme_setting("theme=light\n"), Theme::Light);
        assert_eq!(parse_theme_setting("theme=auto\n"), Theme::Light);
        assert_eq!(parse_theme_setting("theme=system\n"), Theme::Light);
        assert_eq!(parse_theme_setting("theme=DARK\n"), Theme::Light);
        assert_eq!(parse_theme_setting("theme=sepia\n"), Theme::Light);
        assert_eq!(parse_theme_setting("theme=\n"), Theme::Light);
        assert_eq!(parse_theme_setting("zoom=100\n"), Theme::Light);
        assert_eq!(parse_theme_setting(""), Theme::Light);
    }

    #[test]
    fn chrome_design_tokens_match_spec_for_both_themes() {
        let l = palette_for(Theme::Light);
        let d = palette_for(Theme::Dark);

        assert_eq!(l.bg, Hsla::from(rgb(0xf6f5f1)));
        assert_eq!(d.bg, Hsla::from(rgb(0x202523)));
        assert_eq!(l.paper, Hsla::from(rgb(0xfffefa)));
        assert_eq!(d.paper, Hsla::from(rgb(0x242a27)));
        assert_eq!(l.panel, Hsla::from(rgb(0xeeede7)));
        assert_eq!(d.panel, Hsla::from(rgb(0x1b211e)));
        assert_eq!(l.ink, Hsla::from(rgb(0x292e2d)));
        assert_eq!(d.ink, Hsla::from(rgb(0xdbe0d8)));
        assert_eq!(l.muted, Hsla::from(rgb(0x68716e)));
        assert_eq!(d.muted, Hsla::from(rgb(0xa5b3a9)));
        assert_eq!(l.line, Hsla::from(rgb(0xdcded6)));
        assert_eq!(d.line, Hsla::from(rgb(0x3d4840)));
        assert_eq!(l.accent, Hsla::from(rgb(0x246d5d)));
        assert_eq!(d.accent, Hsla::from(rgb(0x9ed1b7)));
        assert_eq!(l.accent_hover, Hsla::from(rgb(0x1e5c4e)));
        assert_eq!(d.accent_hover, Hsla::from(rgb(0x8ac4a7)));
        assert_eq!(l.accent_soft, Hsla::from(rgba(0x246d5d24)));
        assert_eq!(d.accent_soft, Hsla::from(rgba(0x9ed1b724)));
        assert_eq!(l.search_mark, Hsla::from(rgba(0x246d5d38)));
        assert_eq!(d.search_mark, Hsla::from(rgba(0x9ed1b752)));
        assert_eq!(l.hover, Hsla::from(rgb(0xe3e9df)));
        assert_eq!(d.hover, Hsla::from(rgb(0x344338)));
        assert_eq!(l.pressed, Hsla::from(rgb(0xd5dfd0)));
        assert_eq!(d.pressed, Hsla::from(rgb(0x2b382f)));
        assert_eq!(l.danger, Hsla::from(rgb(0xa63b31)));
        assert_eq!(d.danger, Hsla::from(rgb(0xf8aaa0)));
        assert_eq!(l.danger_hover, Hsla::from(rgb(0x8e3128)));
        assert_eq!(d.danger_hover, Hsla::from(rgb(0xe5958a)));
        assert_eq!(l.danger_soft, Hsla::from(rgba(0xa63b311a)));
        assert_eq!(d.danger_soft, Hsla::from(rgba(0xf8aaa01f)));
        assert_eq!(l.win_close_hover, Hsla::from(rgb(0xc42b1c)));
        assert_eq!(d.win_close_hover, Hsla::from(rgb(0xc42b1c)));
        assert_eq!(l.win_close_pressed, Hsla::from(rgb(0xb3261a)));
        assert_eq!(d.win_close_pressed, Hsla::from(rgb(0x9e2116)));
        assert_eq!(l.win_close_fg, Hsla::from(rgb(0xffffff)));
        assert_eq!(d.win_close_fg, Hsla::from(rgb(0xffffff)));
        assert_eq!(l.tab_active, Hsla::from(rgb(0xfffefa)));
        assert_eq!(d.tab_active, Hsla::from(rgb(0x2e3632)));
        assert_eq!(l.tab_inactive, Hsla::from(rgb(0xe4e3de)));
        assert_eq!(d.tab_inactive, Hsla::from(rgb(0x232926)));
        assert_eq!(l.tab_inactive_hover, Hsla::from(rgb(0xdcdcd6)));
        assert_eq!(d.tab_inactive_hover, Hsla::from(rgb(0x2b332f)));
        assert_eq!(l.toast_bg, Hsla::from(rgb(0x292e2d)));
        assert_eq!(d.toast_bg, Hsla::from(rgb(0x2e3632)));
        assert_eq!(l.toast_fg, Hsla::from(rgb(0xfffefa)));
        assert_eq!(d.toast_fg, Hsla::from(rgb(0xdbe0d8)));
        assert_eq!(l.scrim, Hsla::from(rgba(0x0000005c)));
        assert_eq!(d.scrim, Hsla::from(rgba(0x00000085)));
        assert_eq!(l.shadow_l1, Hsla::from(rgba(0x00000014)));
        assert_eq!(l.shadow_l2, Hsla::from(rgba(0x0000001f)));
        assert_eq!(l.shadow_l3, Hsla::from(rgba(0x0000002e)));
    }
}

/// Syntax highlighting palette matching Electron `src/code-blocks.css` (dark
/// code card surface in both light and dark themes).
#[derive(Clone, Copy)]
pub struct CodeHighlightPalette {
    pub caret: Hsla,
    pub selection: Hsla,
    pub keyword: u32,
    pub string: u32,
    pub number: u32,
    pub function: u32,
    pub comment: u32,
    pub attr: u32,
    pub diff_add: u32,
    pub diff_del: u32,
    pub diff_hunk: u32,
    pub diff_meta: u32,
    pub diff_add_bg: Hsla,
    pub diff_del_bg: Hsla,
    pub diff_hunk_bg: Hsla,
}

static CODE_HIGHLIGHT: LazyLock<CodeHighlightPalette> = LazyLock::new(|| CodeHighlightPalette {
    caret: rgb(0xd4d4d4).into(),
    selection: rgba(0x264f78aa).into(),
    keyword: 0xc586c0,
    string: 0xce9178,
    number: 0xb5cea8,
    function: 0xdcdcaa,
    comment: 0x8fae7e,
    attr: 0x9cdcfe,
    diff_add: 0xd7e8cf,
    diff_del: 0xf0d2cd,
    diff_hunk: 0x8fb4c9,
    diff_meta: 0x9a9a9a,
    diff_add_bg: rgba(0x57ab5a2b).into(),
    diff_del_bg: rgba(0xf0625629).into(),
    diff_hunk_bg: rgba(0xffffff0a).into(),
});

pub fn code_highlight() -> &'static CodeHighlightPalette {
    &CODE_HIGHLIGHT
}

/// Selection bubble palette matching Electron `src/selection-tools.css`.
#[derive(Clone, Copy)]
pub struct BubblePalette {
    pub bg: Hsla,
    pub ink: Hsla,
    pub border: Hsla,
    pub hover: Hsla,
    #[allow(dead_code)]
    pub shadow: Hsla,
}

pub fn bubble_palette_for(theme: Theme) -> BubblePalette {
    let p = palette_for(theme);
    BubblePalette {
        bg: p.paper,
        ink: p.ink,
        border: p.line,
        hover: p.hover,
        shadow: p.shadow_popup,
    }
}

pub fn bubble_palette() -> BubblePalette {
    bubble_palette_for(current())
}

#[cfg(test)]
mod code_bubble_palette_tests {
    use super::*;

    #[test]
    fn code_and_bubble_palettes_match_electron_css() {
        let hl = code_highlight();
        assert_eq!(hl.keyword, 0xc586c0);
        assert_eq!(hl.string, 0xce9178);
        assert_eq!(hl.number, 0xb5cea8);
        assert_eq!(hl.function, 0xdcdcaa);
        assert_eq!(hl.comment, 0x8fae7e);
        assert_eq!(hl.attr, 0x9cdcfe);
        assert_eq!(hl.diff_add, 0xd7e8cf);
        assert_eq!(hl.diff_del, 0xf0d2cd);
        assert_eq!(hl.diff_hunk, 0x8fb4c9);
        assert_eq!(hl.diff_meta, 0x9a9a9a);
        assert_eq!(hl.diff_add_bg, Hsla::from(rgba(0x57ab5a2b)));
        assert_eq!(hl.diff_del_bg, Hsla::from(rgba(0xf0625629)));
        assert_eq!(hl.diff_hunk_bg, Hsla::from(rgba(0xffffff0a)));

        let l = bubble_palette_for(Theme::Light);
        let d = bubble_palette_for(Theme::Dark);
        assert_ne!(l.bg, d.bg);
        assert_ne!(l.ink, d.ink);
        assert_ne!(l.border, d.border);
        assert_ne!(l.hover, d.hover);
    }
}

/// Properties card palette entries matching Electron `src/style.css` and
/// `src/rich/rich.css` (`fm-pill`, `fm-input`, `fm-check`).
#[derive(Clone, Copy)]
pub struct PropsCardPalette {
    pub pill_bg: Hsla,
    pub pill_fg: Hsla,
    pub input_border: Hsla,
    pub check_ink: Hsla,
}

static PROPS_LIGHT: LazyLock<PropsCardPalette> = LazyLock::new(|| PropsCardPalette {
    pill_bg: rgba(with_alpha(0x246d5d, 0x21)).into(),
    pill_fg: rgb(mix_srgb(0x246d5d, 70, 0x292e2d)).into(),
    input_border: rgb(mix_srgb(0x246d5d, 55, 0xdcded6)).into(),
    check_ink: rgb(0xffffff).into(),
});

static PROPS_DARK: LazyLock<PropsCardPalette> = LazyLock::new(|| PropsCardPalette {
    pill_bg: rgba(with_alpha(0x9ed1b7, 0x21)).into(),
    pill_fg: rgb(mix_srgb(0x9ed1b7, 70, 0xdbe0d8)).into(),
    input_border: rgb(mix_srgb(0x9ed1b7, 55, 0x3d4840)).into(),
    check_ink: rgb(0x242a27).into(),
});

pub fn props_card_for(theme: Theme) -> &'static PropsCardPalette {
    match theme {
        Theme::Light => &PROPS_LIGHT,
        Theme::Dark => &PROPS_DARK,
    }
}

pub fn props_card() -> &'static PropsCardPalette {
    props_card_for(current())
}

#[cfg(test)]
mod props_card_tests {
    use super::*;

    #[test]
    fn props_card_palette_matches_css_and_differs_between_themes() {
        let l = props_card_for(Theme::Light);
        let d = props_card_for(Theme::Dark);
        assert_ne!(l.pill_bg, d.pill_bg);
        assert_ne!(l.pill_fg, d.pill_fg);
        assert_ne!(l.input_border, d.input_border);
        assert_ne!(l.check_ink, d.check_ink);
    }
}

/// Full-pane file drop overlay palette matching Electron `src/layout.css` (`body.file-drop::after`).
#[derive(Clone, Copy)]
pub struct DropOverlayPalette {
    pub bg: Hsla,
    pub border: Hsla,
    pub text: Hsla,
}

static DROP_OVERLAY_LIGHT: LazyLock<DropOverlayPalette> = LazyLock::new(|| DropOverlayPalette {
    bg: rgba(with_alpha(0xfffefa, 0xeb)).into(),
    border: rgb(0x246d5d).into(),
    text: rgb(0x246d5d).into(),
});

static DROP_OVERLAY_DARK: LazyLock<DropOverlayPalette> = LazyLock::new(|| DropOverlayPalette {
    bg: rgba(with_alpha(0x242a27, 0xeb)).into(),
    border: rgb(0x9ed1b7).into(),
    text: rgb(0x9ed1b7).into(),
});

pub fn drop_overlay_for(theme: Theme) -> &'static DropOverlayPalette {
    match theme {
        Theme::Light => &DROP_OVERLAY_LIGHT,
        Theme::Dark => &DROP_OVERLAY_DARK,
    }
}

pub fn drop_overlay() -> &'static DropOverlayPalette {
    drop_overlay_for(current())
}

#[cfg(test)]
mod drop_overlay_tests {
    use super::*;

    #[test]
    fn drop_overlay_palette_matches_css_and_differs_between_themes() {
        let l = drop_overlay_for(Theme::Light);
        let d = drop_overlay_for(Theme::Dark);
        assert_ne!(l.bg, d.bg);
        assert_ne!(l.border, d.border);
        assert_ne!(l.text, d.text);
        assert!((l.bg.a - 0xeb as f32 / 255.0).abs() < 0.01);
        assert!((d.bg.a - 0xeb as f32 / 255.0).abs() < 0.01);
    }
}

/// AI proposal bar and review mark palette derived strictly from `DESIGN.md` §3
/// semantic roles: `diff-add` for additions/accepted, `diff-del` for deletions/rejected
/// (a green and a red of their own, so `accent` keeps meaning "interactive / here"),
/// `accent` for pressed controls, `panel`/`line`/`muted` for docked bar, dividers,
/// mixed and dropped states.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct ProposalPalette {
    pub bar_bg: Hsla,
    pub bar_border: Hsla,
    pub pressed_bg: Hsla,
    pub pressed_border: Hsla,
    pub segment_bg: Hsla,
    pub group_border: Hsla,
    pub add_bg: Hsla,
    pub add_ink: Hsla,
    pub add_bar: Hsla,
    pub del_bg: Hsla,
    pub del_ink: Hsla,
    pub del_bar: Hsla,
    pub mix_bar: Hsla,
    pub src_add_bg: Hsla,
    pub src_del_bg: Hsla,
    pub src_add_word: Hsla,
    pub src_del_word: Hsla,
    pub dropped_bg: Hsla,
    pub dropped_ink: Hsla,
    pub del_rejected_bg: Hsla,
    pub add_bg_hex: &'static str,
    pub add_ink_hex: &'static str,
    pub del_bg_hex: &'static str,
    pub del_ink_hex: &'static str,
    pub dropped_bg_hex: &'static str,
    pub dropped_ink_hex: &'static str,
    pub del_rejected_bg_hex: &'static str,
}

static PROPOSAL_LIGHT: LazyLock<ProposalPalette> = LazyLock::new(|| {
    let accent = 0x246d5d;
    let danger = 0xa63b31;
    let danger_hover = 0x8e3128;
    let add = 0x2f7a3e;
    let add_ink = 0x22602f;
    let panel = 0xeeede7;
    let line = 0xdcded6;
    let muted = 0x68716e;
    let tab_inactive = 0xe4e3de;
    ProposalPalette {
        bar_bg: rgb(panel).into(),
        bar_border: rgb(line).into(),
        pressed_bg: rgba(with_alpha(accent, 0x24)).into(),
        pressed_border: rgb(accent).into(),
        segment_bg: rgb(tab_inactive).into(),
        group_border: rgb(line).into(),
        add_bg: rgba(with_alpha(add, 0x2e)).into(),
        add_ink: rgb(add_ink).into(),
        add_bar: rgb(add).into(),
        del_bg: rgba(with_alpha(danger, 0x24)).into(),
        del_ink: rgb(danger_hover).into(),
        del_bar: rgb(danger).into(),
        mix_bar: rgb(muted).into(),
        src_add_bg: rgba(with_alpha(add, 0x1f)).into(),
        src_del_bg: rgba(with_alpha(danger, 0x1a)).into(),
        src_add_word: rgba(with_alpha(add, 0x47)).into(),
        src_del_word: rgba(with_alpha(danger, 0x3a)).into(),
        dropped_bg: rgba(with_alpha(muted, 0x1a)).into(),
        dropped_ink: rgb(muted).into(),
        del_rejected_bg: rgba(with_alpha(muted, 0x12)).into(),
        add_bg_hex: "#2f7a3e2e",
        add_ink_hex: "#22602f",
        del_bg_hex: "#a63b3124",
        del_ink_hex: "#8e3128",
        dropped_bg_hex: "#68716e1a",
        dropped_ink_hex: "#68716e",
        del_rejected_bg_hex: "#68716e12",
    }
});

static PROPOSAL_DARK: LazyLock<ProposalPalette> = LazyLock::new(|| {
    let accent = 0x9ed1b7;
    let danger = 0xf8aaa0;
    let add = 0x8fd69b;
    let panel = 0x1b211e;
    let line = 0x3d4840;
    let muted = 0xa5b3a9;
    let tab_inactive = 0x232926;
    ProposalPalette {
        bar_bg: rgb(panel).into(),
        bar_border: rgb(line).into(),
        pressed_bg: rgba(with_alpha(accent, 0x24)).into(),
        pressed_border: rgb(accent).into(),
        segment_bg: rgb(tab_inactive).into(),
        group_border: rgb(line).into(),
        add_bg: rgba(with_alpha(add, 0x29)).into(),
        add_ink: rgb(add).into(),
        add_bar: rgb(add).into(),
        del_bg: rgba(with_alpha(danger, 0x24)).into(),
        del_ink: rgb(danger).into(),
        del_bar: rgb(danger).into(),
        mix_bar: rgb(muted).into(),
        src_add_bg: rgba(with_alpha(add, 0x1c)).into(),
        src_del_bg: rgba(with_alpha(danger, 0x1a)).into(),
        src_add_word: rgba(with_alpha(add, 0x40)).into(),
        src_del_word: rgba(with_alpha(danger, 0x38)).into(),
        dropped_bg: rgba(with_alpha(muted, 0x1f)).into(),
        dropped_ink: rgb(muted).into(),
        del_rejected_bg: rgba(with_alpha(muted, 0x14)).into(),
        add_bg_hex: "#8fd69b29",
        add_ink_hex: "#8fd69b",
        del_bg_hex: "#f8aaa024",
        del_ink_hex: "#f8aaa0",
        dropped_bg_hex: "#a5b3a91f",
        dropped_ink_hex: "#a5b3a9",
        del_rejected_bg_hex: "#a5b3a914",
    }
});

pub fn proposal_palette_for(theme: Theme) -> &'static ProposalPalette {
    match theme {
        Theme::Light => &PROPOSAL_LIGHT,
        Theme::Dark => &PROPOSAL_DARK,
    }
}

pub fn proposal_palette() -> &'static ProposalPalette {
    proposal_palette_for(current())
}

#[cfg(test)]
mod proposal_palette_tests {
    use super::*;

    #[test]
    fn proposal_palette_uses_design_semantic_tokens_and_differs_between_themes() {
        let lp = palette_for(Theme::Light);
        let dp = palette_for(Theme::Dark);
        let l = proposal_palette_for(Theme::Light);
        let d = proposal_palette_for(Theme::Dark);
        assert_eq!(l.bar_bg, lp.panel);
        assert_eq!(l.bar_border, lp.line);
        assert_eq!(l.add_bar, Hsla::from(rgb(0x2f7a3e)));
        assert_eq!(l.add_ink, Hsla::from(rgb(0x22602f)));
        assert_ne!(l.add_bar, lp.accent);
        assert_eq!(l.del_ink, lp.danger_hover);
        assert_eq!(l.del_bar, lp.danger);
        assert_eq!(l.mix_bar, lp.muted);
        assert_eq!(d.bar_bg, dp.panel);
        assert_eq!(d.bar_border, dp.line);
        assert_eq!(d.add_bar, Hsla::from(rgb(0x8fd69b)));
        assert_eq!(d.add_ink, d.add_bar);
        assert_ne!(d.add_bar, dp.accent);
        assert_eq!(d.del_ink, dp.danger);
        assert_eq!(d.del_bar, dp.danger);
        assert_eq!(d.mix_bar, dp.muted);
        assert_ne!(l.bar_bg, d.bar_bg);
        assert_ne!(l.add_bg, d.add_bg);
        assert_ne!(l.del_bg, d.del_bg);
    }
}

/// Outline hierarchy and breadcrumb bar palette matching Electron `src/layout.css`
/// (`#outline`) and `src/breadcrumb.css` (`.note-breadcrumb`).
#[derive(Clone, Copy)]
pub struct NavChromePalette {
    pub outline_top: Hsla,
    pub outline_deep: Hsla,
    pub bc_ink: Hsla,
    pub bc_current: Hsla,
}

static NAV_CHROME_LIGHT: LazyLock<NavChromePalette> = LazyLock::new(|| NavChromePalette {
    outline_top: rgb(mix_srgb(0x292e2d, 78, 0x68716e)).into(),
    outline_deep: Hsla::from(rgb(0x68716e)).opacity(0.82),
    bc_ink: rgb(mix_srgb(0x242424, 45, 0xf5f4f0)).into(),
    bc_current: rgb(mix_srgb(0x242424, 58, 0xf5f4f0)).into(),
});

static NAV_CHROME_DARK: LazyLock<NavChromePalette> = LazyLock::new(|| NavChromePalette {
    outline_top: rgb(mix_srgb(0xdbe0d8, 78, 0xa5b3a9)).into(),
    outline_deep: Hsla::from(rgb(0xa5b3a9)).opacity(0.82),
    bc_ink: rgb(mix_srgb(0xd3d0ca, 48, 0x242428)).into(),
    bc_current: rgb(mix_srgb(0xd3d0ca, 62, 0x242428)).into(),
});

pub fn nav_chrome_for(theme: Theme) -> &'static NavChromePalette {
    match theme {
        Theme::Light => &NAV_CHROME_LIGHT,
        Theme::Dark => &NAV_CHROME_DARK,
    }
}

pub fn nav_chrome() -> &'static NavChromePalette {
    nav_chrome_for(current())
}

#[cfg(test)]
mod nav_chrome_tests {
    use super::*;

    #[test]
    fn nav_chrome_palette_matches_css_and_differs_between_themes() {
        let l = nav_chrome_for(Theme::Light);
        let d = nav_chrome_for(Theme::Dark);
        assert_ne!(l.outline_top, d.outline_top);
        assert_ne!(l.outline_deep, d.outline_deep);
        assert_ne!(l.bc_ink, d.bc_ink);
        assert_ne!(l.bc_current, d.bc_current);
    }
}
