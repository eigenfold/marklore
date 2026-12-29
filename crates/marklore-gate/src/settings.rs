//! User settings model, normalization, typography math, and compatible
//! persistence (`marklore-gate.settings` next to the exe), matching Electron's
//! `desktop/settings-schema.mjs` and `src/typography.js`.

use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use gpui::{App, FontFallbacks, FontStyle, FontWeight, SharedString, font, px};
use marklore_core::treeops::CaseTwins;

use crate::textblock::TextStyle;
use crate::theme::Theme;

pub const BODY_SIZE_MIN: u16 = 4;
pub const BODY_SIZE_MAX: u16 = 36;
pub const BODY_SIZE_DEFAULT: u16 = 18;
pub const PREVIEW_SIZE_MIN: u16 = 4;
pub const PREVIEW_SIZE_MAX: u16 = 36;
pub const PREVIEW_SIZE_DEFAULT: u16 = 18;
pub const SPLIT_MIN: u16 = 25;
pub const SPLIT_MAX: u16 = 75;
pub const SPLIT_DEFAULT: u16 = 50;
pub const UI_SIZE_MIN: u16 = 10;
pub const UI_SIZE_MAX: u16 = 16;
pub const UI_SIZE_DEFAULT: u16 = 12;
pub const PROPERTY_TEMPLATE_MAX_UTF16: usize = 2000;

#[cfg(not(test))]
static WIDE_COLUMN_BITS: AtomicU32 = AtomicU32::new(0);
// In tests, of the thread's own window, like `CURRENT`.
#[cfg(test)]
thread_local! {
    static WIDE_COLUMN_PX: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

pub(crate) fn set_wide_column_px(px: f32) {
    let clamped = if px.is_finite() && px > 0.0 { px } else { 0.0 };
    #[cfg(not(test))]
    WIDE_COLUMN_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    #[cfg(test)]
    WIDE_COLUMN_PX.set(clamped);
}

pub(crate) fn wide_column_px() -> f32 {
    #[cfg(not(test))]
    let px = f32::from_bits(WIDE_COLUMN_BITS.load(Ordering::Relaxed));
    #[cfg(test)]
    let px = WIDE_COLUMN_PX.get();
    px
}

/// What a wide column fills of a note's pane `pane_w` wide.
pub(crate) fn wide_column_in(pane_w: f32) -> f32 {
    (pane_w - 2.0 * crate::shell_style::layout::NOTE_PAD_X).max(200.0)
}

/// Which parts of a note's layout a change of the settings touches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LayoutChange {
    /// The fonts, size, weight and spacing of the body text.
    pub text: bool,
    pub code: bool,
    pub table: bool,
    pub column: bool,
    pub wide: bool,
    /// The font and size of the interface.
    pub interface: bool,
}

impl LayoutChange {
    pub(crate) fn between(prev: &Settings, next: &Settings) -> Self {
        Self {
            text: prev.typeface != next.typeface
                || prev.reading_cjk != next.reading_cjk
                || prev.reading_latin != next.reading_latin
                || prev.body_size != next.body_size
                || prev.weight != next.weight
                || prev.reading_style != next.reading_style,
            code: prev.code_font != next.code_font || prev.code_family != next.code_family,
            table: prev.table_style != next.table_style || prev.table_width != next.table_width,
            column: prev.column_width != next.column_width,
            wide: prev.wide != next.wide,
            interface: prev.ui_size != next.ui_size
                || prev.ui_font != next.ui_font
                || prev.ui_family != next.ui_family,
        }
    }

    pub(crate) fn any(self) -> bool {
        self != Self::default()
    }
}

const LEGACY_ZOOM_MIN: u16 = 50;
const LEGACY_ZOOM_MAX: u16 = 200;

fn parse_legacy_preview_zoom(val: &str) -> u16 {
    match val.parse::<f64>() {
        Ok(v) if v.is_finite() && v != 0.0 => {
            v.clamp(LEGACY_ZOOM_MIN as f64, LEGACY_ZOOM_MAX as f64).round() as u16
        }
        _ => 100,
    }
}

#[derive(Default)]
struct LegacySizes {
    has_body_size: bool,
    has_preview_size: bool,
    has_ui_size: bool,
    zoom: Option<u16>,
    preview_zoom: Option<u16>,
    navigation_size: Option<u16>,
}

/// A file written before sizes were pixels holds percentages of 16 px for the
/// serif typefaces and of 18 px for the others, and no line where it was 100.
fn apply_legacy_sizes(s: &mut Settings, legacy: LegacySizes) {
    let base: u32 = if s.typeface.is_serif_pairing() { 16 } else { 18 };
    let zoom = u32::from(legacy.zoom.unwrap_or(100));
    let shown = |of_zoom: u32| ((base * zoom * of_zoom + 5000) / 10_000) as u16;
    if !legacy.has_body_size {
        s.body_size = shown(100).clamp(BODY_SIZE_MIN, BODY_SIZE_MAX);
    }
    if !legacy.has_preview_size {
        let preview = u32::from(legacy.preview_zoom.unwrap_or(100));
        s.preview_size = shown(preview).clamp(PREVIEW_SIZE_MIN, PREVIEW_SIZE_MAX);
    }
    if !legacy.has_ui_size
        && let Some(nav) = legacy.navigation_size
    {
        s.ui_size = nav.clamp(UI_SIZE_MIN, UI_SIZE_MAX);
    }
}

/// Persisted window origin, size, and maximized state in `marklore-gate.settings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

impl SavedWindowBounds {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split(',').map(str::trim);
        let x: i32 = parts.next()?.parse().ok()?;
        let y: i32 = parts.next()?.parse().ok()?;
        let width: u32 = parts.next()?.parse().ok()?;
        let height: u32 = parts.next()?.parse().ok()?;
        let maximized = match parts.next()? {
            "0" | "false" => false,
            "1" | "true" => true,
            _ => return None,
        };
        if parts.next().is_some() || width == 0 || height == 0 {
            return None;
        }
        Some(Self { x, y, width, height, maximized })
    }

    pub fn serialize(self) -> String {
        format!(
            "{},{},{},{},{}",
            self.x,
            self.y,
            self.width,
            self.height,
            u8::from(self.maximized)
        )
    }

    pub fn from_gpui(wb: gpui::WindowBounds) -> Option<Self> {
        let (bounds, maximized) = match wb {
            gpui::WindowBounds::Windowed(b) => (b, false),
            gpui::WindowBounds::Maximized(b) => (b, true),
            gpui::WindowBounds::Fullscreen(b) => (b, false),
        };
        let x = f32::from(bounds.origin.x);
        let y = f32::from(bounds.origin.y);
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let width = w.round().clamp(1.0, u32::MAX as f32) as u32;
        let height = h.round().clamp(1.0, u32::MAX as f32) as u32;
        Some(Self {
            x: x.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32,
            y: y.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32,
            width,
            height,
            maximized,
        })
    }
}

