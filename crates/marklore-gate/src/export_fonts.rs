//! Fontsource WOFF2 slices used by standalone HTML and PDF.
//! The index records the original CSS unicode ranges and byte ranges in the
//! concatenated WOFF2 asset. Each slice is already Brotli-compressed.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use marklore_core::export::{ExportFontFile, ExportOptions, ExportTypeface, base64_encode};
use marklore_core::export_css::EXPORT_MONO;
use marklore_core::font_catalog::{
    FAMILY_LITERATA, FAMILY_MAPLE_MONO, FAMILY_SANS_SC, FAMILY_SERIF_SC, FAMILY_WENKAI, font_file,
};
use marklore_core::font_subset::read_and_subset_font;

use crate::fonts::SERIF_LATIN;

const FONTS: &[u8] = include_bytes!("../../../assets/fonts/export.woff2.bin");
const INDEX: &str = include_str!("../../../assets/fonts/export.woff2.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    SerifLatin,
    Mono,
}

impl Family {
    fn css_name(self) -> &'static str {
        match self {
            Self::SerifLatin => SERIF_LATIN,
            Self::Mono => EXPORT_MONO,
        }
    }

    fn selected(self, opts: &ExportOptions) -> bool {
        match self {
            Self::SerifLatin => {
                matches!(opts.typeface, ExportTypeface::Serif | ExportTypeface::SerifLiterata)
            }
            Self::Mono => true,
        }
    }
}

struct Subset {
    family: Family,
    style: &'static str,
    weight: &'static str,
    ranges: &'static str,
    bytes: &'static [u8],
    file_name: &'static str,
}

fn subsets() -> impl Iterator<Item = Subset> {
    INDEX.lines().filter(|line| !line.starts_with('#')).map(|line| {
        let columns: Vec<_> = line.split('\t').collect();
        let [family, style, weight, ranges, offset, length, filename] = columns[..] else {
            panic!("invalid export font index row");
        };
        let family = match family {
            "serif-latin" => Family::SerifLatin,
            "mono" => Family::Mono,
            _ => panic!("invalid export font family"),
        };
        let start: usize = offset.parse().expect("export font offset");
        let len: usize = length.parse().expect("export font length");
        Subset { family, style, weight, ranges, bytes: &FONTS[start..start + len], file_name: filename.trim() }
    })
}

fn range_matches(ranges: &str, used: &BTreeSet<u32>) -> bool {
    ranges.split(',').any(|range| {
        let range = range.trim().strip_prefix("U+").expect("font Unicode range");
        let (lo, hi) = range.split_once('-').unwrap_or((range, range));
        let codepoint = |hex| u32::from_str_radix(hex, 16).expect("hex font Unicode range");
        used.range(codepoint(lo)..=codepoint(hi)).next().is_some()
    })
}

fn downloaded_ttf_subset(file_id: &str, text: &BTreeSet<char>) -> Option<Vec<u8>> {
    let spec = font_file(file_id)?;
    let path = crate::fonts::file_path(spec.file)?;
    read_and_subset_font(&path, text)
}

fn collect_font_entries(
    opts: &ExportOptions,
    text: &BTreeSet<char>,
    inline_data: bool,
) -> (String, Vec<ExportFontFile>) {
    let used = text.iter().map(|&ch| u32::from(ch)).collect();
    let mut css = String::new();
    let mut files = Vec::new();
    for part in subsets().filter(|s| s.family.selected(opts) && range_matches(s.ranges, &used)) {
        let family = part.family.css_name();
        let Subset { style, weight, ranges, file_name, .. } = part;
        let descriptors = match part.family {
            Family::SerifLatin => "size-adjust:104%;",
            Family::Mono => "",
        };
        if inline_data {
            let b64 = base64_encode(part.bytes);
            let _ = writeln!(
                css,
                "@font-face{{font-family:'{family}';font-style:{style};font-weight:{weight};font-display:swap;{descriptors}src:url(data:font/woff2;base64,{b64}) format('woff2');unicode-range:{ranges}}}"
            );
        } else {
            let css_rule = format!(
                "@font-face{{font-family:'{family}';font-style:{style};font-weight:{weight};font-display:swap;{descriptors}src:url(\"fonts/{file_name}\") format('woff2');unicode-range:{ranges}}}"
            );
            files.push(ExportFontFile {
                file_name: file_name.to_string(),
                bytes: part.bytes.to_vec(),
                css_rule,
            });
        }
    }
    if text.is_empty() {
        return (css, files);
    }
    let downloads: &[(&str, &str, &str, &str, &str, bool)] = &[
        ("literata", FAMILY_LITERATA, "normal", "200 900", "size-adjust:92%;", opts.has_literata && opts.typeface == ExportTypeface::SerifLiterata),
        ("literata-italic", FAMILY_LITERATA, "italic", "200 900", "size-adjust:92%;", opts.has_literata && opts.typeface == ExportTypeface::SerifLiterata),
        ("noto-serif-sc", FAMILY_SERIF_SC, "normal", "200 900", "", opts.has_serif_sc && matches!(opts.typeface, ExportTypeface::Serif | ExportTypeface::SerifLiterata)),
        ("lxgw-wenkai-screen", FAMILY_WENKAI, "normal", "400", "", opts.has_kai && opts.typeface == ExportTypeface::Kai),
        ("noto-sans-sc", FAMILY_SANS_SC, "normal", "100 900", "", opts.has_sans_sc && opts.typeface == ExportTypeface::Balanced),
        ("maple-mono-cn", FAMILY_MAPLE_MONO, "normal", "400", "", opts.has_maple && opts.code_font == "maple"),
        ("maple-mono-cn-italic", FAMILY_MAPLE_MONO, "italic", "400", "", opts.has_maple && opts.code_font == "maple"),
    ];
    for &(file_id, family, style, weight, extra_desc, enabled) in downloads {
        if !enabled {
            continue;
        }
        let Some(subset) = downloaded_ttf_subset(file_id, text) else {
            continue;
        };
        if inline_data {
            let b64 = base64_encode(&subset);
            let _ = writeln!(
                css,
                "@font-face{{font-family:'{family}';font-style:{style};font-weight:{weight};font-display:swap;{extra_desc}src:url(data:font/ttf;base64,{b64}) format('truetype')}}"
            );
        } else {
            let file_name = format!("{file_id}.ttf");
            let css_rule = format!(
                "@font-face{{font-family:'{family}';font-style:{style};font-weight:{weight};font-display:swap;{extra_desc}src:url(\"fonts/{file_name}\") format('truetype')}}"
            );
            files.push(ExportFontFile { file_name, bytes: subset, css_rule });
        }
    }
    (css, files)
}

/// `heavy`: the part of `text` drawn heavier than the body (used when
/// downloaded CJK variable faces are embedded).
pub(super) fn font_css(opts: &ExportOptions, text: &BTreeSet<char>, _heavy: &BTreeSet<char>) -> String {
    collect_font_entries(opts, text, true).0
}

pub(super) fn font_files(
    opts: &ExportOptions,
    text: &BTreeSet<char>,
    _heavy: &BTreeSet<char>,
) -> Vec<ExportFontFile> {
    collect_font_entries(opts, text, false).1
}

#[cfg(test)]
#[path = "export_fonts_tests.rs"]
mod tests;
