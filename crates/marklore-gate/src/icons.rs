//! Unified 24x24 stroke-1.6 SVG icon set (`DESIGN.md` §8) ported from
//! Marklore Electron (`src/icons.js`, MIT, see `THIRD_PARTY.md`), plus the
//! extra chrome icons specified in `DESIGN.md` §8.

use gpui::prelude::*;
use gpui::{AnyElement, Div, ElementId, Hsla, Stateful, Svg, div, px, svg};

use crate::shell_style::radius;

pub const COMPACT_BOX: f32 = 24.0;
pub const COMPACT_GLYPH: f32 = 12.0;
pub const STANDARD_GLYPH: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum Icon {
    InlineMath,
    MathBlock,
    Rule,
    AlignLeft,
    AlignCenter,
    AlignRight,
    Highlight,
    TextColor,
    Pencil,
    Undo,
    Redo,
    ListBullet,
    ListOrdered,
    Task,
    Quote,
    CodeBlock,
    Link,
    Image,
    Table,
    Copy,
    Check,
    Export,
    Width,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    Outline,
    FoldExpand,
    FoldCollapse,
    Settings,
    Eye,
    Sidebar,
    Plus,
    Calendar,
    Clock,
    Tag,
    Text,
    Notebook,
    Properties,
    Minus,
    Backlink,
    Close,
    Folder,
    Open,
    Save,
    Refresh,
    FullScreen,
    ExitFullScreen,
    Minimize,
    Maximize,
    Restore,
    Theme,
    Comment,
    Spark,
    SortNeutral,
    SortAsc,
    SortDesc,
    ExternalLink,
    Bold,
    Italic,
    Strike,
    Code,
    Info,
    Expand,
    Home,
    Details,
    Footnote,
    Pin,
    ResizeCorner,
}

macro_rules! svg_icon {
    ($body:expr) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">"#,
            $body,
            "</svg>"
        )
        .as_bytes()
    };
}