/// Updates the saved window bounds and the id of the monitor they are on, and persists them to `path`.
pub fn save_window_bounds(
    path: &Path,
    bounds: SavedWindowBounds,
    display: Option<String>,
) -> std::io::Result<()> {
    let mut s = current();
    if s.window_bounds == Some(bounds) && s.window_display == display {
        return Ok(());
    }
    s.window_bounds = Some(bounds);
    s.window_display = display;
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

/// Records the Unix timestamp (seconds) of a completed update check and persists it to `path`.
pub fn save_last_update_check(path: &Path, checked_at_secs: u64) -> std::io::Result<()> {
    if checked_at_secs == 0 {
        return Ok(());
    }
    let mut s = current();
    if s.last_update_check == Some(checked_at_secs) {
        return Ok(());
    }
    s.last_update_check = Some(checked_at_secs);
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

/// Updates the remembered `首行为表头` / `首列为表头` choices of the table
/// picker and its form, and persists them to `path`.
pub fn save_table_insert_headers(path: &Path, header: bool, row_header: bool) -> std::io::Result<()> {
    let mut s = current();
    if s.table_insert_header == header && s.table_insert_row_header == row_header {
        return Ok(());
    }
    s.table_insert_header = header;
    s.table_insert_row_header = row_header;
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

pub fn save_preview_size(path: &Path, preview_size: u16) -> std::io::Result<()> {
    let mut s = current();
    s.preview_size = preview_size.clamp(PREVIEW_SIZE_MIN, PREVIEW_SIZE_MAX);
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

/// App-wide remembered highlight or text color, falling back to the palette default.
pub fn remembered_color(kind: marklore_core::htmlmark::PaintKind) -> String {
    use marklore_core::htmlmark::{HIGHLIGHT_COLORS, PaintKind, TEXT_COLORS, validate_hex_color};
    let default_hex = match kind {
        PaintKind::Highlight => HIGHLIGHT_COLORS[0].1,
        PaintKind::Color => TEXT_COLORS[0].1,
    };
    with_current(|s| {
        let stored = match kind {
            PaintKind::Highlight => s.highlight_color.as_deref(),
            PaintKind::Color => s.text_color.as_deref(),
        };
        stored
            .and_then(validate_hex_color)
            .unwrap_or_else(|| default_hex.to_string())
    })
}

/// Updates the app-wide remembered highlight or text color and persists it to `path`.
pub fn save_remembered_color(
    path: &Path,
    kind: marklore_core::htmlmark::PaintKind,
    hex: &str,
) -> std::io::Result<()> {
    use marklore_core::htmlmark::{PaintKind, validate_hex_color};
    let Some(normalized) = validate_hex_color(hex) else {
        return Ok(());
    };
    let mut s = current();
    let slot = match kind {
        PaintKind::Highlight => &mut s.highlight_color,
        PaintKind::Color => &mut s.text_color,
    };
    if slot.as_deref() == Some(normalized.as_str()) {
        return Ok(());
    }
    *slot = Some(normalized);
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

/// Normalizes CRLF/CR to LF and clamps `raw` to at most `PROPERTY_TEMPLATE_MAX_UTF16`
/// UTF-16 code units, matching Electron `desktop/settings-schema.mjs`.
pub fn normalize_property_template(raw: &str) -> String {
    let normalized = if raw.contains('\r') {
        raw.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        raw.to_string()
    };
    let mut utf16 = 0usize;
    let mut end = 0usize;
    for (idx, ch) in normalized.char_indices() {
        let units = ch.len_utf16();
        if utf16 + units > PROPERTY_TEMPLATE_MAX_UTF16 {
            break;
        }
        utf16 += units;
        end = idx + ch.len_utf8();
    }
    normalized[..end].to_string()
}

fn decode_json_escaped(inner: &str) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            return None;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    hex.push(chars.next()?);
                }
                let code = u32::from_str_radix(&hex, 16).ok()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    if chars.next() == Some('\\') && chars.next() == Some('u') {
                        let mut hex2 = String::with_capacity(4);
                        for _ in 0..4 {
                            hex2.push(chars.next()?);
                        }
                        if let Ok(low) = u32::from_str_radix(&hex2, 16) {
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    continue;
                                }
                            }
                        }
                    }
                    return None;
                }
                out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Decodes a single-line persisted or script-supplied property template value.
pub fn decode_property_template(val: &str) -> String {
    let decoded = if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        decode_json_escaped(&val[1..val.len() - 1]).unwrap_or_else(|| val.to_string())
    } else {
        let mut out = String::with_capacity(val.len());
        let mut chars = val.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    };
    normalize_property_template(&decoded)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typeface {
    Serif,
    SerifLiterata,
    Kai,
    Balanced,
    Yahei,
    Classic,
    Book,
    System,
}

impl Typeface {
    pub const ALL: [Self; 8] = [
        Self::Serif,
        Self::SerifLiterata,
        Self::Kai,
        Self::Balanced,
        Self::Yahei,
        Self::Classic,
        Self::Book,
        Self::System,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Serif => "serif",
            Self::SerifLiterata => "serif-literata",
            Self::Kai => "kai",
            Self::Balanced => "balanced",
            Self::Yahei => "yahei",
            Self::Classic => "classic",
            Self::Book => "book",
            Self::System => "system",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "serif" => Self::Serif,
            "serif-literata" | "literata" => Self::SerifLiterata,
            "kai" => Self::Kai,
            "balanced" => Self::Balanced,
            "yahei" => Self::Yahei,
            "classic" => Self::Classic,
            "book" => Self::Book,
            "system" => Self::System,
            _ => Self::Yahei,
        }
    }

    pub const fn is_serif_pairing(self) -> bool {
        matches!(self, Self::Serif | Self::SerifLiterata)
    }

    pub const fn is_static_stack(self) -> bool {
        matches!(self, Self::Yahei | Self::Classic | Self::Book | Self::Kai | Self::System)
    }

    pub const fn is_static_stack_live(self, noto_sans_ready: bool) -> bool {
        self.is_static_stack() || (matches!(self, Self::Balanced) && !noto_sans_ready)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiFont {
    Default,
    System,
}

impl UiFont {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::System => "system",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "system" => Self::System,
            _ => Self::Default,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeFont {
    JetBrains,
    Maple,
    System,
}

impl CodeFont {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JetBrains => "jetbrains",
            Self::Maple => "maple",
            Self::System => "system",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "maple" => Self::Maple,
            "system" => Self::System,
            _ => Self::JetBrains,
        }
    }
}

pub fn normalize_family_name(value: &str) -> String {
    let trimmed = value.trim();
    let len = trimmed.chars().count();
    if (1..=100).contains(&len)
        && !trimmed
            .chars()
            .any(|c| matches!(c, '"' | '\'' | '\\' | ';' | '{' | '}' | '<' | '>' | '(' | ')' | '\r' | '\n'))
    {
        trimmed.to_string()
    } else {
        String::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextWeight {
    Auto,
    Step(u16),
}

impl TextWeight {
    pub const CHOICES: [(Self, &'static str, &'static str); 7] = [
        (Self::Auto, "auto", "自动（按屏幕）"), // i18n-key
        (Self::Step(300), "300", "细 300"), // i18n-key
        (Self::Step(350), "350", "较细 350"), // i18n-key
        (Self::Step(400), "400", "标准 400"), // i18n-key
        (Self::Step(450), "450", "适中 450"), // i18n-key
        (Self::Step(500), "500", "较浓 500"), // i18n-key
        (Self::Step(550), "550", "浓 550"), // i18n-key
    ];

    pub fn as_setting(self) -> String {
        match self {
            Self::Auto => "auto".to_string(),
            Self::Step(n) => n.to_string(),
        }
    }

    pub fn parse_setting(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed == "600" {
            return Some(Self::Step(550));
        }
        Self::CHOICES
            .iter()
            .find(|&&(_, key, _)| key == trimmed)
            .map(|&(w, _, _)| w)
    }

    pub fn from_setting(value: &str) -> Self {
        Self::parse_setting(value).unwrap_or(Self::Auto)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingStyle {
    Relaxed,
    Standard,
    Compact,
}

impl ReadingStyle {
    pub const ALL: [Self; 3] = [Self::Relaxed, Self::Standard, Self::Compact];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Relaxed => "relaxed",
            Self::Standard => "standard",
            Self::Compact => "compact",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "relaxed" => Self::Relaxed,
            "compact" => Self::Compact,
            _ => Self::Standard,
        }
    }

    pub const fn list_item_gap_em(self) -> f32 {
        match self {
            Self::Compact => 0.28,
            Self::Standard => 0.35,
            Self::Relaxed => 0.35 * 1.15,
        }
    }

    pub const fn list_para_gap_em(self) -> f32 {
        match self {
            Self::Compact => 0.95,
            Self::Standard => 0.4,
            Self::Relaxed => 0.4 * 1.15,
        }
    }

    pub const fn math_gap_em(self) -> f32 {
        match self {
            Self::Compact => 0.95,
            Self::Standard => 1.05,
            Self::Relaxed => 1.05 * 1.15,
        }
    }

    pub const fn math_pair_gap_em(self) -> f32 {
        match self {
            Self::Compact => 0.95,
            Self::Standard => 1.25,
            Self::Relaxed => 1.25 * 1.15,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnWidth {
    Window,
    Measure,
    Fixed,
}

impl ColumnWidth {
    pub const ALL: [Self; 3] = [Self::Window, Self::Measure, Self::Fixed];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Measure => "measure",
            Self::Fixed => "fixed",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "window" => Self::Window,
            "measure" => Self::Measure,
            _ => Self::Fixed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableStyle {
    Soft,
    Plain,
    Grid,
}

impl TableStyle {
    pub const ALL: [Self; 3] = [Self::Soft, Self::Plain, Self::Grid];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Plain => "plain",
            Self::Grid => "grid",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "plain" => Self::Plain,
            "grid" => Self::Grid,
            _ => Self::Soft,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableWidth {
    Auto,
    Full,
}

impl TableWidth {
    pub const ALL: [Self; 2] = [Self::Auto, Self::Full];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "full" => Self::Full,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryPlacement {
    Left,
    Right,
    Hidden,
}

impl LibraryPlacement {
    pub const ALL: [Self; 3] = [Self::Left, Self::Right, Self::Hidden];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Hidden => "hidden",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "right" => Self::Right,
            "hidden" => Self::Hidden,
            _ => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlinePlacement {
    Right,
    Left,
    Hidden,
}

impl OutlinePlacement {
    pub const ALL: [Self; 3] = [Self::Right, Self::Left, Self::Hidden];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Left => "left",
            Self::Hidden => "hidden",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "left" => Self::Left,
            "hidden" => Self::Hidden,
            _ => Self::Right,
        }
    }
}

/// What a start brings back besides unsaved drafts, which always come back
/// ("启动时恢复标签页").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupTabs {
    Always,
    /// A start that opens a file shows only that file and keeps the saved tabs.
    NotForFiles,
    Never,
}

impl StartupTabs {
    pub const ALL: [Self; 3] = [Self::Always, Self::NotForFiles, Self::Never];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::NotForFiles => "not-for-files",
            Self::Never => "never",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::NotForFiles,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineAnchorsMode {
    Off,
    Referenced,
    All,
}

impl OutlineAnchorsMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Referenced, Self::All];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Referenced => "referenced",
            Self::All => "all",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "off" => Self::Off,
            "all" => Self::All,
            _ => Self::Referenced,
        }
    }

    pub const fn to_core(self) -> marklore_core::outline::AnchorOutlineMode {
        match self {
            Self::Off => marklore_core::outline::AnchorOutlineMode::Off,
            Self::Referenced => marklore_core::outline::AnchorOutlineMode::Referenced,
            Self::All => marklore_core::outline::AnchorOutlineMode::All,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPreviewMode {
    Hover,
    Ctrl,
    Off,
}

impl LinkPreviewMode {
    pub const ALL: [Self; 3] = [Self::Hover, Self::Ctrl, Self::Off];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Ctrl => "ctrl",
            Self::Off => "off",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "ctrl" => Self::Ctrl,
            "off" => Self::Off,
            _ => Self::Hover,
        }
    }
}

/// The line that marks the place a link preview was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewMark {
    Frame,
    Underline,
}

impl PreviewMark {
    pub const ALL: [Self; 2] = [Self::Frame, Self::Underline];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frame => "frame",
            Self::Underline => "underline",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "underline" => Self::Underline,
            _ => Self::Frame,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexExcerptMode {
    Below,
    Hover,
}

impl IndexExcerptMode {
    pub const ALL: [Self; 2] = [Self::Below, Self::Hover];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Below => "below",
            Self::Hover => "hover",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "hover" => Self::Hover,
            _ => Self::Below,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothScrollMode {
    Off,
    Touchpad,
    All,
}

impl SmoothScrollMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Touchpad, Self::All];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Touchpad => "touchpad",
            Self::All => "all",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "off" => Self::Off,
            "touchpad" => Self::Touchpad,
            _ => Self::All,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormulaEditMode {
    Popover,
    DisplayPopover,
    Inline,
}

impl FormulaEditMode {
    pub const ALL: [Self; 3] = [Self::Popover, Self::DisplayPopover, Self::Inline];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Popover => "popover",
            Self::DisplayPopover => "display-popover",
            Self::Inline => "inline",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "display-popover" => Self::DisplayPopover,
            "inline" => Self::Inline,
            _ => Self::Popover,
        }
    }

    pub const fn inline_uses_popover(self) -> bool {
        matches!(self, Self::Popover)
    }

    pub const fn display_uses_popover(self) -> bool {
        matches!(self, Self::Popover | Self::DisplayPopover)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportFormatPref {
    Html,
    #[default]
    Pdf,
}

impl ExportFormatPref {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "html" => Self::Html,
            _ => Self::Pdf,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportThemePref {
    #[default]
    Light,
    Dark,
    Follow,
}

impl ExportThemePref {
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::Follow];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Follow => "follow",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "follow" => Self::Follow,
            _ => Self::Light,
        }
    }

    pub fn resolve(self, ui_theme: Theme) -> marklore_core::export::ExportTheme {
        match self {
            Self::Light => marklore_core::export::ExportTheme::Light,
            Self::Dark => marklore_core::export::ExportTheme::Dark,
            Self::Follow => match ui_theme {
                Theme::Light => marklore_core::export::ExportTheme::Light,
                Theme::Dark => marklore_core::export::ExportTheme::Dark,
            },
        }
    }
}

pub fn paper_size_as_setting(size: marklore_core::export::PaperSize) -> &'static str {
    match size {
        marklore_core::export::PaperSize::A4 => "a4",
        marklore_core::export::PaperSize::Letter => "letter",
        marklore_core::export::PaperSize::B5 => "b5",
    }
}

pub fn paper_size_from_setting(value: &str) -> marklore_core::export::PaperSize {
    match value.trim().to_ascii_lowercase().as_str() {
        "letter" => marklore_core::export::PaperSize::Letter,
        "b5" => marklore_core::export::PaperSize::B5,
        _ => marklore_core::export::PaperSize::A4,
    }
}

/// Snapshot of export dialog preferences persisted via `Settings::save`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportPrefs {
    pub format: ExportFormatPref,
    pub toc: bool,
    pub interactive_folds: bool,
    pub pdf_expand_folds: bool,
    pub single_file: bool,
    pub paged_html: bool,
    pub as_zip: bool,
    pub page_breaks: bool,
    pub include_subfolders: bool,
    pub include_unlisted: bool,
    pub theme: ExportThemePref,
    pub paper_size: marklore_core::export::PaperSize,
}

/// Updates the remembered export dialog choices (keeping `export_toc` in sync)
/// and persists them to `path`.
pub fn save_export_prefs(path: &Path, prefs: ExportPrefs) -> std::io::Result<()> {
    let mut s = current();
    s.export_format = prefs.format;
    s.export_toc = prefs.toc;
    s.export_interactive_folds = prefs.interactive_folds;
    s.export_pdf_expand_folds = prefs.pdf_expand_folds;
    s.export_single_file = prefs.single_file;
    s.export_paged_html = prefs.paged_html;
    s.export_as_zip = prefs.as_zip;
    s.export_page_breaks = prefs.page_breaks;
    s.export_include_subfolders = prefs.include_subfolders;
    s.export_include_unlisted = prefs.include_unlisted;
    s.export_theme = prefs.theme;
    s.export_paper_size = prefs.paper_size;
    set(s.clone());
    if path.as_os_str().is_empty() {
        Ok(())
    } else {
        s.save(path)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRendering {
    Auto,
    Grayscale,
    Subpixel,
}

impl TextRendering {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Grayscale, Self::Subpixel];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Grayscale => "grayscale",
            Self::Subpixel => "subpixel",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "grayscale" => Self::Grayscale,
            "subpixel" => Self::Subpixel,
            _ => Self::Auto,
        }
    }

    pub const fn to_gpui_mode(self) -> gpui::TextRenderingMode {
        match self {
            Self::Auto => gpui::TextRenderingMode::PlatformDefault,
            Self::Grayscale => gpui::TextRenderingMode::Grayscale,
            Self::Subpixel => gpui::TextRenderingMode::Subpixel,
        }
    }

    /// Effective mode matching Electron `desktop/text-rendering.mjs::decide`:
    /// grayscale at display scale >= 200%, ClearType subpixel below.
    #[cfg(test)]
    pub fn decide_effective(self, scale: f32) -> gpui::TextRenderingMode {
        match self {
            Self::Grayscale => gpui::TextRenderingMode::Grayscale,
            Self::Subpixel => gpui::TextRenderingMode::Subpixel,
            Self::Auto => {
                let effective = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                if effective >= 2.0 {
                    gpui::TextRenderingMode::Grayscale
                } else {
                    gpui::TextRenderingMode::Subpixel
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Auto,
    Zh,
    En,
}

impl Language {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Zh, Self::En];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "zh" => Self::Zh,
            "en" => Self::En,
            _ => Self::Auto,
        }
    }

    pub fn resolve(self) -> marklore_core::i18n::Lang {
        marklore_core::i18n::resolve_choice(
            self.as_str(),
            &marklore_core::i18n::system_locale(),
        )
    }

    pub fn resolve_startup(self) -> marklore_core::i18n::Lang {
        marklore_core::i18n::resolve_startup_lang(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub body_size: u16,
    pub preview_size: u16,
    pub theme: Theme,
    pub language: Language,
    pub typeface: Typeface,
    pub reading_cjk: String,
    pub reading_latin: String,
    pub ui_font: UiFont,
    pub ui_family: String,
    pub code_font: CodeFont,
    pub code_family: String,
    pub weight: TextWeight,
    pub reading_style: ReadingStyle,
    pub column_width: ColumnWidth,
    pub wide: bool,
    pub table_style: TableStyle,
    /// Inserted tables get a header row (`首行为表头`, remembered from the
    /// table picker and its form; not on the settings page).
    pub table_insert_header: bool,
    /// Inserted tables get a bold first column (`首列为表头`).
    pub table_insert_row_header: bool,
    pub table_width: TableWidth,
    pub library_placement: LibraryPlacement,
    pub outline_placement: OutlinePlacement,
    pub outline_anchors: OutlineAnchorsMode,
    pub show_breadcrumb: bool,
    pub ui_size: u16,
    /// Notes open in the tab in front instead of a new one.
    pub open_in_current_tab: bool,
    // Electron navigationScope ("current": back/forward stay in the note)
    // and showHistoryButtons (the topbar's back/forward buttons).
    pub navigation_current_only: bool,
    pub show_history_buttons: bool,
    pub group_counts: bool,
    pub link_preview: LinkPreviewMode,
    pub preview_mark: PreviewMark,
    pub index_excerpt: IndexExcerptMode,
    pub smooth_scroll: SmoothScrollMode,
    pub rich_edit: bool,
    pub edit_split: bool,
    pub show_source_button: bool,
    pub split: u16,
    pub type_markdown: bool,
    pub formula_edit: FormulaEditMode,
    pub export_toc: bool,
    pub export_format: ExportFormatPref,
    pub export_interactive_folds: bool,
    pub export_pdf_expand_folds: bool,
    pub export_single_file: bool,
    pub export_paged_html: bool,
    pub export_as_zip: bool,
    pub export_page_breaks: bool,
    pub export_include_subfolders: bool,
    pub export_include_unlisted: bool,
    pub export_theme: ExportThemePref,
    pub export_paper_size: marklore_core::export::PaperSize,
    pub reading_format: bool,
    pub new_note_properties: bool,
    pub property_template: String,
    pub stamp_modified: bool,
    pub cjk_emphasis: bool,
    pub text_rendering: TextRendering,
    pub other_formats: bool,
    pub close_to_tray: bool,
    pub startup_tabs: StartupTabs,
    /// Electron `checkUpdates`: ask GitHub for a new version at start (off by default).
    pub check_updates: bool,
    /// Unix timestamp (seconds) of the last completed update check (`desktop_update.rs`).
    pub last_update_check: Option<u64>,
    pub search_exclude: Vec<String>,
    pub library_roots: Option<LibraryRoots>,
    /// The library sidebar's dragged width; None: the responsive default.
    pub library_width: Option<u16>,
    /// Last applied highlight hex color (`#rrggbb`), shared across tabs.
    pub highlight_color: Option<String>,
    /// Last applied text hex color (`#rrggbb`), shared across tabs.
    pub text_color: Option<String>,
    /// Last window position, size, and maximized state across restarts.
    pub window_bounds: Option<SavedWindowBounds>,
    /// Id of the monitor `window_bounds` was saved on; its coordinates alone can fit two monitors.
    pub window_display: Option<String>,
    /// Library folders an AI may read (Settings → AI 助手; Electron `aiLibraries`).
    pub ai_libraries: Vec<String>,
    /// Unrecognized keys from disk preserved verbatim across save round trips.
    pub(crate) unknown_keys: Vec<(String, String)>,
}

/// Order and folded state belong to the library, independent of the open tabs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryRoots(Vec<(PathBuf, bool)>);

impl LibraryRoots {
    fn parse(value: &str) -> Option<Self> {
        let entries: Vec<(PathBuf, bool)> = serde_json::from_str(value).ok()?;
        let mut roots = Self::default();
        for (path, folded) in entries {
            roots.push(path, folded);
        }
        Some(roots)
    }

    fn serialize(&self) -> String {
        serde_json::json!(self.0).to_string()
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|(p, _)| p.as_path())
    }

    pub fn root_for(&self, path: &Path) -> Option<&Path> {
        self.paths()
            .filter(|root| path.starts_with(root) || cfg!(windows) && marklore_core::backlinks::is_within(root, path))
            .max_by_key(|p| p.as_os_str().len())
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.paths().position(|p| {
            p == path || cfg!(windows) && marklore_core::backlinks::same_path(p, path)
        })
    }

    pub fn add(&mut self, path: PathBuf) -> bool {
        self.push(path, false)
    }

    fn push(&mut self, path: PathBuf, folded: bool) -> bool {
        if path.as_os_str().is_empty() || self.index_of(&path).is_some() {
            return false;
        }
        self.0.push((path, folded));
        true
    }

    pub fn canonicalized(self) -> Self {
        let mut roots = Self::default();
        for (path, folded) in self.0 {
            roots.push(path.canonicalize().unwrap_or(path), folded);
        }
        roots
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let Some(at) = self.index_of(path) else { return false };
        self.0.remove(at);
        true
    }

    pub fn move_by(&mut self, path: &Path, step: isize) -> bool {
        let Some(at) = self.index_of(path) else { return false };
        let Some(to) = at.checked_add_signed(step).filter(|&to| to < self.0.len()) else { return false };
        self.0.swap(at, to);
        true
    }

    pub fn folded(&self, path: &Path) -> bool {
        self.index_of(path).is_some_and(|i| self.0[i].1)
    }

    pub fn toggle(&mut self, path: &Path) {
        if let Some(i) = self.index_of(path) {
            self.0[i].1 = !self.0[i].1;
        }
    }

    pub fn follow_moves(&mut self, moves: &[(PathBuf, PathBuf)], twins: &CaseTwins) -> bool {
        if moves.is_empty() {
            return false;
        }
        let plain_moves = plain_moves(moves);
        let mut changed = false;
        for (path, _) in &mut self.0 {
            let plain_p = marklore_core::paths::strip_verbatim_prefix(&path.to_string_lossy());
            let moved = twins.moved_path(&plain_p, &plain_moves);
            if moved != plain_p {
                let next = PathBuf::from(&moved);
                *path = next.canonicalize().unwrap_or(next);
                changed = true;
            }
        }
        changed
    }
}

fn plain_moves(moves: &[(PathBuf, PathBuf)]) -> Vec<(String, String)> {
    moves
        .iter()
        .map(|(from, to)| {
            (
                marklore_core::paths::strip_verbatim_prefix(&from.to_string_lossy()),
                marklore_core::paths::strip_verbatim_prefix(&to.to_string_lossy()),
            )
        })
        .collect()
}

fn follow_excluded_list(list: &mut Vec<String>, moves: &[(String, String)], twins: &CaseTwins) -> bool {
    if list.is_empty() {
        return false;
    }
    let next: Vec<String> = list
        .iter()
        .map(|p| {
            let plain = marklore_core::paths::strip_verbatim_prefix(p);
            twins.moved_path(&plain, moves)
        })
        .collect();
    let normalized = marklore_core::excluded::normalize_excluded(&next);
    if normalized != *list {
        *list = normalized;
        true
    } else {
        false
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            body_size: BODY_SIZE_DEFAULT,
            preview_size: PREVIEW_SIZE_DEFAULT,
            theme: Theme::Light,
            language: Language::Auto,
            typeface: Typeface::Yahei,
            reading_cjk: String::new(),
            reading_latin: String::new(),
            ui_font: UiFont::Default,
            ui_family: String::new(),
            code_font: CodeFont::JetBrains,
            code_family: String::new(),
            weight: TextWeight::Auto,
            reading_style: ReadingStyle::Standard,
            column_width: ColumnWidth::Fixed,
            wide: false,
            table_style: TableStyle::Soft,
            table_insert_header: true,
            table_insert_row_header: false,
            table_width: TableWidth::Auto,
            library_placement: LibraryPlacement::Left,
            outline_placement: OutlinePlacement::Right,
            outline_anchors: OutlineAnchorsMode::Referenced,
            show_breadcrumb: true,
            ui_size: UI_SIZE_DEFAULT,
            open_in_current_tab: false,
            navigation_current_only: false,
            show_history_buttons: false,
            group_counts: false,
            link_preview: LinkPreviewMode::Hover,
            preview_mark: PreviewMark::Frame,
            index_excerpt: IndexExcerptMode::Below,
            smooth_scroll: SmoothScrollMode::All,
            rich_edit: true,
            edit_split: false,
            show_source_button: false,
            split: SPLIT_DEFAULT,
            type_markdown: true,
            formula_edit: FormulaEditMode::Popover,
            export_toc: true,
            export_format: ExportFormatPref::Pdf,
            export_interactive_folds: true,
            export_pdf_expand_folds: true,
            export_single_file: true,
            export_paged_html: false,
            export_as_zip: false,
            export_page_breaks: true,
            export_include_subfolders: true,
            export_include_unlisted: false,
            export_theme: ExportThemePref::Light,
            export_paper_size: marklore_core::export::PaperSize::A4,
            reading_format: false,
            new_note_properties: false,
            property_template: marklore_core::ctxanchor::DEFAULT_PROPERTY_TEMPLATE.to_string(),
            stamp_modified: false,
            cjk_emphasis: false,
            text_rendering: TextRendering::Auto,
            other_formats: false,
            close_to_tray: false,
            startup_tabs: StartupTabs::NotForFiles,
            check_updates: false,
            last_update_check: None,
            search_exclude: Vec::new(),
            library_roots: None,
            library_width: None,
            highlight_color: None,
            text_color: None,
            window_bounds: None,
            window_display: None,
            ai_libraries: Vec::new(),
            unknown_keys: Vec::new(),
        }
    }
}

impl Settings {
    /// Older Gate versions stored one library folder in the session file.
    pub fn migrate_library(&mut self, legacy: Option<&Path>) -> bool {
        if self.library_roots.is_some() {
            return false;
        }
        let Some(path) = legacy else { return false };
        let mut roots = LibraryRoots::default();
        roots.add(path.to_owned());
        self.library_roots = Some(roots);
        true
    }

    /// Updates `search_exclude` and `ai_libraries` after renames or moves,
    /// returning `(excluded_changed, ai_changed)`.
    pub fn follow_moves(&mut self, moves: &[(PathBuf, PathBuf)], twins: &CaseTwins) -> (bool, bool) {
        if moves.is_empty() {
            return (false, false);
        }
        let moves_s = plain_moves(moves);
        let excluded_changed = follow_excluded_list(&mut self.search_exclude, &moves_s, twins);
        let ai_changed = follow_excluded_list(&mut self.ai_libraries, &moves_s, twins);
        (excluded_changed, ai_changed)
    }

    pub fn reset_typography(&mut self) {
        let d = Self::default();
        self.typeface = d.typeface;
        self.reading_cjk = d.reading_cjk;
        self.reading_latin = d.reading_latin;
        self.body_size = d.body_size;
        self.weight = d.weight;
        self.reading_style = d.reading_style;
        self.column_width = d.column_width;
    }

    pub fn prose_line_height(&self) -> f32 {
        match self.reading_style {
            ReadingStyle::Relaxed => 1.85,
            ReadingStyle::Compact => 1.7,
            ReadingStyle::Standard => {
                if self.typeface.is_serif_pairing() {
                    1.7
                } else {
                    1.8
                }
            }
        }
    }

    pub fn table_line_height(&self) -> f32 {
        match self.reading_style {
            ReadingStyle::Relaxed => 1.65,
            // `--table-lh` (`style.css`).
            ReadingStyle::Standard => 1.6,
            ReadingStyle::Compact => 1.5,
        }
    }

    pub fn code_line_height(&self) -> f32 {
        match self.reading_style {
            ReadingStyle::Relaxed | ReadingStyle::Standard => 1.65,
            ReadingStyle::Compact => 1.5,
        }
    }

    pub fn narrow_column_width_px(&self, note_size: f32) -> f32 {
        match self.column_width {
            ColumnWidth::Fixed => 680.0,
            ColumnWidth::Measure => 42.0 * note_size,
            ColumnWidth::Window => 56.0 * note_size,
        }
    }

    pub fn column_width_px(&self, note_size: f32) -> f32 {
        self.column_width_in(note_size, wide_column_px())
    }

    /// The text column where a wide one has `wide_px` (`wide_column_in`; 0 while unknown).
    pub(crate) fn column_width_in(&self, note_size: f32, wide_px: f32) -> f32 {
        let narrow = self.narrow_column_width_px(note_size);
        if self.wide { wide_px.max(narrow) } else { narrow }
    }

    pub fn body_font_weight_px(&self, dpr: f32) -> FontWeight {
        if self.typeface.is_serif_pairing() {
            return FontWeight(serif_weights_for(self.weight, self.theme).body.weight as f32);
        }
        if self.weight == TextWeight::Auto && self.typeface == Typeface::Yahei {
            return FontWeight::NORMAL;
        }
        let target = reading_weight(self.weight, dpr, self.theme, self.typeface);
        let effective = if self.typeface.is_static_stack() {
            body_font_weight(target)
        } else {
            target
        };
        FontWeight(effective as f32)
    }

    pub fn emphasis_font_weight(&self, dpr: f32) -> FontWeight {
        if self.typeface.is_serif_pairing() {
            return FontWeight(serif_weights_for(self.weight, self.theme).strong.weight as f32);
        }
        if self.weight == TextWeight::Auto && self.typeface == Typeface::Yahei {
            return FontWeight::BOLD;
        }
        let target = reading_weight(self.weight, dpr, self.theme, self.typeface);
        let base = if self.typeface.is_static_stack() {
            body_font_weight(target)
        } else {
            target
        };
        FontWeight(emphasis_weight(base) as f32)
    }

    pub fn heading_font_weight(&self, dpr: f32) -> FontWeight {
        if self.typeface.is_serif_pairing() {
            return FontWeight(serif_weights_for(self.weight, self.theme).heading.weight as f32);
        }
        if self.weight == TextWeight::Auto && self.typeface == Typeface::Yahei {
            return FontWeight::SEMIBOLD;
        }
        self.emphasis_font_weight(dpr)
    }

    pub(crate) fn serif_weights_active(&self) -> Option<SerifWeights> {
        self.typeface.is_serif_pairing().then(|| serif_weights_for(self.weight, self.theme))
    }

    pub fn parse(contents: &str) -> Self {
        let mut s = Self::default();
        let mut legacy = LegacySizes::default();
        let mut raw_excluded: Vec<String> = Vec::new();
        let mut raw_ai: Vec<String> = Vec::new();
        for raw_line in contents.trim_start_matches('\u{feff}').lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "body_size" | "bodySize" => {
                    legacy.has_body_size = true;
                    if let Ok(n) = val.parse::<u16>() {
                        s.body_size = n.clamp(BODY_SIZE_MIN, BODY_SIZE_MAX);
                    }
                }
                "preview_size" | "previewSize" => {
                    legacy.has_preview_size = true;
                    if let Ok(n) = val.parse::<u16>() {
                        s.preview_size = n.clamp(PREVIEW_SIZE_MIN, PREVIEW_SIZE_MAX);
                    }
                }
                "zoom" => {
                    legacy.zoom = Some(match val.parse::<u16>() {
                        Ok(pct) if (LEGACY_ZOOM_MIN..=LEGACY_ZOOM_MAX).contains(&pct) => pct,
                        _ => 100,
                    });
                }
                "preview_zoom" | "previewZoom" => {
                    legacy.preview_zoom = Some(parse_legacy_preview_zoom(val));
                }
                "theme" => s.theme = Theme::from_setting(val),
                "language" => s.language = Language::from_setting(val),
                "typeface" => s.typeface = Typeface::from_setting(val),
                "reading_cjk" | "readingCjk" => s.reading_cjk = normalize_family_name(val),
                "reading_latin" | "readingLatin" => s.reading_latin = normalize_family_name(val),
                "ui_font" | "uiFont" => s.ui_font = UiFont::from_setting(val),
                "ui_family" | "uiFamily" => s.ui_family = normalize_family_name(val),
                "code_font" | "codeFont" => s.code_font = CodeFont::from_setting(val),
                "code_family" | "codeFamily" => s.code_family = normalize_family_name(val),
                "weight" => s.weight = TextWeight::from_setting(val),
                "reading_style" => s.reading_style = ReadingStyle::from_setting(val),
                "column_width" => s.column_width = ColumnWidth::from_setting(val),
                "wide" => s.wide = matches!(val, "true" | "1" | "on"),
                "table_style" => s.table_style = TableStyle::from_setting(val),
                "table_insert_header" => s.table_insert_header = !matches!(val, "false" | "0" | "off"),
                "table_insert_row_header" => {
                    s.table_insert_row_header = matches!(val, "true" | "1" | "on");
                }
                "table_width" => s.table_width = TableWidth::from_setting(val),
                "library_placement" => s.library_placement = LibraryPlacement::from_setting(val),
                "outline_placement" => s.outline_placement = OutlinePlacement::from_setting(val),
                "outline_anchors" => s.outline_anchors = OutlineAnchorsMode::from_setting(val),
                "show_breadcrumb" => {
                    s.show_breadcrumb = match val {
                        "false" | "0" => false,
                        _ => true,
                    };
                }
                "open_notes" => s.open_in_current_tab = val == "current-tab",
                "navigation_scope" => s.navigation_current_only = val == "current",
                "history_buttons" => s.show_history_buttons = val == "visible",
                "group_counts" => {
                    s.group_counts = matches!(val, "true" | "1" | "on");
                }
                "ui_size" | "uiSize" => {
                    legacy.has_ui_size = true;
                    if let Ok(n) = val.parse::<u16>() {
                        s.ui_size = n.clamp(UI_SIZE_MIN, UI_SIZE_MAX);
                    }
                }
                "navigation_size" | "navigationSize" => {
                    legacy.navigation_size = val.parse::<u16>().ok();
                }
                "tab_size" | "tabSize" => {}
                "link_preview" => s.link_preview = LinkPreviewMode::from_setting(val),
                "preview_mark" => s.preview_mark = PreviewMark::from_setting(val),
                "index_excerpt" | "indexExcerpt" => {
                    s.index_excerpt = IndexExcerptMode::from_setting(val);
                }
                "smooth_scroll" => s.smooth_scroll = SmoothScrollMode::from_setting(val),
                "rich_edit" | "richEdit" => {
                    s.rich_edit = !matches!(val, "false" | "0" | "off");
                }
                "edit_split" | "editSplit" => {
                    s.edit_split = matches!(val, "true" | "1" | "on");
                }
                "show_source_button" | "showSourceButton" => {
                    s.show_source_button = matches!(val, "true" | "1" | "on");
                }
                "split" => {
                    s.split = val
                        .parse::<u16>()
                        .map(|n| n.clamp(SPLIT_MIN, SPLIT_MAX))
                        .unwrap_or(SPLIT_DEFAULT);
                }
                "type_markdown" => {
                    s.type_markdown = match val {
                        "false" | "0" => false,
                        _ => true,
                    };
                }
                "formula_edit" => s.formula_edit = FormulaEditMode::from_setting(val),
                "export_toc" => {
                    s.export_toc = match val {
                        "false" | "0" => false,
                        _ => true,
                    };
                }
                "export_format" => s.export_format = ExportFormatPref::from_setting(val),
                "export_interactive_folds" => {
                    s.export_interactive_folds = !matches!(val, "false" | "0");
                }
                "export_pdf_expand_folds" => {
                    s.export_pdf_expand_folds = !matches!(val, "false" | "0");
                }
                "export_single_file" => {
                    s.export_single_file = !matches!(val, "false" | "0");
                }
                "export_paged_html" => {
                    s.export_paged_html = matches!(val, "true" | "1");
                }
                "export_as_zip" => {
                    s.export_as_zip = matches!(val, "true" | "1");
                }
                "export_page_breaks" => {
                    s.export_page_breaks = !matches!(val, "false" | "0");
                }
                "export_include_subfolders" => {
                    s.export_include_subfolders = !matches!(val, "false" | "0");
                }
                "export_include_unlisted" => {
                    s.export_include_unlisted = matches!(val, "true" | "1");
                }
                "export_theme" => s.export_theme = ExportThemePref::from_setting(val),
                "export_paper_size" => s.export_paper_size = paper_size_from_setting(val),
                "reading_format" => {
                    s.reading_format = matches!(val, "true" | "1");
                }
                "new_note_properties" => {
                    s.new_note_properties = matches!(val, "true" | "1" | "on");
                }
                "property_template" => {
                    s.property_template = decode_property_template(val);
                }
                "stamp_modified" => {
                    s.stamp_modified = matches!(val, "true" | "1" | "on");
                }
                "cjk_emphasis" | "cjkEmphasis" => {
                    s.cjk_emphasis = matches!(val, "true" | "1" | "on");
                }
                "text_rendering" => s.text_rendering = TextRendering::from_setting(val),
                "other_formats" | "otherFormats" => {
                    s.other_formats = matches!(val, "true" | "1");
                }
                "close_to_tray" => s.close_to_tray = matches!(val, "true" | "1"),
                "startup_tabs" => s.startup_tabs = StartupTabs::from_setting(val),
                "check_updates" | "checkUpdates" => s.check_updates = matches!(val, "true" | "1"),
                "last_update_check" | "lastUpdateCheck" => {
                    s.last_update_check = val.parse::<u64>().ok().filter(|&t| t > 0);
                }
                "library_roots" => s.library_roots = LibraryRoots::parse(val),
                "library_width" => {
                    use crate::shell_style::sidebar::{WIDTH_MAX, WIDTH_MIN};
                    s.library_width = val.parse::<u16>().ok()
                        .map(|w| w.clamp(WIDTH_MIN as u16, WIDTH_MAX as u16));
                }
                "highlight_color" | "highlightColor" => {
                    s.highlight_color = marklore_core::htmlmark::validate_hex_color(val);
                }
                "text_color" | "textColor" => {
                    s.text_color = marklore_core::htmlmark::validate_hex_color(val);
                }
                "window_bounds" | "windowBounds" => {
                    s.window_bounds = SavedWindowBounds::parse(val);
                }
                "window_display" => {
                    s.window_display = (!val.is_empty()).then(|| val.to_string());
                }
                "search_exclude" | "searchExclude" => raw_excluded.push(val.to_string()),
                "ai_libraries" | "aiLibraries" => raw_ai.push(val.to_string()),
                _ => {
                    if !key.is_empty() {
                        if let Some(existing) = s.unknown_keys.iter_mut().find(|(k, _)| k == key) {
                            existing.1 = val.to_string();
                        } else {
                            s.unknown_keys.push((key.to_string(), val.to_string()));
                        }
                    }
                }
            }
        }
        if s.typeface == Typeface::System && s.reading_cjk.is_empty() {
            s.typeface = Typeface::Yahei;
        }
        if s.ui_font == UiFont::System && s.ui_family.is_empty() {
            s.ui_font = UiFont::Default;
        }
        if s.code_font == CodeFont::System && s.code_family.is_empty() {
            s.code_font = CodeFont::JetBrains;
        }
        apply_legacy_sizes(&mut s, legacy);
        s.search_exclude = marklore_core::excluded::normalize_excluded(&raw_excluded);
        s.ai_libraries = marklore_core::excluded::normalize_excluded(&raw_ai);
        s
    }

    pub fn serialize(&self) -> String {
        let mut out = format!(
            "body_size={}\n\
             preview_size={}\n\
             theme={}\n\
             language={}\n\
             typeface={}\n\
             reading_cjk={}\n\
             reading_latin={}\n\
             ui_font={}\n\
             ui_family={}\n\
             code_font={}\n\
             code_family={}\n\
             weight={}\n\
             reading_style={}\n\
             column_width={}\n\
             wide={}\n\
             table_style={}\n\
             table_insert_header={}\n\
             table_insert_row_header={}\n\
             table_width={}\n\
             library_placement={}\n\
             outline_placement={}\n\
             outline_anchors={}\n\
             show_breadcrumb={}\n\
             ui_size={}\n\
             open_notes={}\n\
             navigation_scope={}\n\
             history_buttons={}\n\
             group_counts={}\n\
             link_preview={}\n\
             preview_mark={}\n\
             index_excerpt={}\n\
             smooth_scroll={}\n\
             rich_edit={}\n\
             edit_split={}\n\
             show_source_button={}\n\
             split={}\n\
             type_markdown={}\n\
             formula_edit={}\n\
             export_toc={}\n\
             export_format={}\n\
             export_interactive_folds={}\n\
             export_pdf_expand_folds={}\n\
             export_single_file={}\n\
             export_paged_html={}\n\
             export_as_zip={}\n\
             export_page_breaks={}\n\
             export_include_subfolders={}\n\
             export_include_unlisted={}\n\
             export_theme={}\n\
             export_paper_size={}\n\
             reading_format={}\n\
             new_note_properties={}\n\
             property_template={}\n\
             stamp_modified={}\n\
             cjk_emphasis={}\n\
             text_rendering={}\n\
             other_formats={}\n\
             close_to_tray={}\n\
             startup_tabs={}\n\
             check_updates={}\n",
            self.body_size,
            self.preview_size,
            self.theme.as_str(),
            self.language.as_str(),
            self.typeface.as_str(),
            self.reading_cjk,
            self.reading_latin,
            self.ui_font.as_str(),
            self.ui_family,
            self.code_font.as_str(),
            self.code_family,
            self.weight.as_setting(),
            self.reading_style.as_str(),
            self.column_width.as_str(),
            self.wide,
            self.table_style.as_str(),
            self.table_insert_header,
            self.table_insert_row_header,
            self.table_width.as_str(),
            self.library_placement.as_str(),
            self.outline_placement.as_str(),
            self.outline_anchors.as_str(),
            self.show_breadcrumb,
            self.ui_size,
            if self.open_in_current_tab { "current-tab" } else { "new-tab" },
            if self.navigation_current_only { "current" } else { "all" },
            if self.show_history_buttons { "visible" } else { "hidden" },
            self.group_counts,
            self.link_preview.as_str(),
            self.preview_mark.as_str(),
            self.index_excerpt.as_str(),
            self.smooth_scroll.as_str(),
            self.rich_edit,
            self.edit_split,
            self.show_source_button,
            self.split,
            self.type_markdown,
            self.formula_edit.as_str(),
            self.export_toc,
            self.export_format.as_str(),
            self.export_interactive_folds,
            self.export_pdf_expand_folds,
            self.export_single_file,
            self.export_paged_html,
            self.export_as_zip,
            self.export_page_breaks,
            self.export_include_subfolders,
            self.export_include_unlisted,
            self.export_theme.as_str(),
            paper_size_as_setting(self.export_paper_size),
            self.reading_format,
            self.new_note_properties,
            marklore_core::properties::json_quote(&self.property_template),
            self.stamp_modified,
            self.cjk_emphasis,
            self.text_rendering.as_str(),
            self.other_formats,
            self.close_to_tray,
            self.startup_tabs.as_str(),
            self.check_updates,
        );
        if let Some(roots) = &self.library_roots {
            out.push_str(&format!("library_roots={}\n", roots.serialize()));
        }
        if let Some(w) = self.library_width {
            out.push_str(&format!("library_width={w}\n"));
        }
        if let Some(c) = &self.highlight_color {
            out.push_str(&format!("highlight_color={c}\n"));
        }
        if let Some(c) = &self.text_color {
            out.push_str(&format!("text_color={c}\n"));
        }
        if let Some(wb) = self.window_bounds {
            out.push_str(&format!("window_bounds={}\n", wb.serialize()));
        }
        if let Some(id) = &self.window_display {
            out.push_str(&format!("window_display={id}\n"));
        }
        if let Some(ts) = self.last_update_check.filter(|&t| t > 0) {
            out.push_str(&format!("last_update_check={ts}\n"));
        }
        for p in &self.search_exclude {
            out.push_str("search_exclude=");
            out.push_str(p);
            out.push('\n');
        }
        for p in &self.ai_libraries {
            out.push_str("ai_libraries=");
            out.push_str(p);
            out.push('\n');
        }
        for (k, v) in &self.unknown_keys {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
        out
    }

    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_atomic_with_seq(path, self.serialize().as_bytes(), true, next_save_seq)
    }

    #[cfg(test)]
    fn save_with_seq(
        &self,
        path: &Path,
        next_seq: impl FnMut() -> u64,
    ) -> std::io::Result<()> {
        write_atomic_with_seq(path, self.serialize().as_bytes(), true, next_seq)
    }
}

