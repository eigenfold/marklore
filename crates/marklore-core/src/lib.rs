//! Marklore's document core, with no GUI dependency (ARCHITECTURE.md L12): splitting a
//! note into top-level blocks, the editable tree, byte-exact writing and
//! merging (L1, L2, L7).

#[cfg_attr(windows, allow(unsafe_code))]
pub mod breadcrumb;
pub mod backlinks;
#[cfg_attr(windows, allow(unsafe_code))]
pub mod backups;
pub mod block_edit;
pub mod cell;
pub mod cjk_level1;
pub mod clipboard;
pub mod codeblock;
pub mod collate;
pub mod columns;
mod collate_data;
pub mod ctxanchor;
#[cfg_attr(windows, allow(unsafe_code))]
pub mod data_dir;
pub mod details;
pub mod diffview;
pub mod doc;
pub mod edit;
pub mod excluded;
pub mod export;
pub mod export_css;
pub mod export_multi;
pub mod font_cache;
pub mod font_catalog;
pub mod font_sfnt;
pub mod font_subset;
pub mod footnotes;
pub mod formula;
pub mod htmlmark;
pub mod htmltarget;
#[allow(unsafe_code)]
pub mod http;
#[cfg_attr(windows, allow(unsafe_code))]
pub mod i18n;
pub mod images;
pub mod imglayout;
pub mod imginsert;
pub mod index_list;
#[cfg_attr(windows, allow(unsafe_code))]
pub mod library;
pub mod linktarget;
#[allow(unsafe_code)]
pub mod localtime;
pub mod mathblock;
pub mod mathdelim;
pub mod merge;
pub mod model;
pub mod note_images;
pub mod outline;
#[cfg_attr(any(windows, target_os = "macos"), allow(unsafe_code))]
pub mod paths;
pub mod preview_scan;
pub mod properties;
pub mod quote;
pub mod rawview;
pub mod read;
pub mod refdefs;
pub mod rules;
pub mod select;
pub mod selfupdate;
pub mod showcase;
pub mod slug;
pub mod srcmap;
pub mod system_fonts;
pub mod table;
pub mod tablesort;
pub mod tablewidths;
#[allow(unsafe_code)]
pub mod treeops;
pub mod utf16;
pub mod write;

pub use doc::{Document, Entry, round_trips};
pub use htmlmark::HtmlMark;
pub use model::{Block, BlockId, Inline, LinkRef, ListItem, Marks, RawInner, RawKind, TransientId};
#[cfg(any(test, feature = "test-support"))]
pub use model::RawInnerProbe;

/// Strips one trailing line break (`\r\n` or `\n`), if present.
pub(crate) fn strip_eol(s: &str) -> &str {
    strip_eol_opt(s).unwrap_or(s)
}

/// Strips one trailing line break (`\r\n` or `\n`).
pub(crate) fn strip_eol_opt(s: &str) -> Option<&str> {
    s.strip_suffix("\r\n").or_else(|| s.strip_suffix('\n'))
}

/// Normalizes line breaks in `text` to `\r\n` when `template` contains `\r\n`.
pub(crate) fn match_crlf(template: &str, text: &str) -> String {
    if template.contains("\r\n") && text.contains('\n') {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}