impl Icon {
    #[allow(dead_code)]
    pub const ALL: [Self; 70] = [
        Self::InlineMath,
        Self::MathBlock,
        Self::Rule,
        Self::AlignLeft,
        Self::AlignCenter,
        Self::AlignRight,
        Self::Highlight,
        Self::TextColor,
        Self::Pencil,
        Self::Undo,
        Self::Redo,
        Self::ListBullet,
        Self::ListOrdered,
        Self::Task,
        Self::Quote,
        Self::CodeBlock,
        Self::Link,
        Self::Image,
        Self::Table,
        Self::Copy,
        Self::Check,
        Self::Export,
        Self::Width,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::ChevronUp,
        Self::ChevronDown,
        Self::Outline,
        Self::FoldExpand,
        Self::FoldCollapse,
        Self::Settings,
        Self::Eye,
        Self::Sidebar,
        Self::Plus,
        Self::Calendar,
        Self::Clock,
        Self::Tag,
        Self::Text,
        Self::Notebook,
        Self::Properties,
        Self::Minus,
        Self::Backlink,
        Self::Close,
        Self::Folder,
        Self::Open,
        Self::Save,
        Self::Refresh,
        Self::FullScreen,
        Self::ExitFullScreen,
        Self::Minimize,
        Self::Maximize,
        Self::Restore,
        Self::Theme,
        Self::Comment,
        Self::Spark,
        Self::SortNeutral,
        Self::SortAsc,
        Self::SortDesc,
        Self::ExternalLink,
        Self::Bold,
        Self::Italic,
        Self::Strike,
        Self::Code,
        Self::Info,
        Self::Expand,
        Self::Home,
        Self::Details,
        Self::Footnote,
        Self::Pin,
        Self::ResizeCorner,
    ];

    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InlineMath => "inlineMath",
            Self::MathBlock => "mathBlock",
            Self::Rule => "rule",
            Self::AlignLeft => "alignLeft",
            Self::AlignCenter => "alignCenter",
            Self::AlignRight => "alignRight",
            Self::Highlight => "highlight",
            Self::TextColor => "textColor",
            Self::Pencil => "pencil",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::ListBullet => "listBullet",
            Self::ListOrdered => "listOrdered",
            Self::Task => "task",
            Self::Quote => "quote",
            Self::CodeBlock => "codeBlock",
            Self::Link => "link",
            Self::Image => "image",
            Self::Table => "table",
            Self::Copy => "copy",
            Self::Check => "check",
            Self::Export => "export",
            Self::Width => "width",
            Self::ChevronLeft => "chevronLeft",
            Self::ChevronRight => "chevronRight",
            Self::ChevronUp => "chevronUp",
            Self::ChevronDown => "chevronDown",
            Self::Outline => "outline",
            Self::FoldExpand => "foldExpand",
            Self::FoldCollapse => "foldCollapse",
            Self::Settings => "settings",
            Self::Eye => "eye",
            Self::Sidebar => "sidebar",
            Self::Plus => "plus",
            Self::Calendar => "calendar",
            Self::Clock => "clock",
            Self::Tag => "tag",
            Self::Text => "text",
            Self::Notebook => "notebook",
            Self::Properties => "properties",
            Self::Minus => "minus",
            Self::Backlink => "backlink",
            Self::Close => "close",
            Self::Folder => "folder",
            Self::Open => "open",
            Self::Save => "save",
            Self::Refresh => "refresh",
            Self::FullScreen => "fullScreen",
            Self::ExitFullScreen => "exitFullScreen",
            Self::Minimize => "minimize",
            Self::Maximize => "maximize",
            Self::Restore => "restore",
            Self::Theme => "theme",
            Self::Comment => "comment",
            Self::Spark => "spark",
            Self::SortNeutral => "sortNeutral",
            Self::SortAsc => "sortAsc",
            Self::SortDesc => "sortDesc",
            Self::ExternalLink => "externalLink",
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::Strike => "strike",
            Self::Code => "code",
            Self::Info => "info",
            Self::Expand => "expand",
            Self::Home => "home",
            Self::Details => "details",
            Self::Footnote => "footnote",
            Self::Pin => "pin",
            Self::ResizeCorner => "resizeCorner",
        }
    }

    pub const fn svg_bytes(self) -> &'static [u8] {
        match self {
            Self::InlineMath => svg_icon!(r#"<path d="M4 6 1 12l3 6m16-12 3 6-3 6M9 9l6 6m0-6-6 6"/>"#),
            Self::MathBlock => svg_icon!(r#"<path d="M18 5H6l7 7-7 7h12"/>"#),
            Self::Rule => svg_icon!(r#"<path d="M3 12h18"/>"#),
            Self::AlignLeft => svg_icon!(r#"<path d="M4 4v16"/><rect x="7" y="8" width="9" height="8" rx="1"/>"#),
            Self::AlignCenter => svg_icon!(r#"<path d="M12 4v4m0 8v4"/><rect x="7" y="8" width="10" height="8" rx="1"/>"#),
            Self::AlignRight => svg_icon!(r#"<path d="M20 4v16"/><rect x="8" y="8" width="9" height="8" rx="1"/>"#),
            Self::Highlight => svg_icon!(r#"<path d="m14 3 7 7-8 8-7-7 8-8ZM6 11l-3 6 4 4 6-3M3 21h7"/>"#),
            Self::TextColor => svg_icon!(r#"<path d="m6 17 6-14 6 14M8 12h8M4 21h16"/>"#),
            Self::Pencil => svg_icon!(r#"<path d="m15 4 5 5M4 20l5-1L21 7a2 2 0 0 0-5-5L4 14Z"/>"#),
            Self::Undo => svg_icon!(r#"<path d="M9 5 4 10l5 5M4 10h10a6 6 0 0 1 0 12"/>"#),
            Self::Redo => svg_icon!(r#"<path d="m15 5 5 5-5 5m5-5H10a6 6 0 0 0 0 12"/>"#),
            Self::ListBullet => svg_icon!(r#"<path d="M9 6h12M9 12h12M9 18h12M3 6h1M3 12h1M3 18h1"/>"#),
            Self::ListOrdered => svg_icon!(r#"<path d="M10 6h11M10 12h11M10 18h11M3 3h1v6M3 9h3M3 13c4-2 4 1 1 3l-1 2h4"/>"#),
            Self::Task => svg_icon!(r#"<rect x="3" y="5" width="7" height="7" rx="1"/><path d="m4 8 2 2 5-6M14 8h7M3 18h18"/>"#),
            Self::Quote => svg_icon!(r#"<path d="M10 6H4v7h6V6Zm0 7c0 4-2 6-5 6M20 6h-6v7h6V6Zm0 7c0 4-2 6-5 6"/>"#),
            Self::CodeBlock => svg_icon!(r#"<rect x="2" y="4" width="20" height="16" rx="2"/><path d="m8 9-3 3 3 3m8-6 3 3-3 3m-3-7-2 10"/>"#),
            Self::Link => svg_icon!(r#"<path d="m10 14 4-4m-6 2-2 2a4 4 0 0 0 6 6l3-3m1-5 2-2a4 4 0 0 0-6-6L9 7"/>"#),
            Self::Image => svg_icon!(r#"<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8" cy="8" r="1.5"/><path d="m3 17 5-5 4 4 4-6 5 7"/>"#),
            Self::Table => svg_icon!(r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18M3 14h18M9 4v16M15 4v16"/>"#),
            Self::Copy => svg_icon!(r#"<rect x="8" y="8" width="12" height="13" rx="2"/><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3"/>"#),
            Self::Check => svg_icon!(r#"<path d="m5 12 4 4L19 6"/>"#),
            Self::Export => svg_icon!(r#"<path d="M12 15V3m-4 4 4-4 4 4M5 12v7a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-7"/>"#),
            Self::Width => svg_icon!(r#"<path d="M3 5v14M21 5v14M6 12h12m-9-3-3 3 3 3m6-6 3 3-3 3"/>"#),
            Self::ChevronLeft => svg_icon!(r#"<path d="m14 6-6 6 6 6"/>"#),
            Self::ChevronRight => svg_icon!(r#"<path d="m10 6 6 6-6 6"/>"#),
            Self::ChevronUp => svg_icon!(r#"<path d="m18 15-6-6-6 6"/>"#),
            Self::ChevronDown => svg_icon!(r#"<path d="m6 9 6 6 6-6"/>"#),
            Self::Outline => svg_icon!(r#"<path d="M8 6h13M8 12h13M8 18h9"/><circle cx="3.5" cy="6" r="0.9" fill="black" stroke="none"/><circle cx="3.5" cy="12" r="0.9" fill="black" stroke="none"/><circle cx="3.5" cy="18" r="0.9" fill="black" stroke="none"/>"#),
            Self::FoldExpand => svg_icon!(r#"<rect x="5" y="5" width="14" height="14" rx="2"/><path d="M12 9v6M9 12h6"/>"#),
            Self::FoldCollapse => svg_icon!(r#"<rect x="5" y="5" width="14" height="14" rx="2"/><path d="M9 12h6"/>"#),
            Self::Settings => svg_icon!(r#"<path d="M4 7h2M12 7h8M4 17h8M18 17h2"/><circle cx="9" cy="7" r="3"/><circle cx="15" cy="17" r="3"/>"#),
            Self::Eye => svg_icon!(r#"<path d="M2.5 12c2.6-4.5 5.7-6.8 9.5-6.8s6.9 2.3 9.5 6.8c-2.6 4.5-5.7 6.8-9.5 6.8S5.1 16.5 2.5 12Z"/><circle cx="12" cy="12" r="3"/>"#),
            Self::Sidebar => svg_icon!(r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16M5.7 8h.6m-.6 4h.6m-.6 4h.6"/>"#),
            Self::Plus => svg_icon!(r#"<path d="M12 5v14M5 12h14"/>"#),
            Self::Calendar => svg_icon!(r#"<rect x="3.5" y="5" width="17" height="15" rx="2"/><path d="M3.5 10h17M8 3v4m8-4v4"/>"#),
            Self::Clock => svg_icon!(r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>"#),
            Self::Tag => svg_icon!(r#"<path d="M3.5 12.5V4.5a1 1 0 0 1 1-1h8l8 8-9 9-8-8Z"/><circle cx="8.5" cy="8.5" r="1.3"/>"#),
            Self::Text => svg_icon!(r#"<path d="M5 7V5h14v2M12 5v14m-3 0h6"/>"#),
            Self::Notebook => svg_icon!(r#"<path d="M6 3.5h12a1 1 0 0 1 1 1v15a1 1 0 0 1-1 1H6Z"/><path d="M9 3.5v17M4 8h4m-4 4h4m-4 4h4"/>"#),
            Self::Properties => svg_icon!(r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2"/><path d="M7 9.5h3m3 0h4M7 14.5h3m3 0h4"/>"#),
            Self::Minus => svg_icon!(r#"<path d="M5 12h14"/>"#),
            Self::Backlink => svg_icon!(r#"<path d="M20 12H9m4-5-5 5 5 5M4 5v14"/>"#),
            Self::Close => svg_icon!(r#"<path d="m6.5 6.5 11 11m0-11-11 11"/>"#),
            Self::Folder => svg_icon!(r#"<path d="M3 8V5.5A1.5 1.5 0 0 1 4.5 4H9l2 3h8.5A1.5 1.5 0 0 1 21 8.5v10a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5V8Z"/><path d="M3 10h18"/>"#),
            Self::Open => svg_icon!(r#"<path d="M14 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-5M13 11l8-8m-6 0h6v6"/>"#),
            Self::Save => svg_icon!(r#"<path d="M18 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V6l-3-3Z"/><path d="M7 3v6h9V3M7 21v-7h10v7M13 5v2"/>"#),
            Self::Refresh => svg_icon!(r#"<path d="M20 9a8.3 8.3 0 0 0-14-3L3 9m0-5v5h5M4 15a8.3 8.3 0 0 0 14 3l3-3m0 5v-5h-5"/>"#),
            Self::FullScreen => svg_icon!(r#"<path d="M4 9V4h5m6 0h5v5m0 6v5h-5m-6 0H4v-5"/>"#),
            Self::ExitFullScreen => svg_icon!(r#"<path d="M9 4v5H4m11-5v5h5m0 6h-5v5m-6 0v-5H4"/>"#),
            Self::Minimize => svg_icon!(r#"<path d="M6.5 12h11"/>"#),
            Self::Maximize => svg_icon!(r#"<rect x="6.5" y="6.5" width="11" height="11" rx="1"/>"#),
            Self::Restore => svg_icon!(r#"<rect x="6.5" y="8.5" width="9" height="9" rx="1"/><path d="M9 6.5h7.5a1 1 0 0 1 1 1V15"/>"#),
            Self::Theme => svg_icon!(r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 3.5v17M12 3.5a8.5 8.5 0 0 1 0 17Z" fill="black" stroke="none"/>"#),
            Self::Comment => svg_icon!(r#"<path d="M5 5h14a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-8l-4 3.5V16H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1Z"/>"#),
            Self::Spark => svg_icon!(r#"<path d="M12 3.5c.7 4.6 2.4 6.3 7 7-4.6.7-6.3 2.4-7 7-.7-4.6-2.4-6.3-7-7 4.6-.7 6.3-2.4 7-7Z"/><path d="M19 3v3M17.5 4.5h3"/>"#),
            Self::SortNeutral => svg_icon!(r#"<path d="m8 9 4-4 4 4m-8 6 4 4 4-4"/>"#),
            Self::SortAsc => svg_icon!(r#"<path d="M12 19V5m-5 5 5-5 5 5"/>"#),
            Self::SortDesc => svg_icon!(r#"<path d="M12 5v14m-5-5 5 5 5-5"/>"#),
            Self::ExternalLink => svg_icon!(r#"<path d="M14 4h6v6M10 14 20 4M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#),
            Self::Bold => svg_icon!(r#"<path d="M7 5h6a3.5 3.5 0 0 1 0 7H7V5Zm0 7h7a3.5 3.5 0 0 1 0 7H7v-7Z"/>"#),
            Self::Italic => svg_icon!(r#"<path d="M11 5h6M7 19h6M14 5l-4 14"/>"#),
            Self::Strike => svg_icon!(r#"<path d="M5 12h14M16 7.5C15.5 6 14 5 12 5c-2.5 0-4 1.3-4 3 0 3.2 8 2.4 8 6.5 0 2-1.8 3.5-4.2 3.5-2.2 0-3.8-1-4.3-2.5"/>"#),
            Self::Code => svg_icon!(r#"<path d="m8 7-5 5 5 5M16 7l5 5-5 5M14 5l-4 14"/>"#),
            Self::Info => svg_icon!(r#"<circle cx="12" cy="12" r="9"/><path d="M12 11.5v5"/><circle cx="12" cy="8" r="0.9" fill="black" stroke="none"/>"#),
            Self::Expand => svg_icon!(r#"<path d="M15 4h5v5M9 20H4v-5M20 4l-6 6M4 20l6-6"/>"#),
            Self::Home => svg_icon!(r#"<path d="M3 10.5 12 3l9 7.5M5 9.5V20a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V9.5M9.5 21v-6.5h5V21"/>"#),
            Self::Details => svg_icon!(r#"<path d="m4 7 4 3-4 3V7ZM11 10h9M8 15h12M8 19h8"/>"#),
            Self::Footnote => svg_icon!(r#"<path d="M4 9h9M17.5 4.5v6M16 5.8 17.5 4.5M16 10.5h3M4 15.5h16M4 19.5h10"/>"#),
            Self::Pin => svg_icon!(r#"<path d="M15 4l5 5-3.5 3.5L18 16l-5-1-4 4v-4l-1-5 3.5-1.5L15 4z"/><path d="M9 15l-4.5 4.5"/>"#),
            Self::ResizeCorner => svg_icon!(r#"<path d="M19 11 11 19M19 16 16 19"/>"#),
        }
    }
}

/// Renders a single icon from the unified 24x24 set at `size` logical pixels.
#[allow(dead_code)]
pub fn icon(name: Icon, size: f32, color: Hsla) -> Svg {
    svg().data(name.svg_bytes()).size(px(size)).text_color(color)
}

/// Renders the two-color Marklore brand mark (`src/folio.svg`) at `size` logical pixels.
pub fn brand_logo(size: f32) -> AnyElement {
    const TILE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect x="2" y="2" width="60" height="60" rx="16" fill="black"/></svg>"#;
    const BOOK: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path transform="translate(7.68 7.62) scale(0.76)" d="M9 12.5C15 12 24 15.5 32 29C40 15.5 49 12 55 12.5V46.5C47 44.8 38 46.5 32 51C26 46.5 17 44.8 9 46.5Z" fill="black"/></svg>"#;
    const HALO_AND_STEAM: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path d="M34.3 35.5H45.7C46.14 35.5 46.5 35.86 46.5 36.3V36.5C46.5 37.1 47 37.4 47.9 37.4C52.1 37.4 54 40.3 54 43.9C54 47.5 52.1 50.4 47.9 50.4C47.2 50.4 46.7 50.6 46.4 50.9C45.3 52.1 43 52.7 40 52.7C36.3 52.7 33.5 50.3 33.5 46.7V36.3C33.5 35.86 33.86 35.5 34.3 35.5ZM46.5 39.3H47.7C50.4 39.3 52 41.3 52 43.9C52 46.5 50.4 48.5 47.7 48.5H46.5Z" fill="black" stroke="black" stroke-width="5" stroke-linejoin="round"/><path d="M38 32.6C36.6 30.8 39.4 29.2 38 27.2M42 32.6C40.6 30.8 43.4 29.2 42 27.2" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round"/></svg>"#;
    const MUG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><path d="M34.3 35.5H45.7C46.14 35.5 46.5 35.86 46.5 36.3V36.5C46.5 37.1 47 37.4 47.9 37.4C52.1 37.4 54 40.3 54 43.9C54 47.5 52.1 50.4 47.9 50.4C47.2 50.4 46.7 50.6 46.4 50.9C45.3 52.1 43 52.7 40 52.7C36.3 52.7 33.5 50.3 33.5 46.7V36.3C33.5 35.86 33.86 35.5 34.3 35.5ZM46.5 39.3H47.7C50.4 39.3 52 41.3 52 43.9C52 46.5 50.4 48.5 47.7 48.5H46.5Z" fill="black" fill-rule="evenodd"/></svg>"#;
    let (tile, mark) = crate::theme::brand_logo_colors();
    let layer = |bytes: &'static [u8], color: Hsla| {
        svg().data(bytes)
            .absolute()
            .inset_0()
            .size_full()
            .text_color(color)
    };
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(layer(TILE, tile))
        .child(layer(BOOK, mark))
        .child(layer(HALO_AND_STEAM, tile))
        .child(layer(MUG, mark))
        .into_any_element()
}

/// A `box_size` square hit box with its content centred.
fn hit_box(id: impl Into<ElementId>, box_size: f32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(box_size))
        .rounded(px(radius::SM))
        .flex()
        .items_center()
        .justify_center()
}

/// Compact `24x24` hit box with a `12 px` glyph (`DESIGN.md` §8).
#[allow(dead_code)]
pub fn compact_icon_box(id: impl Into<ElementId>, name: Icon, color: Hsla) -> Stateful<Div> {
    hit_box(id, COMPACT_BOX).child(icon(name, COMPACT_GLYPH, color))
}

/// Standard hit box (`ui.row_h`, `28x28` at interface size 12) with a `16 px` glyph.
pub fn standard_icon_box_for(
    id: impl Into<ElementId>,
    name: Icon,
    color: Hsla,
    ui: crate::shell_style::UiScale,
) -> Stateful<Div> {
    standard_hit_box_for(id, ui).child(icon(name, STANDARD_GLYPH, color))
}

/// Standard hit box (`ui.row_h`, `28x28` at interface size 12) for a glyph the caller draws.
pub fn standard_hit_box_for(
    id: impl Into<ElementId>,
    ui: crate::shell_style::UiScale,
) -> Stateful<Div> {
    hit_box(id, ui.row_h)
}

/// Standard hit box reading the current interface scale (`28x28` at 12, `DESIGN.md` §8).
#[allow(dead_code)]
pub fn standard_icon_box(id: impl Into<ElementId>, name: Icon, color: Hsla) -> Stateful<Div> {
    standard_icon_box_for(id, name, color, crate::shell_style::ui_scale())
}

/// How a button of the top bar looks while nothing points at it: its glyph's
/// colour, and the ground of a switch that is `on`.
pub(crate) fn topbar_look(name: Icon, on: bool) -> (Hsla, Option<Hsla>) {
    let p = crate::theme::palette();
    if on {
        (p.accent, Some(p.hover))
    } else if name == Icon::Save {
        (p.accent, None)
    } else {
        (p.muted, None)
    }
}

/// A button of the top bar in its [`topbar_look`].
pub(crate) fn topbar_icon_box(id: impl Into<ElementId>, name: Icon, on: bool) -> Stateful<Div> {
    let (ink, ground) = topbar_look(name, on);
    standard_icon_box(id, name, ink).when_some(ground, |d, ground| d.bg(ground))
}

/// Standard hit box for a glyph the caller draws, reading the current interface scale.
pub fn standard_hit_box(id: impl Into<ElementId>) -> Stateful<Div> {
    standard_hit_box_for(id, crate::shell_style::ui_scale())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_icons_have_unique_names_and_valid_svg_grammar() {
        let mut names = HashSet::new();
        for ic in Icon::ALL {
            assert!(names.insert(ic.name()), "duplicate icon name: {}", ic.name());
            let xml = std::str::from_utf8(ic.svg_bytes()).expect("utf8 svg");
            assert!(xml.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24""#));
            assert!(xml.contains(r#"stroke-width="1.6""#));
            assert!(xml.contains(r#"stroke-linecap="round""#));
            assert!(xml.contains(r#"stroke-linejoin="round""#));
            assert!(xml.ends_with("</svg>"));
            assert!(!xml.contains("var(--"));
            assert!(!xml.contains("currentColor"));
        }
        assert_eq!(names.len(), 70);
    }

    #[test]
    fn box_glyph_pairs_match_design_spec() {
        assert_eq!(COMPACT_BOX, 24.0);
        assert_eq!(COMPACT_GLYPH, 12.0);
        assert_eq!(crate::shell_style::ui_scale_for(12).row_h, 28.0);
        assert_eq!(STANDARD_GLYPH, 16.0);
    }

    #[test]
    fn sort_asc_desc_are_distinct_arrows_not_chevrons() {
        let asc = std::str::from_utf8(Icon::SortAsc.svg_bytes()).unwrap();
        let desc = std::str::from_utf8(Icon::SortDesc.svg_bytes()).unwrap();
        let up = std::str::from_utf8(Icon::ChevronUp.svg_bytes()).unwrap();
        let down = std::str::from_utf8(Icon::ChevronDown.svg_bytes()).unwrap();
        assert_ne!(asc, up);
        assert_ne!(desc, down);
        assert!(asc.contains("V5") && desc.contains("v14"));
    }
}