fn next_save_seq() -> u64 {
    static SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with_seq(path, bytes, false, next_save_seq)
}

fn write_atomic_with_seq(
    path: &Path,
    bytes: &[u8],
    sync: bool,
    mut next_seq: impl FnMut() -> u64,
) -> std::io::Result<()> {
    const MAX_TEMP_ATTEMPTS: usize = 64;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("marklore-gate.settings");
    let pid = std::process::id();
    let mut created = None;
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = next_seq();
        let temp = path.with_file_name(format!("{name}.tmp.{pid}.{seq}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => {
                created = Some((temp, file));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    let Some((temp, mut file)) = created else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate unique temp file",
        ));
    };
    let result = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        file.write_all(bytes)?;
        if sync {
            file.flush()?;
            file.sync_all()?;
        }
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub const SERIF_DARK_DROP: u16 = 150;
const SERIF_DROP_HIDPI: u16 = 50;
pub const SERIF_BODY_CJK_OFFSET: u16 = 100;
pub const SERIF_STRONG_LATIN_OFFSET: u16 = 150;
pub const SERIF_STRONG_CJK_OFFSET: u16 = 325;
pub const SERIF_HEADING_LATIN_OFFSET: u16 = 125;
pub const SERIF_HEADING_CJK_OFFSET: u16 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SerifRoleWeight {
    pub weight: u16,
    pub cjk: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SerifWeights {
    pub body: SerifRoleWeight,
    pub strong: SerifRoleWeight,
    pub heading: SerifRoleWeight,
}

/// Per-script serif weights from body weight `body`, matching Electron
/// `src/typography.js::serifWeights`.
pub const fn serif_weights(body: u16) -> SerifWeights {
    const fn min900(v: u16) -> u16 {
        if v > 900 { 900 } else { v }
    }
    SerifWeights {
        body: SerifRoleWeight {
            weight: body,
            cjk: min900(body + SERIF_BODY_CJK_OFFSET),
        },
        strong: SerifRoleWeight {
            weight: body + SERIF_STRONG_LATIN_OFFSET,
            cjk: min900(body + SERIF_STRONG_CJK_OFFSET),
        },
        heading: SerifRoleWeight {
            weight: body + SERIF_HEADING_LATIN_OFFSET,
            cjk: min900(body + SERIF_HEADING_CJK_OFFSET),
        },
    }
}

pub const SERIF_AUTO_LIGHT: SerifWeights = SerifWeights {
    body: SerifRoleWeight { weight: 400, cjk: 500 },
    strong: SerifRoleWeight { weight: 750, cjk: 900 },
    heading: SerifRoleWeight { weight: 725, cjk: 875 },
};

pub const SERIF_AUTO_DARK: SerifWeights = SerifWeights {
    body: SerifRoleWeight { weight: 350, cjk: 450 },
    strong: SerifRoleWeight { weight: 750, cjk: 900 },
    heading: SerifRoleWeight { weight: 725, cjk: 875 },
};

/// Per-script serif weights for the reading gate (Auto rule D across all
/// display scales; explicit steps keep `serif_weights`).
pub const fn serif_weights_for(weight: TextWeight, theme: Theme) -> SerifWeights {
    match weight {
        TextWeight::Auto => {
            if theme.is_dark() { SERIF_AUTO_DARK } else { SERIF_AUTO_LIGHT }
        }
        TextWeight::Step(body) => serif_weights(body),
    }
}

/// Legacy reading-weight helper kept for `export.rs` until the HTML export follow-up.
pub fn reading_weight(weight: TextWeight, dpr: f32, theme: Theme, typeface: Typeface) -> u16 {
    if let TextWeight::Step(n) = weight {
        return n;
    }
    if typeface.is_serif_pairing() {
        return if dpr >= 2.0 {
            400 + 100 - SERIF_DROP_HIDPI
        } else if theme.is_dark() {
            400 + 100 - SERIF_DARK_DROP
        } else {
            (if dpr <= 1.25 { 450 } else { 400 }) + 100
        };
    }
    if dpr <= 1.25 && !theme.is_dark() { 450 } else { 400 }
}

/// Static CJK stack weight snap matching Electron `src/typography.js::bodyFontWeight`.
pub const fn body_font_weight(target_weight: u16) -> u16 {
    if target_weight >= 500 { 500 } else { 400 }
}

/// Strong/heading emphasis weight matching Electron `src/typography.js::emphasisWeight`.
pub const fn emphasis_weight(body_weight: u16) -> u16 {
    let sum = body_weight + 200;
    if sum < 600 {
        600
    } else if sum > 800 {
        800
    } else {
        sum
    }
}

#[derive(Clone, Copy, Default)]
struct FontPackReady {
    noto_serif: bool,
    noto_sans: bool,
    literata: bool,
    wenkai: bool,
    maple: bool,
}

impl FontPackReady {
    fn current() -> Self {
        Self {
            noto_serif: crate::fonts::is_ready("noto-serif-sc"),
            noto_sans: crate::fonts::is_ready("noto-sans-sc"),
            literata: crate::fonts::is_ready("literata"),
            wenkai: crate::fonts::is_ready("lxgw-wenkai-screen"),
            maple: crate::fonts::is_ready("maple-mono-cn"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ResolvedFonts {
    primary: String,
    fallbacks: Vec<String>,
    cjk: String,
    mono_primary: String,
    mono_fallbacks: Vec<String>,
}

fn resolve_reading_and_code_fonts<F: Fn(&str) -> bool>(
    s: &Settings,
    has: F,
    ready: FontPackReady,
) -> ResolvedFonts {
    use marklore_core::font_catalog as cat;
    let resolve_stack = |cands: &[&str], fallback: &str| -> (String, Vec<String>) {
        let mut avail = cands.iter().copied().filter(|c| has(c));
        let primary = avail.next().unwrap_or(fallback).to_string();
        let mut fb = Vec::new();
        for c in avail {
            if c != primary && !fb.iter().any(|f| f == c) {
                fb.push(c.to_string());
            }
        }
        (primary, fb)
    };
    let default_cjk = cat::YAHEI_CANDIDATES
        .iter()
        .copied()
        .find(|c| has(c))
        .unwrap_or(cat::YAHEI_CANDIDATES[0]);

    let (mut primary, mut fallbacks, cjk): (String, Vec<String>, String) = match s.typeface {
        Typeface::Yahei => {
            let (p, fb) = resolve_stack(cat::YAHEI_CANDIDATES, default_cjk);
            (p, fb, default_cjk.to_string())
        }
        Typeface::Serif => {
            let (p, fb, c) = crate::fonts::serif_stack(&has, ready.noto_serif, default_cjk);
            (p, fb, c.to_string())
        }
        Typeface::SerifLiterata => {
            let (base_p, base_fb, c) = crate::fonts::serif_stack(&has, ready.noto_serif, default_cjk);
            if ready.literata {
                let mut fb = vec![base_p];
                for f in base_fb {
                    if !fb.contains(&f) {
                        fb.push(f);
                    }
                }
                (cat::FAMILY_LITERATA.to_string(), fb, c.to_string())
            } else {
                (base_p, base_fb, c.to_string())
            }
        }
        Typeface::Kai => {
            let mut cands: Vec<&str> = Vec::new();
            if ready.wenkai {
                cands.push(cat::FAMILY_WENKAI);
            }
            cands.extend_from_slice(cat::KAI_CANDIDATES);
            let (p, fb) = resolve_stack(&cands, default_cjk);
            let cjk = p.clone();
            (p, fb, cjk)
        }
        Typeface::Balanced => {
            let mut cands: Vec<&str> = Vec::new();
            if ready.noto_sans {
                cands.push(cat::FAMILY_SANS_SC);
            }
            cands.extend_from_slice(cat::BALANCED_CANDIDATES);
            let (p, fb) = resolve_stack(&cands, default_cjk);
            (p, fb, default_cjk.to_string())
        }
        Typeface::Classic => {
            let (p, fb) = resolve_stack(cat::CLASSIC_CANDIDATES, default_cjk);
            (p, fb, default_cjk.to_string())
        }
        Typeface::Book => {
            let (p, fb) = resolve_stack(cat::BOOK_CANDIDATES, default_cjk);
            let cjk = cat::SERIF_CJK_CANDIDATES[1..3]
                .iter()
                .rev()
                .copied()
                .find(|c| has(c))
                .unwrap_or(default_cjk)
                .to_string();
            (p, fb, cjk)
        }
        Typeface::System => {
            let mut cands: Vec<&str> = Vec::new();
            if !s.reading_cjk.is_empty() {
                cands.push(&s.reading_cjk);
            }
            cands.extend_from_slice(cat::YAHEI_CANDIDATES);
            let (p, fb) = resolve_stack(&cands, default_cjk);
            let cjk = if !s.reading_cjk.is_empty() && has(&s.reading_cjk) {
                s.reading_cjk.clone()
            } else {
                default_cjk.to_string()
            };
            (p, fb, cjk)
        }
    };

    if !s.reading_latin.is_empty() && has(&s.reading_latin) && !s.reading_latin.eq_ignore_ascii_case(&primary) {
        let prev_primary = std::mem::replace(&mut primary, s.reading_latin.clone());
        fallbacks.retain(|f| !f.eq_ignore_ascii_case(&primary));
        if !fallbacks.iter().any(|f| f.eq_ignore_ascii_case(&prev_primary)) {
            fallbacks.insert(0, prev_primary);
        }
    }

    let mut mono_cands: Vec<&str> = Vec::new();
    match s.code_font {
        CodeFont::Maple => {
            if ready.maple {
                mono_cands.push(cat::FAMILY_MAPLE_MONO);
            }
            mono_cands.extend_from_slice(cat::MAPLE_CANDIDATES);
        }
        CodeFont::System => {
            if !s.code_family.is_empty() {
                mono_cands.push(&s.code_family);
            }
            mono_cands.extend_from_slice(cat::CODE_DEFAULT_CANDIDATES);
        }
        CodeFont::JetBrains => {
            mono_cands.extend_from_slice(cat::CODE_DEFAULT_CANDIDATES);
        }
    }
    if ready.noto_sans {
        mono_cands.push(cat::FAMILY_SANS_SC);
    }
    mono_cands.extend_from_slice(cat::CODE_CJK_CANDIDATES);
    let mono_fallback = cat::CODE_DEFAULT_CANDIDATES
        .iter()
        .copied()
        .find(|c| has(c))
        .unwrap_or(cat::CODE_DEFAULT_CANDIDATES[1]);
    let (mono_primary, mono_fallbacks) = resolve_stack(&mono_cands, mono_fallback);

    ResolvedFonts {
        primary,
        fallbacks,
        cjk,
        mono_primary,
        mono_fallbacks,
    }
}

pub fn apply_to_text_style(style: &mut TextStyle, s: &Settings, dpr: f32, cx: &App) {
    let installed = cx.text_system().all_font_names();
    let has = |name: &str| installed.iter().any(|f| f.eq_ignore_ascii_case(name));
    let resolved = resolve_reading_and_code_fonts(s, has, FontPackReady::current());

    let mut body = font(SharedString::from(resolved.primary));
    if !resolved.fallbacks.is_empty() {
        body.fallbacks = Some(FontFallbacks::from_fonts(resolved.fallbacks));
    }
    body.weight = s.body_font_weight_px(dpr);
    body.style = FontStyle::Normal;

    style.mono.family = SharedString::from(resolved.mono_primary);
    style.mono.fallbacks =
        (!resolved.mono_fallbacks.is_empty()).then(|| FontFallbacks::from_fonts(resolved.mono_fallbacks));

    style.font = body;
    style.size = px(s.body_size as f32);
    style.dpr = dpr;
    style.line_height = s.prose_line_height();
    style.cjk = SharedString::from(resolved.cjk);
}

#[cfg(not(test))]
static CURRENT: std::sync::LazyLock<RwLock<Settings>> =
    std::sync::LazyLock::new(|| RwLock::new(Settings::default()));
// Tests run side by side, each on a thread of its own: one that changes a
// setting must not change the layout of another, nor its revision.
#[cfg(test)]
thread_local! {
    static CURRENT: RwLock<Settings> = RwLock::new(Settings::default());
    static REV: AtomicU64 = const { AtomicU64::new(1) };
}
#[cfg(not(test))]
static REV: AtomicU64 = AtomicU64::new(1);

#[cfg(not(test))]
fn with_store<R>(f: impl FnOnce(&RwLock<Settings>) -> R) -> R {
    f(&CURRENT)
}

#[cfg(test)]
fn with_store<R>(f: impl FnOnce(&RwLock<Settings>) -> R) -> R {
    CURRENT.with(f)
}

#[cfg(not(test))]
fn with_revision<R>(f: impl FnOnce(&AtomicU64) -> R) -> R {
    f(&REV)
}

#[cfg(test)]
fn with_revision<R>(f: impl FnOnce(&AtomicU64) -> R) -> R {
    REV.with(f)
}

pub fn current() -> Settings {
    with_current(Settings::clone)
}

/// Reads the current settings without copying them.
pub fn with_current<R>(f: impl FnOnce(&Settings) -> R) -> R {
    with_store(|store| f(&store.read().unwrap()))
}

pub fn set(next: Settings) {
    marklore_core::read::set_cjk_emphasis(next.cjk_emphasis);
    let changed = with_store(|store| {
        let mut current = store.write().unwrap();
        // The library's folders and width change nothing in a note: its rows
        // are not painted again, so what is known of them stays good.
        current.library_roots.clone_from(&next.library_roots);
        current.library_width = next.library_width;
        let changed = *current != next;
        *current = next;
        changed
    });
    if changed {
        with_revision(|rev| rev.fetch_add(1, Ordering::AcqRel));
    }
}

pub fn revision() -> u64 {
    with_revision(|rev| rev.load(Ordering::Acquire))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_legacy_compatibility() {
        let mut s = Settings::default();
        s.body_size = 22;
        s.preview_size = 16;
        s.theme = Theme::Dark;
        s.typeface = Typeface::Serif;
        s.weight = TextWeight::Step(500);
        s.reading_style = ReadingStyle::Compact;
        s.column_width = ColumnWidth::Measure;
        s.table_style = TableStyle::Grid;
        s.table_insert_header = false;
        s.table_insert_row_header = true;
        s.table_width = TableWidth::Full;
        s.library_placement = LibraryPlacement::Right;
        s.outline_placement = OutlinePlacement::Left;
        s.show_breadcrumb = false;
        s.ui_size = 14;
        s.open_in_current_tab = true;
        s.navigation_current_only = true;
        s.show_history_buttons = true;
        s.group_counts = true;
        s.link_preview = LinkPreviewMode::Ctrl;
        s.preview_mark = PreviewMark::Underline;
        s.index_excerpt = IndexExcerptMode::Hover;
        s.smooth_scroll = SmoothScrollMode::Touchpad;
        s.type_markdown = false;
        s.formula_edit = FormulaEditMode::DisplayPopover;
        s.export_toc = false;
        s.export_format = ExportFormatPref::Html;
        s.export_interactive_folds = false;
        s.export_pdf_expand_folds = false;
        s.export_single_file = false;
        s.export_paged_html = true;
        s.export_as_zip = true;
        s.export_page_breaks = false;
        s.export_include_subfolders = false;
        s.export_include_unlisted = true;
        s.export_theme = ExportThemePref::Dark;
        s.export_paper_size = marklore_core::export::PaperSize::Letter;
        s.reading_format = true;
        s.new_note_properties = true;
        s.property_template = "title: {title}\nauthor: \"李四\"\ntags: [a, b]".to_string();
        s.stamp_modified = true;
        s.cjk_emphasis = true;
        s.text_rendering = TextRendering::Grayscale;
        s.other_formats = true;

        let text = s.serialize();
        assert_eq!(Settings::parse(&text), s);

        // Legacy file with only zoom & theme converts to body_size and preview_size and keeps other defaults.
        let legacy = Settings::parse("zoom=110\ntheme=dark\n");
        assert_eq!(legacy.body_size, 20);
        assert_eq!(legacy.preview_size, 20);
        assert_eq!(legacy.theme, Theme::Dark);
        assert_eq!(legacy.typeface, Typeface::Yahei);
        assert_eq!(Settings::parse("typeface=serif\n").typeface, Typeface::Serif);
        assert_eq!(Settings::parse("typeface=yahei\n").typeface, Typeface::Yahei);
        assert_eq!(legacy.outline_placement, OutlinePlacement::Right);
        assert!(legacy.table_insert_header);
        assert!(!legacy.table_insert_row_header);
        assert!(legacy.show_breadcrumb);
        assert_eq!(legacy.smooth_scroll, SmoothScrollMode::All);
        assert!(legacy.type_markdown);
        assert_eq!(legacy.formula_edit, FormulaEditMode::Popover);
        assert!(legacy.export_toc);
        assert_eq!(legacy.export_format, ExportFormatPref::Pdf);
        assert!(legacy.export_interactive_folds);
        assert!(legacy.export_pdf_expand_folds);
        assert!(legacy.export_single_file);
        assert!(!legacy.export_paged_html);
        assert!(!legacy.export_as_zip);
        assert!(legacy.export_page_breaks);
        assert!(legacy.export_include_subfolders);
        assert!(!legacy.export_include_unlisted);
        assert_eq!(legacy.export_theme, ExportThemePref::Light);
        assert_eq!(legacy.export_paper_size, marklore_core::export::PaperSize::A4);
        assert_eq!(ExportThemePref::Follow.resolve(Theme::Dark), marklore_core::export::ExportTheme::Dark);
        assert_eq!(ExportThemePref::Follow.resolve(Theme::Light), marklore_core::export::ExportTheme::Light);
        assert_eq!(paper_size_from_setting("B5"), marklore_core::export::PaperSize::B5);
        assert!(!legacy.group_counts);
        assert!(!legacy.reading_format);
        assert!(!legacy.new_note_properties);
        assert!(!legacy.stamp_modified);
        assert_eq!(
            legacy.property_template,
            marklore_core::ctxanchor::DEFAULT_PROPERTY_TEMPLATE
        );
        assert!(!legacy.cjk_emphasis);
        assert!(!legacy.show_source_button);
        assert_eq!(legacy.text_rendering, TextRendering::Auto);
        assert!(Settings::parse("reading_format=true\n").reading_format);
        assert!(!Settings::parse("reading_format=false\n").reading_format);
        assert!(Settings::parse("cjk_emphasis=true\n").cjk_emphasis);
        assert!(!Settings::parse("cjk_emphasis=false\n").cjk_emphasis);
        assert_eq!(Settings::parse("formula_edit=inline\n").formula_edit, FormulaEditMode::Inline);
        assert_eq!(Settings::parse("formula_edit=bogus\n").formula_edit, FormulaEditMode::Popover);
        assert_eq!(Settings::parse("text_rendering=subpixel\n").text_rendering, TextRendering::Subpixel);
        assert_eq!(Settings::parse("text_rendering=bogus\n").text_rendering, TextRendering::Auto);
    }

    #[test]
    fn property_template_round_trips_empty_multiline_and_utf16_limit() {
        let mut s = Settings::default();
        s.property_template = String::new();
        assert_eq!(Settings::parse(&s.serialize()).property_template, "");
        assert_eq!(Settings::parse("property_template=\"\"\n").property_template, "");

        let multiline = "  title: {title}  \nnote: \"a\\nb\"\npath: C:\\notes";
        s.property_template = multiline.to_string();
        assert_eq!(Settings::parse(&s.serialize()).property_template, multiline);

        let crlf = "a: 1\r\nb: 2\rc: 3";
        assert_eq!(normalize_property_template(crlf), "a: 1\nb: 2\nc: 3");

        // Surrogate pair (emoji, 2 UTF-16 code units) at boundary is not split.
        let long = format!("{}😀tail", "a".repeat(1999));
        let clamped = normalize_property_template(&long);
        assert_eq!(clamped.encode_utf16().count(), 1999);
        assert_eq!(clamped, "a".repeat(1999));
    }

    #[test]
    fn settings_normalize_invalid_and_out_of_range_values() {
        let parsed = Settings::parse(
            "zoom=999\n\
             theme=sepia\n\
             typeface=unknown\n\
             weight=600\n\
             reading_style=bogus\n\
             column_width=huge\n\
             table_style=fancy\n\
             table_width=narrow\n\
             library_placement=top\n\
             outline_placement=bottom\n\
             navigation_size=20\n\
             tab_size=8\n\
             link_preview=always\n\
             preview_mark=halo\n\
             smooth_scroll=fast\n\
             type_markdown=false\n\
             future_key=kept_ignored\n",
        );
        assert_eq!(parsed.body_size, BODY_SIZE_DEFAULT);
        assert_eq!(parsed.preview_size, PREVIEW_SIZE_DEFAULT);
        assert_eq!(parsed.theme, Theme::Light);
        assert_eq!(parsed.typeface, Typeface::Yahei);
        assert_eq!(parsed.weight, TextWeight::Step(550));
        assert_eq!(parsed.reading_style, ReadingStyle::Standard);
        assert_eq!(parsed.column_width, ColumnWidth::Fixed);
        assert_eq!(parsed.table_style, TableStyle::Soft);
        assert_eq!(parsed.table_width, TableWidth::Auto);
        assert_eq!(parsed.library_placement, LibraryPlacement::Left);
        assert_eq!(parsed.outline_placement, OutlinePlacement::Right);
        assert!(parsed.show_breadcrumb);
        assert_eq!(parsed.ui_size, UI_SIZE_MAX);
        assert_eq!(parsed.link_preview, LinkPreviewMode::Hover);
        assert_eq!(parsed.preview_mark, PreviewMark::Frame);
        assert_eq!(Settings::parse("preview_mark=underline\n").preview_mark, PreviewMark::Underline);
        assert_eq!(parsed.index_excerpt, IndexExcerptMode::Below);
        assert_eq!(Settings::parse("index_excerpt=hover\n").index_excerpt, IndexExcerptMode::Hover);
        assert_eq!(Settings::parse("index_excerpt=invalid\n").index_excerpt, IndexExcerptMode::Below);
        assert_eq!(parsed.smooth_scroll, SmoothScrollMode::All);
        assert!(!parsed.type_markdown);
    }

    #[test]
    fn typography_math_matches_electron_reference() {
        // Verified against Electron src/typography.js under ELECTRON_RUN_AS_NODE=1
        assert_eq!(reading_weight(TextWeight::Auto, 1.0, Theme::Light, Typeface::Serif), 550);
        assert_eq!(reading_weight(TextWeight::Auto, 1.25, Theme::Light, Typeface::Serif), 550);
        assert_eq!(reading_weight(TextWeight::Auto, 1.5, Theme::Light, Typeface::Serif), 500);
        assert_eq!(reading_weight(TextWeight::Auto, 1.0, Theme::Dark, Typeface::Serif), 350);
        assert_eq!(reading_weight(TextWeight::Auto, 1.5, Theme::Dark, Typeface::Serif), 350);
        assert_eq!(reading_weight(TextWeight::Auto, 1.0, Theme::Light, Typeface::Balanced), 450);
        assert_eq!(reading_weight(TextWeight::Auto, 1.5, Theme::Light, Typeface::Balanced), 400);
        assert_eq!(reading_weight(TextWeight::Auto, 1.0, Theme::Dark, Typeface::Balanced), 400);
        assert_eq!(reading_weight(TextWeight::Step(450), 2.0, Theme::Dark, Typeface::Serif), 450);
        assert_eq!(body_font_weight(450), 400);
        assert_eq!(body_font_weight(500), 500);
        assert_eq!(emphasis_weight(400), 600);
        assert_eq!(emphasis_weight(450), 650);
        assert_eq!(emphasis_weight(550), 750);

        for (step, strong_l, strong_c, head_l, head_c) in [
            (300u16, 450u16, 625u16, 425u16, 600u16),
            (350, 500, 675, 475, 650),
            (400, 550, 725, 525, 700),
            (450, 600, 775, 575, 750),
            (500, 650, 825, 625, 800),
            (550, 700, 875, 675, 850),
            (600, 750, 900, 725, 900),
        ] {
            let w = serif_weights(step);
            assert_eq!(w.body, SerifRoleWeight { weight: step, cjk: step + 100 });
            assert_eq!(w.strong, SerifRoleWeight { weight: strong_l, cjk: strong_c });
            assert_eq!(w.heading, SerifRoleWeight { weight: head_l, cjk: head_c });
        }

        let mut s = Settings::default();
        assert_eq!(s.column_width_px(16.0), 680.0);
        s.column_width = ColumnWidth::Measure;
        assert_eq!(s.column_width_px(16.0), 42.0 * 16.0);
        s.column_width = ColumnWidth::Window;
        assert_eq!(s.column_width_px(16.0), 56.0 * 16.0);
    }

    #[test]
    fn code_line_height_and_list_gaps_match_reading_styles() {
        let mut s = Settings::default();
        assert_eq!(s.reading_style, ReadingStyle::Standard);
        assert_eq!(s.code_line_height(), 1.65);
        s.reading_style = ReadingStyle::Relaxed;
        assert_eq!(s.code_line_height(), 1.65);
        s.reading_style = ReadingStyle::Compact;
        assert_eq!(s.code_line_height(), 1.5);

        assert!((ReadingStyle::Compact.list_item_gap_em() - 0.28).abs() < 1e-6);
        assert!((ReadingStyle::Standard.list_item_gap_em() - 0.35).abs() < 1e-6);
        assert!((ReadingStyle::Relaxed.list_item_gap_em() - 0.35 * 1.15).abs() < 1e-6);

        assert!((ReadingStyle::Compact.list_para_gap_em() - 0.95).abs() < 1e-6);
        assert!((ReadingStyle::Standard.list_para_gap_em() - 0.4).abs() < 1e-6);
        assert!((ReadingStyle::Relaxed.list_para_gap_em() - 0.4 * 1.15).abs() < 1e-6);

        assert!((ReadingStyle::Compact.math_gap_em() - 0.95).abs() < 1e-6);
        assert!((ReadingStyle::Standard.math_gap_em() - 1.05).abs() < 1e-6);
        assert!((ReadingStyle::Relaxed.math_gap_em() - 1.05 * 1.15).abs() < 1e-6);

        assert!((ReadingStyle::Compact.math_pair_gap_em() - 0.95).abs() < 1e-6);
        assert!((ReadingStyle::Standard.math_pair_gap_em() - 1.25).abs() < 1e-6);
        assert!((ReadingStyle::Relaxed.math_pair_gap_em() - 1.25 * 1.15).abs() < 1e-6);
    }

    #[test]
    fn body_size_style_and_dpr_weights_match_spec() {
        let mut s = Settings::default();
        assert_eq!(s.body_size, BODY_SIZE_DEFAULT);
        assert_eq!(s.preview_size, PREVIEW_SIZE_DEFAULT);
        s.body_size = 21;
        assert_eq!(s.body_size, 21);

        s.typeface = Typeface::Balanced;
        assert_eq!(s.body_font_weight_px(1.0), FontWeight(450.0));
        assert_eq!(s.body_font_weight_px(1.25), FontWeight(450.0));
        assert_eq!(s.body_font_weight_px(1.5), FontWeight(400.0));
        assert_eq!(s.body_font_weight_px(2.0), FontWeight(400.0));
        assert_eq!(s.emphasis_font_weight(1.0), FontWeight(650.0));
        assert_eq!(s.emphasis_font_weight(1.5), FontWeight(600.0));
        assert_eq!(s.heading_font_weight(1.0), FontWeight(650.0));
        assert_eq!(s.heading_font_weight(1.5), FontWeight(600.0));

        s.typeface = Typeface::Yahei;
        assert_eq!(s.body_font_weight_px(1.0), FontWeight::NORMAL);
        assert_eq!(s.emphasis_font_weight(1.0), FontWeight::BOLD);
        assert_eq!(s.heading_font_weight(1.0), FontWeight::SEMIBOLD);

        s.typeface = Typeface::Serif;
        // Serif Auto weights D apply identically at every display scale (no 2x special case).
        for dpr in [1.0, 1.25, 1.5, 1.75, 2.0, 3.5] {
            assert_eq!(s.body_font_weight_px(dpr), FontWeight(400.0));
            assert_eq!(s.emphasis_font_weight(dpr), FontWeight(750.0));
            assert_eq!(s.heading_font_weight(dpr), FontWeight(725.0));
        }

        s.theme = Theme::Dark;
        for dpr in [1.0, 1.25, 1.5, 1.75, 2.0, 3.5] {
            assert_eq!(s.body_font_weight_px(dpr), FontWeight(350.0));
            assert_eq!(s.emphasis_font_weight(dpr), FontWeight(750.0));
            assert_eq!(s.heading_font_weight(dpr), FontWeight(725.0));
        }

        // Explicit weight steps stay as chosen in light and dark, low and high DPI.
        for (weight, _, _) in TextWeight::CHOICES {
            let TextWeight::Step(step) = weight else { continue };
            s.weight = weight;
            for theme in [Theme::Light, Theme::Dark] {
                s.theme = theme;
                for dpr in [1.0, 1.5, 2.0, 3.5] {
                    assert_eq!(s.body_font_weight_px(dpr), FontWeight(step as f32));
                    assert_eq!(s.emphasis_font_weight(dpr), FontWeight((step + 150) as f32));
                    assert_eq!(s.heading_font_weight(dpr), FontWeight((step + 125) as f32));
                }
            }
        }
    }

    #[test]
    fn text_rendering_decide_matches_electron() {
        use gpui::TextRenderingMode;
        assert_eq!(TextRendering::Auto.to_gpui_mode(), TextRenderingMode::PlatformDefault);
        assert_eq!(TextRendering::Grayscale.to_gpui_mode(), TextRenderingMode::Grayscale);
        assert_eq!(TextRendering::Subpixel.to_gpui_mode(), TextRenderingMode::Subpixel);

        for scale in [1.0, 1.25, 1.5, 1.99] {
            assert_eq!(TextRendering::Auto.decide_effective(scale), TextRenderingMode::Subpixel);
            assert_eq!(TextRendering::Grayscale.decide_effective(scale), TextRenderingMode::Grayscale);
            assert_eq!(TextRendering::Subpixel.decide_effective(scale), TextRenderingMode::Subpixel);
        }
        for scale in [2.0, 2.5, 3.0] {
            assert_eq!(TextRendering::Auto.decide_effective(scale), TextRenderingMode::Grayscale);
            assert_eq!(TextRendering::Grayscale.decide_effective(scale), TextRenderingMode::Grayscale);
            assert_eq!(TextRendering::Subpixel.decide_effective(scale), TextRenderingMode::Subpixel);
        }
    }

    #[test]
    fn library_width_round_trips_and_clamps() {
        assert_eq!(Settings::default().library_width, None);
        assert!(!Settings::default().serialize().contains("library_width"));
        let s = Settings::parse("library_width=296\n");
        assert_eq!(s.library_width, Some(296));
        assert_eq!(Settings::parse(&s.serialize()).library_width, Some(296));
        assert_eq!(Settings::parse("library_width=90\n").library_width, Some(180));
        assert_eq!(Settings::parse("library_width=900\n").library_width, Some(400));
        assert_eq!(Settings::parse("library_width=wide\n").library_width, None);
    }

    #[test]
    fn library_roots_migrate_and_round_trip_in_order() {
        let a = Path::new("First");
        let b = Path::new("第二");
        let mut settings = Settings::parse("theme=dark\n");
        assert!(settings.migrate_library(Some(a)));
        let roots = settings.library_roots.as_mut().unwrap();
        assert!(!roots.add(a.to_owned()));
        if cfg!(windows) {
            assert!(!roots.add(PathBuf::from("FIRST")));
        }
        assert!(roots.add(b.to_owned()));
        assert!(!roots.move_by(a, -1));
        assert!(!roots.move_by(b, 1));
        roots.toggle(a);
        assert!(roots.move_by(b, -1));
        assert_eq!(roots.paths().collect::<Vec<_>>(), [b, a]);
        assert!(roots.folded(a));
        let mut restored = Settings::parse(&settings.serialize());
        assert_eq!(restored.library_roots, settings.library_roots);
        assert!(!restored.migrate_library(Some(a)));
        let roots = restored.library_roots.as_mut().unwrap();
        assert!(roots.remove(a));
        assert!(roots.remove(b));
        assert!(!roots.remove(b));
        let mut empty = Settings::parse(&restored.serialize());
        assert!(!empty.migrate_library(Some(a)));
        assert_eq!(empty.library_roots.unwrap().paths().count(), 0);
    }

    #[test]
    fn search_exclude_roundtrips_and_normalizes() {
        let mut s = Settings::default();
        s.search_exclude = vec![r"D:\notes\outputs".into(), r"C:\data\tmp".into()];
        let serialized = s.serialize();
        let parsed = Settings::parse(&serialized);
        assert_eq!(parsed.search_exclude, s.search_exclude);

        let dedup = Settings::parse(
            "search_exclude=relative/skip\n\
             search_exclude=C:\\Notes\\Outputs\\\n\
             searchExclude=c:/notes/outputs\n",
        );
        assert_eq!(dedup.search_exclude, vec![r"C:\Notes\Outputs\".to_string()]);
    }

    #[test]
    fn ai_libraries_roundtrip_apart_from_excluded() {
        let mut s = Settings::default();
        s.ai_libraries = vec![r"D:\notes".into()];
        s.search_exclude = vec![r"D:\notes\private".into()];
        let parsed = Settings::parse(&s.serialize());
        assert_eq!(parsed.ai_libraries, s.ai_libraries);
        assert_eq!(parsed.search_exclude, s.search_exclude);
        assert!(Settings::default().ai_libraries.is_empty());
    }

    #[test]
    fn settings_and_library_roots_follow_renames_moves_and_undo() {
        let mut s = Settings::default();
        s.search_exclude = vec![
            r"D:\Vault\Box\Sub".into(),
            r"D:\Vault\Other".into(),
        ];
        s.ai_libraries = vec![r"D:\Vault\Box".into()];
        let mut roots = LibraryRoots::default();
        roots.push(PathBuf::from(r"D:\Vault\Box"), true);
        roots.push(PathBuf::from(r"D:\Vault\Other"), false);

        // Folder rename with \\?\ verbatim prefixes
        let rename = vec![(
            PathBuf::from(r"\\?\D:\Vault\Box"),
            PathBuf::from(r"\\?\D:\Vault\BoxRenamed"),
        )];
        let alone = CaseTwins::read::<&Path>([]);
        assert_eq!(s.follow_moves(&rename, &alone), (true, true));
        assert_eq!(
            s.search_exclude,
            vec![r"D:\Vault\BoxRenamed\Sub".to_string(), r"D:\Vault\Other".to_string()]
        );
        assert_eq!(s.ai_libraries, vec![r"D:\Vault\BoxRenamed".to_string()]);
        assert!(roots.follow_moves(&rename, &alone));
        let paths: Vec<_> = roots.paths().map(|p| p.to_path_buf()).collect();
        assert_eq!(
            paths,
            vec![PathBuf::from(r"D:\Vault\BoxRenamed"), PathBuf::from(r"D:\Vault\Other")]
        );
        assert!(roots.folded(&PathBuf::from(r"D:\Vault\BoxRenamed")));

        // Folder move into Archive
        let mv = vec![(
            PathBuf::from(r"D:\Vault\BoxRenamed"),
            PathBuf::from(r"D:\Vault\Archive\BoxRenamed"),
        )];
        assert_eq!(s.follow_moves(&mv, &alone), (true, true));
        assert_eq!(
            s.search_exclude,
            vec![
                r"D:\Vault\Archive\BoxRenamed\Sub".to_string(),
                r"D:\Vault\Other".to_string()
            ]
        );
        assert_eq!(s.ai_libraries, vec![r"D:\Vault\Archive\BoxRenamed".to_string()]);

        // Undo move and rename
        let undo_mv = vec![(
            PathBuf::from(r"D:\Vault\Archive\BoxRenamed"),
            PathBuf::from(r"D:\Vault\BoxRenamed"),
        )];
        let undo_rn = vec![(
            PathBuf::from(r"D:\Vault\BoxRenamed"),
            PathBuf::from(r"D:\Vault\Box"),
        )];
        assert_eq!(s.follow_moves(&undo_mv, &alone), (true, true));
        assert_eq!(s.follow_moves(&undo_rn, &alone), (true, true));
        assert_eq!(
            s.search_exclude,
            vec![r"D:\Vault\Box\Sub".to_string(), r"D:\Vault\Other".to_string()]
        );
        assert_eq!(s.ai_libraries, vec![r"D:\Vault\Box".to_string()]);

        // Unrelated move leaves lists untouched
        assert_eq!(
            s.follow_moves(&[(
                PathBuf::from(r"D:\Vault\Unrelated"),
                PathBuf::from(r"D:\Vault\Moved")
            )], &alone),
            (false, false)
        );
    }

    #[test]
    fn startup_tabs_defaults_and_roundtrips() {
        assert_eq!(Settings::default().startup_tabs, StartupTabs::NotForFiles);
        for mode in StartupTabs::ALL {
            let mut s = Settings::default();
            s.startup_tabs = mode;
            assert_eq!(Settings::parse(&s.serialize()).startup_tabs, mode);
        }
        assert_eq!(StartupTabs::from_setting("bogus"), StartupTabs::NotForFiles);
    }

    #[test]
    fn outline_anchors_defaults_and_roundtrips() {
        assert_eq!(Settings::default().outline_anchors, OutlineAnchorsMode::Referenced);
        for mode in OutlineAnchorsMode::ALL {
            let mut s = Settings::default();
            s.outline_anchors = mode;
            let parsed = Settings::parse(&s.serialize());
            assert_eq!(parsed.outline_anchors, mode);
        }
        assert_eq!(OutlineAnchorsMode::from_setting("bogus"), OutlineAnchorsMode::Referenced);
    }

    #[test]
    fn edit_split_and_rich_edit_defaults_clamp_and_roundtrip() {
        let def = Settings::default();
        assert!(def.rich_edit);
        assert!(!def.edit_split);
        assert_eq!(def.split, SPLIT_DEFAULT);

        let parsed = Settings::parse("rich_edit=false\neditSplit=true\nsplit=10\n");
        assert!(!parsed.rich_edit);
        assert!(parsed.edit_split);
        assert_eq!(parsed.split, SPLIT_MIN);

        let high = Settings::parse("richEdit=0\nedit_split=1\nsplit=99\n");
        assert!(!high.rich_edit);
        assert!(high.edit_split);
        assert_eq!(high.split, SPLIT_MAX);

        let bad_split = Settings::parse("split=bogus\n");
        assert_eq!(bad_split.split, SPLIT_DEFAULT);

        let round = Settings::parse(&parsed.serialize());
        assert_eq!(round.rich_edit, parsed.rich_edit);
        assert_eq!(round.edit_split, parsed.edit_split);
        assert_eq!(round.split, parsed.split);
    }

    #[test]
    fn save_replaces_atomically_and_reports_errors() {
        let dir = std::env::temp_dir().join(format!("marklore-settings-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");

        let mut s1 = Settings::default();
        s1.body_size = 21;
        s1.split = 62;
        s1.save(&path).unwrap();
        assert_eq!(Settings::load(&path).body_size, 21);
        assert_eq!(Settings::load(&path).split, 62);

        let mut s2 = Settings::default();
        s2.body_size = 23;
        s2.split = 40;
        s2.save(&path).unwrap();
        assert_eq!(Settings::load(&path).body_size, 23);
        assert_eq!(Settings::load(&path).split, 40);

        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["marklore-gate.settings".to_string()]);

        let dir_target = dir.join("as-dir");
        std::fs::create_dir_all(&dir_target).unwrap();
        assert!(s2.save(&dir_target).is_err());
        let after_err: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!after_err.iter().any(|n| n.contains(".tmp.")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_retries_temp_name_collisions_without_removing_existing_file() {
        let dir = std::env::temp_dir().join(format!("marklore-settings-collide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");
        let pid = std::process::id();
        let stale = dir.join(format!("marklore-gate.settings.tmp.{pid}.0"));
        std::fs::write(&stale, "keep-me").unwrap();

        let mut s = Settings::default();
        s.body_size = 22;
        let mut seq = 0u64;
        s.save_with_seq(&path, || {
            let v = seq;
            seq += 1;
            v
        })
        .unwrap();

        assert_eq!(seq, 2);
        assert_eq!(Settings::load(&path).body_size, 22);
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), "keep-me");
        assert!(!dir.join(format!("marklore-gate.settings.tmp.{pid}.1")).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_collision_limit_leaves_existing_files_intact() {
        let dir = std::env::temp_dir().join(format!("marklore-settings-exhaust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");
        let pid = std::process::id();
        let stale = dir.join(format!("marklore-gate.settings.tmp.{pid}.7"));
        std::fs::write(&stale, "keep-me").unwrap();

        let s = Settings::default();
        let err = s.save_with_seq(&path, || 7).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), "keep-me");
        assert!(!path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serif_auto_weights_d_table_across_themes_roles_scripts_and_dprs() {
        let mut s = Settings::default();
        s.typeface = Typeface::Serif;
        s.weight = TextWeight::Auto;

        let expected = [
            (Theme::Light, (400u16, 500u16), (750u16, 900u16), (725u16, 875u16)),
            (Theme::Dark, (350, 450), (750, 900), (725, 875)),
        ];
        for (theme, (body_lat, body_cjk), (strong_lat, strong_cjk), (head_lat, head_cjk)) in expected {
            s.theme = theme;
            let table = serif_weights_for(TextWeight::Auto, theme);
            assert_eq!(table.body, SerifRoleWeight { weight: body_lat, cjk: body_cjk });
            assert_eq!(table.strong, SerifRoleWeight { weight: strong_lat, cjk: strong_cjk });
            assert_eq!(table.heading, SerifRoleWeight { weight: head_lat, cjk: head_cjk });
            assert_eq!(s.serif_weights_active(), Some(table));

            for dpr in [1.0f32, 1.75, 3.5] {
                assert_eq!(s.body_font_weight_px(dpr), FontWeight(body_lat as f32));
                assert_eq!(s.emphasis_font_weight(dpr), FontWeight(strong_lat as f32));
                assert_eq!(s.heading_font_weight(dpr), FontWeight(head_lat as f32));
            }
        }

        // Sans Auto stays unchanged across 1x, 1.75x, 3.5x.
        s.typeface = Typeface::Balanced;
        for (theme, dpr, body, strong) in [
            (Theme::Light, 1.0, 450.0, 650.0),
            (Theme::Light, 1.75, 400.0, 600.0),
            (Theme::Light, 3.5, 400.0, 600.0),
            (Theme::Dark, 1.0, 400.0, 600.0),
            (Theme::Dark, 1.75, 400.0, 600.0),
            (Theme::Dark, 3.5, 400.0, 600.0),
        ] {
            s.theme = theme;
            assert_eq!(s.serif_weights_active(), None);
            assert_eq!(s.body_font_weight_px(dpr), FontWeight(body));
            assert_eq!(s.emphasis_font_weight(dpr), FontWeight(strong));
            assert_eq!(s.heading_font_weight(dpr), FontWeight(strong));
        }
    }

    #[test]
    fn on_demand_and_system_font_settings_roundtrip_and_reset() {
        let mut s = Settings::default();
        assert_eq!(s.typeface, Typeface::Yahei);
        assert_eq!(s.ui_font, UiFont::Default);
        assert_eq!(s.code_font, CodeFont::JetBrains);
        assert!(s.reading_cjk.is_empty());
        assert!(s.reading_latin.is_empty());

        s.typeface = Typeface::SerifLiterata;
        assert!(s.typeface.is_serif_pairing());
        let parsed = Settings::parse(&s.serialize());
        assert_eq!(parsed.typeface, Typeface::SerifLiterata);

        s.typeface = Typeface::Kai;
        assert!(!s.typeface.is_serif_pairing());
        assert_eq!(Settings::parse(&s.serialize()).typeface, Typeface::Kai);

        let sys = Settings::parse(
            "typeface=system\n\
             reading_cjk=PingFang SC\n\
             reading_latin=Georgia\n\
             ui_font=system\n\
             ui_family=Microsoft YaHei\n\
             code_font=maple\n\
             code_family=\n",
        );
        assert_eq!(sys.typeface, Typeface::System);
        assert_eq!(sys.reading_cjk, "PingFang SC");
        assert_eq!(sys.reading_latin, "Georgia");
        assert_eq!(sys.ui_font, UiFont::System);
        assert_eq!(sys.ui_family, "Microsoft YaHei");
        assert_eq!(sys.code_font, CodeFont::Maple);
        let round = Settings::parse(&sys.serialize());
        assert_eq!(round.typeface, Typeface::System);
        assert_eq!(round.reading_cjk, "PingFang SC");
        assert_eq!(round.reading_latin, "Georgia");
        assert_eq!(round.ui_font, UiFont::System);
        assert_eq!(round.ui_family, "Microsoft YaHei");
        assert_eq!(round.code_font, CodeFont::Maple);

        assert_eq!(normalize_family_name("  PingFang SC  "), "PingFang SC");
        assert_eq!(normalize_family_name("\"PingFang SC\""), "");
        assert_eq!(normalize_family_name("'Inter Variable'"), "");
        assert_eq!(normalize_family_name("foo;bar"), "");
        let fallback = Settings::parse("typeface=system\nreading_cjk=\"Quoted\"\nui_font=system\nui_family=bad;name\n");
        assert_eq!(fallback.typeface, Typeface::Yahei);
        assert_eq!(fallback.ui_font, UiFont::Default);

        let mut reset_s = round;
        reset_s.body_size = 24;
        reset_s.cjk_emphasis = false;
        reset_s.reset_typography();
        assert_eq!(reset_s.typeface, Typeface::Yahei);
        assert_eq!(reset_s.ui_font, UiFont::System);
        assert_eq!(reset_s.code_font, CodeFont::Maple);
        assert!(reset_s.reading_cjk.is_empty());
        assert!(reset_s.reading_latin.is_empty());
        assert_eq!(reset_s.ui_family, "Microsoft YaHei");
        assert!(reset_s.code_family.is_empty());
        assert_eq!(reset_s.body_size, BODY_SIZE_DEFAULT);
        assert!(!reset_s.cjk_emphasis);
    }

    #[test]
    fn reset_typography_matches_default_and_preserves_wide_and_other_settings() {
        let d = Settings::default();
        let mut s = Settings {
            typeface: Typeface::Serif,
            reading_cjk: "PingFang SC".into(),
            reading_latin: "Georgia".into(),
            body_size: 24,
            weight: TextWeight::Step(500),
            reading_style: ReadingStyle::Compact,
            column_width: ColumnWidth::Window,
            wide: true,
            theme: Theme::Dark,
            ui_font: UiFont::System,
            ui_family: "Microsoft YaHei".into(),
            code_font: CodeFont::Maple,
            table_style: TableStyle::Grid,
            library_placement: LibraryPlacement::Right,
            ..Settings::default()
        };
        s.reset_typography();
        assert_eq!(s.typeface, d.typeface);
        assert_eq!(s.reading_cjk, d.reading_cjk);
        assert_eq!(s.reading_latin, d.reading_latin);
        assert_eq!(s.body_size, d.body_size);
        assert_eq!(s.weight, d.weight);
        assert_eq!(s.reading_style, d.reading_style);
        assert_eq!(s.column_width, d.column_width);
        assert!(s.wide);
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.ui_font, UiFont::System);
        assert_eq!(s.ui_family, "Microsoft YaHei");
        assert_eq!(s.code_font, CodeFont::Maple);
        assert_eq!(s.table_style, TableStyle::Grid);
        assert_eq!(s.library_placement, LibraryPlacement::Right);
    }

    #[test]
    fn text_weight_choices_and_legacy_600_parsing() {
        for (w, key, _) in TextWeight::CHOICES {
            assert_eq!(w.as_setting(), key);
            assert_eq!(TextWeight::parse_setting(key), Some(w));
            assert_eq!(TextWeight::from_setting(key), w);
        }
        assert!(!TextWeight::CHOICES.iter().any(|(_, key, _)| *key == "600"));
        assert_eq!(TextWeight::parse_setting("600"), Some(TextWeight::Step(550)));
        assert_eq!(TextWeight::parse_setting(" 600 "), Some(TextWeight::Step(550)));
        assert_eq!(TextWeight::from_setting("600"), TextWeight::Step(550));
        for bad in ["", "250", "650", "bold"] {
            assert_eq!(TextWeight::parse_setting(bad), None, "{bad:?}");
            assert_eq!(TextWeight::from_setting(bad), TextWeight::Auto, "{bad:?}");
        }
    }

    #[test]
    fn preview_size_clamps_legacy_converts_and_round_trip_keeps_unknown_keys() {
        assert_eq!(Settings::default().preview_size, PREVIEW_SIZE_DEFAULT);
        assert_eq!(Settings::parse("body_size=20\n").body_size, 20);
        assert_eq!(Settings::parse("bodySize=22\n").body_size, 22);
        assert_eq!(Settings::parse("body_size=1\n").body_size, BODY_SIZE_MIN);
        assert_eq!(Settings::parse("body_size=99\n").body_size, BODY_SIZE_MAX);
        assert_eq!(Settings::parse("preview_size=12\n").preview_size, 12);
        assert_eq!(Settings::parse("previewSize=24\n").preview_size, 24);
        assert_eq!(Settings::parse("preview_size=1\n").preview_size, PREVIEW_SIZE_MIN);
        assert_eq!(Settings::parse("preview_size=99\n").preview_size, PREVIEW_SIZE_MAX);
        assert_eq!(Settings::parse("preview_size=nope\n").preview_size, PREVIEW_SIZE_DEFAULT);

        // Owner's old file: zoom=50, preview_zoom=50, typeface=kai, navigation_size=10, tab_size=10 -> 9, 5, 10.
        let owner = Settings::parse("zoom=50\npreview_zoom=50\ntypeface=kai\nnavigation_size=10\ntab_size=10\n");
        assert_eq!(owner.body_size, 9);
        assert_eq!(owner.preview_size, 5);
        assert_eq!(owner.ui_size, 10);
        assert!(owner.unknown_keys.is_empty());
        // Serif pairing uses legacy base 16 instead of 18; Electron camelCase keys convert alike.
        let serif = Settings::parse("zoom=100\npreviewZoom=50\ntypeface=serif\nnavigationSize=13\ntabSize=11\n");
        assert_eq!(serif.body_size, 16);
        assert_eq!(serif.preview_size, 8);
        assert_eq!(serif.ui_size, 13);
        assert!(serif.unknown_keys.is_empty());
        // Legacy preview_zoom clamps to 50..=200 before multiplying; 0 or invalid falls back to 100%.
        assert_eq!(Settings::parse("preview_zoom=20\n").preview_size, 9);
        assert_eq!(Settings::parse("preview_zoom=-10\n").preview_size, 9);
        assert_eq!(Settings::parse("preview_zoom=300\n").preview_size, 36);
        assert_eq!(Settings::parse("preview_zoom=0\n").preview_size, 18);
        assert_eq!(Settings::parse("preview_zoom=nope\n").preview_size, 18);
        // Halves go up, whatever the product looks like as a float.
        assert_eq!(Settings::parse("zoom=60\npreview_zoom=125\n").preview_size, 14);
        // The old file had no line for 100 percent.
        let bare = Settings::parse("typeface=serif\n");
        assert_eq!((bare.body_size, bare.preview_size), (16, 16));
        // New keys win over legacy keys when both are present.
        let both = Settings::parse("body_size=15\npreview_size=11\nui_size=13\nzoom=200\npreview_zoom=50\nnavigation_size=10\ntab_size=10\n");
        assert_eq!(both.body_size, 15);
        assert_eq!(both.preview_size, 11);
        assert_eq!(both.ui_size, 13);
        assert!(both.unknown_keys.is_empty());
        // Partial legacy keys: only preview_zoom converts preview_size; others stay default.
        let partial = Settings::parse("preview_zoom=120\n");
        assert_eq!(partial.body_size, BODY_SIZE_DEFAULT);
        assert_eq!(partial.preview_size, 22);
        assert_eq!(partial.ui_size, UI_SIZE_DEFAULT);
        // Serialized output writes only the new keys.
        let ser = owner.serialize();
        assert!(ser.contains("body_size=9\n"));
        assert!(ser.contains("preview_size=5\n"));
        assert!(ser.contains("ui_size=10\n"));
        assert!(!ser.contains("\nzoom="));
        assert!(!ser.starts_with("zoom="));
        assert!(!ser.contains("preview_zoom="));
        assert!(!ser.contains("navigation_size="));
        assert!(!ser.contains("tab_size="));

        let dir = std::env::temp_dir().join(format!("marklore-settings-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("marklore-gate.settings");
        std::fs::write(&file, "zoom=110\nfuture_flag=enabled\nanother_unknown=42\n").unwrap();

        let mut loaded = Settings::load(&file);
        assert_eq!(loaded.body_size, 20);
        assert_eq!(loaded.preview_size, 20);
        loaded.preview_size = 25;
        loaded.save(&file).unwrap();

        let reloaded = Settings::load(&file);
        assert_eq!(reloaded.body_size, 20);
        assert_eq!(reloaded.preview_size, 25);
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.contains("future_flag=enabled\n"));
        assert!(raw.contains("another_unknown=42\n"));
        assert!(!raw.contains("zoom=110\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wide_setting_parses_serializes_and_expands_column_width() {
        let mut s = Settings::default();
        assert!(!s.wide);
        let bom_parsed = Settings::parse("\u{feff}wide=true\ncolumn_width=fixed\n");
        assert!(bom_parsed.wide);
        assert!(bom_parsed.serialize().contains("wide=true\n"));

        set_wide_column_px(1080.0);
        assert_eq!(s.narrow_column_width_px(16.0), 680.0);
        assert_eq!(s.column_width_px(16.0), 680.0);
        s.wide = true;
        assert_eq!(s.column_width_px(16.0), 1080.0);
        set_wide_column_px(0.0);
    }

    #[test]
    fn color_memory_round_trips_normalizes_and_loads_legacy_defaults() {
        use marklore_core::htmlmark::{HIGHLIGHT_COLORS, PaintKind, TEXT_COLORS};

        let def = Settings::default();
        assert_eq!(def.highlight_color, None);
        assert_eq!(def.text_color, None);
        assert!(!def.serialize().contains("highlight_color"));
        assert!(!def.serialize().contains("text_color"));

        // Legacy settings files without color keys load unchanged and fall back to palette defaults.
        let legacy = Settings::parse("zoom=110\ntheme=dark\n");
        assert_eq!(legacy.body_size, 20);
        assert_eq!(legacy.highlight_color, None);
        assert_eq!(legacy.text_color, None);

        // Parse normalizes #RGB / uppercase hex and ignores invalid color strings.
        let parsed = Settings::parse("highlightColor=#BDE0BF\ntext_color=#28A\n");
        assert_eq!(parsed.highlight_color.as_deref(), Some("#bde0bf"));
        assert_eq!(parsed.text_color.as_deref(), Some("#2288aa"));
        let round = Settings::parse(&parsed.serialize());
        assert_eq!(round.highlight_color, parsed.highlight_color);
        assert_eq!(round.text_color, parsed.text_color);

        let invalid = Settings::parse("highlight_color=red\ntextColor=#12345\n");
        assert_eq!(invalid.highlight_color, None);
        assert_eq!(invalid.text_color, None);

        // Save/load round-trip via remembered_color & save_remembered_color.
        let prev = current();
        set(Settings::default());
        assert_eq!(remembered_color(PaintKind::Highlight), HIGHLIGHT_COLORS[0].1);
        assert_eq!(remembered_color(PaintKind::Color), TEXT_COLORS[0].1);

        let dir = std::env::temp_dir().join(format!("marklore-settings-color-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");

        save_remembered_color(&path, PaintKind::Highlight, "#BDE0BF").unwrap();
        save_remembered_color(&path, PaintKind::Color, "#286ba0").unwrap();
        assert_eq!(remembered_color(PaintKind::Highlight), "#bde0bf");
        assert_eq!(remembered_color(PaintKind::Color), "#286ba0");

        let reloaded = Settings::load(&path);
        assert_eq!(reloaded.highlight_color.as_deref(), Some("#bde0bf"));
        assert_eq!(reloaded.text_color.as_deref(), Some("#286ba0"));
        let _ = std::fs::remove_dir_all(&dir);
        set(prev);
    }

    #[test]
    fn window_bounds_round_trips_and_rejects_invalid() {
        let def = Settings::default();
        assert_eq!(def.window_bounds, None);
        assert!(!def.serialize().contains("window_bounds"));

        let parsed = Settings::parse("window_bounds=-120,40,1440,900,1\n");
        assert_eq!(
            parsed.window_bounds,
            Some(SavedWindowBounds {
                x: -120,
                y: 40,
                width: 1440,
                height: 900,
                maximized: true,
            })
        );
        let round = Settings::parse(&parsed.serialize());
        assert_eq!(round.window_bounds, parsed.window_bounds);

        let camel = Settings::parse("windowBounds=10,20,860,620,false\n");
        assert_eq!(
            camel.window_bounds,
            Some(SavedWindowBounds {
                x: 10,
                y: 20,
                width: 860,
                height: 620,
                maximized: false,
            })
        );

        for bad in [
            "window_bounds=0,0,0,600,0\n",
            "window_bounds=0,0,800,0,0\n",
            "window_bounds=10,20,800,600\n",
            "window_bounds=10,20,800,600,2\n",
            "window_bounds=abc,20,800,600,0\n",
        ] {
            assert_eq!(Settings::parse(bad).window_bounds, None, "bad: {bad}");
        }

        assert!(SavedWindowBounds::from_gpui(gpui::WindowBounds::Windowed(gpui::Bounds::default())).is_none());
        let gpui_max = gpui::WindowBounds::Maximized(gpui::Bounds::new(
            gpui::point(gpui::px(50.0), gpui::px(60.0)),
            gpui::size(gpui::px(1100.0), gpui::px(760.0)),
        ));
        assert_eq!(
            SavedWindowBounds::from_gpui(gpui_max),
            Some(SavedWindowBounds {
                x: 50,
                y: 60,
                width: 1100,
                height: 760,
                maximized: true,
            })
        );

        let prev = current();
        set(Settings::default());
        let dir = std::env::temp_dir().join(format!("marklore-settings-winbounds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");
        let wb = SavedWindowBounds {
            x: 120,
            y: 80,
            width: 860,
            height: 620,
            maximized: false,
        };
        let saved = |display: Option<&str>| {
            save_window_bounds(&path, wb, display.map(str::to_string)).unwrap();
            let read = Settings::load(&path);
            assert_eq!(read.window_bounds, Some(wb));
            read.window_display
        };
        assert_eq!(saved(None), None);
        // The same bounds on another monitor are a change of their own.
        assert_eq!(saved(Some("left-monitor")).as_deref(), Some("left-monitor"));
        assert_eq!(saved(Some("right-monitor")).as_deref(), Some("right-monitor"));
        assert_eq!(saved(None), None);
        let _ = std::fs::remove_dir_all(&dir);
        set(prev);
    }

    #[test]
    fn language_setting_defaults_parses_and_round_trips() {
        let def = Settings::default();
        assert_eq!(def.language, Language::Auto);
        assert!(def.serialize().contains("language=auto\n"));

        for (raw, expected) in [
            ("auto", Language::Auto),
            ("zh", Language::Zh),
            ("en", Language::En),
            ("EN", Language::En),
            ("bogus", Language::Auto),
        ] {
            let parsed = Settings::parse(&format!("language={raw}\n"));
            assert_eq!(parsed.language, expected, "raw={raw}");
            assert_eq!(Settings::parse(&parsed.serialize()).language, expected);
        }
    }

    #[test]
    fn show_source_button_defaults_off_and_round_trips() {
        let def = Settings::default();
        assert!(!def.show_source_button);
        assert!(def.serialize().contains("show_source_button=false\n"));

        // Old settings file without the field loads with off.
        let legacy = Settings::parse("zoom=110\ntheme=dark\nedit_split=true\n");
        assert!(!legacy.show_source_button);
        assert!(legacy.edit_split);

        for raw in ["show_source_button=true\n", "show_source_button=1\n", "showSourceButton=on\n"] {
            let parsed = Settings::parse(raw);
            assert!(parsed.show_source_button, "raw={raw}");
            assert!(Settings::parse(&parsed.serialize()).show_source_button);
        }
        for raw in ["show_source_button=false\n", "show_source_button=0\n", "showSourceButton=bogus\n"] {
            let parsed = Settings::parse(raw);
            assert!(!parsed.show_source_button, "raw={raw}");
            assert!(!Settings::parse(&parsed.serialize()).show_source_button);
        }
    }

    #[test]
    fn macos_default_fonts_resolve_pingfang_and_menlo() {
        let mut s = Settings::default();
        s.typeface = Typeface::Yahei;
        let mac_installed = |name: &str| {
            matches!(name, "PingFang SC" | "Menlo" | "Songti SC" | "Helvetica")
        };
        let resolved = resolve_reading_and_code_fonts(&s, mac_installed, FontPackReady::default());
        assert_eq!(resolved.primary, "PingFang SC");
        assert_eq!(resolved.cjk, "PingFang SC");
        assert_eq!(resolved.mono_primary, "Menlo");
        assert!(resolved.mono_fallbacks.iter().any(|f| f == "PingFang SC"));
    }

    #[test]
    fn windows_settings_file_loads_cleanly_on_macos_fonts() {
        let win_saved = concat!(
            "typeface=yahei\n",
            "reading_cjk=Microsoft YaHei\n",
            "reading_latin=Segoe UI\n",
            "code_font=maple\n",
            "code_family=Consolas\n",
        );
        let parsed = Settings::parse(win_saved);
        assert_eq!(parsed.typeface, Typeface::Yahei);
        assert_eq!(parsed.reading_cjk, "Microsoft YaHei");
        assert_eq!(parsed.code_font, CodeFont::Maple);
        let mac_installed = |name: &str| matches!(name, "PingFang SC" | "Menlo" | "Songti SC");
        let resolved = resolve_reading_and_code_fonts(&parsed, mac_installed, FontPackReady::default());
        assert_eq!(resolved.primary, "PingFang SC");
        assert_eq!(resolved.cjk, "PingFang SC");
        assert_eq!(resolved.mono_primary, "Menlo");

        let mut sys = parsed;
        sys.typeface = Typeface::System;
        let sys_resolved = resolve_reading_and_code_fonts(&sys, mac_installed, FontPackReady::default());
        assert_eq!(sys_resolved.primary, "PingFang SC");
        assert_eq!(sys_resolved.cjk, "PingFang SC");
        assert_eq!(sys_resolved.mono_primary, "Menlo");
    }

    #[test]
    fn last_update_check_round_trips_and_persists() {
        let def = Settings::default();
        assert_eq!(def.last_update_check, None);
        assert!(!def.serialize().contains("last_update_check"));

        let parsed = Settings::parse("last_update_check=1700000000\n");
        assert_eq!(parsed.last_update_check, Some(1_700_000_000));
        assert_eq!(Settings::parse(&parsed.serialize()).last_update_check, Some(1_700_000_000));

        let camel = Settings::parse("lastUpdateCheck=1700000001\n");
        assert_eq!(camel.last_update_check, Some(1_700_000_001));

        for bad in [
            "last_update_check=0\n",
            "last_update_check=-1\n",
            "last_update_check=abc\n",
        ] {
            assert_eq!(Settings::parse(bad).last_update_check, None, "bad: {bad}");
        }

        let prev = current();
        set(Settings::default());
        let dir = std::env::temp_dir().join(format!("marklore-settings-updchk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.settings");
        save_last_update_check(&path, 1_700_000_123).unwrap();
        assert_eq!(Settings::load(&path).last_update_check, Some(1_700_000_123));
        let _ = std::fs::remove_dir_all(&dir);
        set(prev);
    }
}
