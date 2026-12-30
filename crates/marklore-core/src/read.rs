//! Reading Markdown into the tree. Byte offsets from the parser are used only
//! to cut the note into top-level blocks and to keep raw pieces verbatim
//! (ARCHITECTURE.md L7); editing never goes back through them (L1).

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pulldown_cmark::{CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::htmlmark::{HtmlMark, pair_html_events};
use crate::mathdelim::{MathToken, MathTokenKind};
use crate::model::{Block, Inline, LinkRef, ListItem, Marks, MathDelim, RawKind, normalise_inlines};
use crate::refdefs::RefDefs;

static CJK_EMPHASIS: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CJK_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether CJK-friendly `*`/`**` emphasis flanking (matching Electron's
/// `cjkFriendly` rule) is currently enabled. Defaults to `false` (strict CommonMark).
pub fn cjk_emphasis() -> bool {
    CJK_OVERRIDE.with(|c| c.get()).unwrap_or_else(|| CJK_EMPHASIS.load(Ordering::Acquire))
}

/// Sets the process-wide CJK emphasis flag, returning `true` if it changed.
pub fn set_cjk_emphasis(on: bool) -> bool {
    CJK_EMPHASIS.swap(on, Ordering::AcqRel) != on
}

/// Runs `f` with a thread-local CJK emphasis override (safe under parallel tests).
pub fn with_cjk_emphasis<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            CJK_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = CJK_OVERRIDE.with(|c| c.replace(Some(on)));
    let _guard = Guard(prev);
    f()
}

pub fn options_with_cjk(cjk: bool) -> Options {
    options_with_flags(cjk, true)
}

fn options_with_flags(cjk: bool, allow_frontmatter: bool) -> Options {
    let mut opts = Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    if allow_frontmatter {
        opts |= Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    }
    if cjk {
        opts |= Options::ENABLE_CJK_FRIENDLY_EMPHASIS;
    }
    opts
}

pub fn options() -> Options {
    options_with_cjk(cjk_emphasis())
}

pub(crate) fn options_without_frontmatter() -> Options {
    options_with_flags(cjk_emphasis(), false)
}

/// A top-level span of the note: `from..to` without trailing line breaks.
#[derive(Debug, Clone)]
pub struct Span {
    pub from: usize,
    pub to: usize,
    /// Kept verbatim and never parsed as editable content.
    pub raw: Option<RawKind>,
}

fn trim_breaks(src: &str, from: usize, mut to: usize) -> usize {
    let b = src.as_bytes();
    while to > from && matches!(b[to - 1], b'\n' | b'\r') {
        to -= 1;
    }
    to
}

/// Top-level blocks of the note, in order, with the text between them
/// covered: blank lines become gaps, anything else becomes a raw block.
pub fn split(src: &str) -> Vec<Span> {
    split_with_frontmatter(src, true)
}

/// Top-level blocks of a folder index file, keeping link-list runs verbatim
/// as `RawKind::IndexRun` while parsing all surrounding blocks normally.
pub fn split_index(src: &str) -> Vec<Span> {
    let scan = crate::index_list::scan_index(src);
    if scan.runs.is_empty() {
        return split(src);
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    for run in &scan.runs {
        let run_start = scan.lines[run.first].start;
        let run_end = crate::index_list::line_end(&scan, run.last);
        if run_start > pos {
            for mut s in split_with_frontmatter(&src[pos..run_start], pos == 0) {
                s.from += pos;
                s.to += pos;
                out.push(s);
            }
        }
        out.push(Span {
            from: run_start,
            to: run_end,
            raw: Some(RawKind::IndexRun),
        });
        pos = run_end;
    }
    if pos < src.len() {
        for mut s in split_with_frontmatter(&src[pos..], false) {
            s.from += pos;
            s.to += pos;
            out.push(s);
        }
    }
    out
}

fn split_with_frontmatter(src: &str, allow_frontmatter: bool) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let mut is_para: Vec<bool> = Vec::new();
    let mut depth = 0usize;
    let masked = crate::table::mask_math_pipes(src);
    let pipe_src = masked.as_ref().map_or(src, |(m, _)| m.as_str());
    let math_masked = crate::mathdelim::mask_for_parse(pipe_src);
    let parse_src = math_masked.as_ref().map_or(pipe_src, |m| m.src.as_str());
    let mut display: Vec<Range<usize>> = math_masked.as_ref().map(|m| m.display_ranges.clone()).unwrap_or_default();
    let opts = options_with_flags(cjk_emphasis(), allow_frontmatter);
    for (event, range) in Parser::new_ext(parse_src, opts).into_offset_iter() {
        match &event {
            // A `$$` formula on lines of its own inside a top-level paragraph.
            Event::DisplayMath(_)
                if depth == 1
                    && is_para.last() == Some(&true)
                    && !math_masked.as_ref().is_some_and(|m| m.tokens.contains_key(&range.start))
                    && on_own_lines(src, &range, false) =>
            {
                display.push(range.clone());
            }
            Event::Start(tag) => {
                if depth == 0 {
                    let raw = match tag {
                        Tag::MetadataBlock(_) => Some(RawKind::FrontMatter),
                        Tag::HtmlBlock => Some(RawKind::Html),
                        _ => None,
                    };
                    // An indented code block's range starts after its first
                    // line's indent; without it the text reads as a paragraph.
                    let mut range = range.clone();
                    if matches!(tag, Tag::CodeBlock(CodeBlockKind::Indented)) {
                        range.start = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
                    }
                    let before = spans.len();
                    push_span(src, &mut spans, range, raw);
                    if spans.len() > before {
                        is_para.push(matches!(tag, Tag::Paragraph));
                    }
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                let raw = match event {
                    Event::Rule => Some(RawKind::Rule),
                    _ => Some(RawKind::Other),
                };
                let before = spans.len();
                push_span(src, &mut spans, range.clone(), raw);
                if spans.len() > before {
                    is_para.push(false);
                }
            }
            _ => {}
        }
    }
    // Fill what lies between: blank lines stay gaps, other text is raw.
    let mut filled: Vec<(Span, bool)> = Vec::new();
    let mut pos = 0;
    let gap_text = |from: usize, to: usize, filled: &mut Vec<(Span, bool)>| {
        let mut run: Option<Span> = None;
        let mut p = from;
        while p < to {
            let end = src[p..to].find('\n').map(|i| p + i).unwrap_or(to);
            if src[p..end].trim().is_empty() {
                if let Some(mut r) = run.take() {
                    r.to = trim_breaks(src, r.from, r.to);
                    filled.push((r, false));
                }
            } else if let Some(r) = run.as_mut() {
                r.to = end;
            } else {
                run = Some(Span { from: p, to: end, raw: Some(RawKind::Other) });
            }
            p = end + 1;
        }
        if let Some(mut r) = run {
            r.to = trim_breaks(src, r.from, r.to);
            filled.push((r, false));
        }
    };
    for (s, para) in spans.into_iter().zip(is_para) {
        if s.from > pos {
            gap_text(pos, s.from, &mut filled);
        }
        pos = s.to;
        filled.push((s, para));
    }
    if pos < src.len() {
        gap_text(pos, src.len(), &mut filled);
    }
    display.sort_by_key(|r| r.start);
    let filled = if display.is_empty() {
        filled.into_iter().map(|(s, _)| s).collect()
    } else {
        split_display_spans(src, filled, &display)
    };
    crate::details::group_spans(src, group_columns(src, filled))
}

#[cfg(test)]
thread_local! {
    static DISPLAY_RANGE_VISITS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_display_range_visits() {
    DISPLAY_RANGE_VISITS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn display_range_visits() -> usize {
    DISPLAY_RANGE_VISITS.with(|c| c.get())
}

fn count_display_range_visit() {
    #[cfg(test)]
    DISPLAY_RANGE_VISITS.with(|c| c.set(c.get() + 1));
}

fn split_display_spans(src: &str, spans: Vec<(Span, bool)>, display_ranges: &[Range<usize>]) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len());
    let mut ri = 0usize;
    for (s, para) in spans {
        while ri < display_ranges.len() && display_ranges[ri].start < s.from {
            count_display_range_visit();
            ri += 1;
        }
        if !para || s.raw.is_some() {
            out.push(s);
            continue;
        }
        let start_ri = ri;
        let mut has_contained = false;
        while ri < display_ranges.len() && display_ranges[ri].start < s.to {
            count_display_range_visit();
            if display_ranges[ri].end <= s.to {
                has_contained = true;
            }
            ri += 1;
        }
        if !has_contained {
            out.push(s);
            continue;
        }
        let mut pos = s.from;
        for r in &display_ranges[start_ri..ri] {
            count_display_range_visit();
            if r.start < pos || r.end > s.to {
                continue;
            }
            let line_start = src[pos..r.start].rfind('\n').map_or(pos, |k| pos + k + 1);
            if !src[line_start..r.start].bytes().all(|b| b == b' ' || b == b'\t') {
                continue;
            }
            let before_to = trim_breaks(src, pos, line_start);
            if before_to > pos {
                out.push(Span { from: pos, to: before_to, raw: None });
            }
            out.push(Span { from: r.start, to: r.end, raw: None });
            pos = r.end;
            while pos < s.to && matches!(src.as_bytes()[pos], b' ' | b'\t' | b'\r' | b'\n') {
                pos += 1;
            }
        }
        let tail_to = trim_breaks(src, pos, s.to);
        if tail_to > pos {
            out.push(Span { from: pos, to: tail_to, raw: None });
        }
    }
    out
}

/// Each `<div class="columns">` container made one raw HTML span (read as
/// one block, kept byte for byte), as Electron's `columnsRule` reads it as
/// one block. Only when it starts and ends where spans do.
fn group_columns(src: &str, spans: Vec<Span>) -> Vec<Span> {
    if !src.contains("<div class=\"columns\">") {
        return spans;
    }
    let containers = crate::columns::Containers::new(src);
    let mut out = Vec::with_capacity(spans.len());
    let mut k = 0;
    while k < spans.len() {
        let s = &spans[k];
        let end = (s.raw == Some(RawKind::Html)).then(|| containers.len_at(s.from)).flatten().map(|len| s.from + len);
        // Spans run in order, so the first one reaching `end` is found by halving.
        let last = end.and_then(|end| {
            let j = k + spans[k..].partition_point(|t| t.to < end);
            spans.get(j).is_some_and(|t| t.to == end).then_some(j)
        });
        match last {
            Some(j) => {
                out.push(Span { from: s.from, to: spans[j].to, raw: None });
                k = j + 1;
            }
            None => {
                out.push(s.clone());
                k += 1;
            }
        }
    }
    out
}

thread_local! {
    /// The character standing for `|` in formulas of the text being read.
    static PIPE: Cell<Option<char>> = const { Cell::new(None) };
    /// Masked math delimiter tokens (`\(..\)`, `\[..\]`, etc.) for the text being read.
    static MATH_TOKENS: RefCell<Option<HashMap<usize, MathToken>>> = const { RefCell::new(None) };
    /// Document-wide link/image reference definitions active during `parse_blocks`.
    static REF_DEFS: RefCell<Option<Arc<RefDefs>>> = const { RefCell::new(None) };
    /// Fast flag so `cow()` skips borrowing `CJK_PUNCT_MAP` when no CJK punctuation is masked.
    static HAS_CJK_MASK: Cell<bool> = const { Cell::new(false) };
    /// CJK punctuation replacements `(original, marker)` for strict Electron flanking.
    static CJK_PUNCT_MAP: RefCell<Vec<(char, char)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with document-wide reference definitions active for `parse_blocks`.
pub fn with_ref_defs<R>(defs: &RefDefs, f: impl FnOnce() -> R) -> R {
    if defs.is_empty() {
        return with_ref_defs_opt(None, f);
    }
    with_ref_defs_opt(Some(Arc::new(defs.clone())), f)
}

/// Runs `f` with an `Arc<RefDefs>` active for `parse_blocks` (zero allocation).
pub fn with_ref_defs_arc<R>(defs: &Arc<RefDefs>, f: impl FnOnce() -> R) -> R {
    if defs.is_empty() {
        return with_ref_defs_opt(None, f);
    }
    with_ref_defs_opt(Some(Arc::clone(defs)), f)
}

fn with_ref_defs_opt<R>(defs: Option<Arc<RefDefs>>, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<Arc<RefDefs>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            REF_DEFS.with(|r| r.replace(self.0.take()));
        }
    }
    let prev = REF_DEFS.with(|r| r.replace(defs));
    let _guard = Guard(prev);
    f()
}

/// Hash of the currently active document-wide `RefDefs` (`0` when empty/none).
pub fn active_ref_defs_hash() -> u64 {
    REF_DEFS.with(|r| r.borrow().as_ref().map_or(0, |d| d.hash()))
}

pub(crate) fn has_active_ref_defs() -> bool {
    REF_DEFS.with(|r| r.borrow().as_ref().is_some_and(|d| !d.is_empty()))
}

pub(crate) fn lookup_active_ref_def(label: &str) -> Option<(Arc<str>, Arc<str>)> {
    REF_DEFS.with(|r| r.borrow().as_ref().and_then(|defs| defs.entry(label)).cloned())
}

/// Electron's `CJK` character class (`src/markdown.js`): Han, Hiragana,
/// Katakana, Hangul, CJK Symbols & Punctuation (`U+3000..=U+303F`), and
/// Halfwidth/Fullwidth Forms (`U+FF00..=U+FFEF`).
fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 0x1100 {
        return false;
    }
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x2EFF
            | 0x2F00..=0x2FDF
            | 0x3000..=0x303F
            | 0x3041..=0x309F
            | 0x30A0..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x1AFF0..=0x1B16F
            | 0x20000..=0x3FFFF
    )
}

/// 3-byte CJK punctuation characters that `pulldown-cmark` treats as CJK
/// when flanking `*` runs.
fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2329..=0x232A
            | 0x3001..=0x3003
            | 0x3008..=0x3011
            | 0x3014..=0x301F
            | 0x3030
            | 0x303D
            | 0x30A0
            | 0x30FB
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE52
            | 0xFE54..=0xFE66
            | 0xFE68..=0xFE6B
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
    )
}

fn is_non_cjk_punct(ch: char) -> bool {
    ch.is_ascii_punctuation() || matches!(ch, '\u{00A1}'..='\u{00BF}' | '\u{2010}'..='\u{206F}')
}

/// Masks CJK punctuation next to a `*` run when the other side is a non-CJK
/// non-space non-punctuation character (e.g. `**定义：**foo` or `a**（注）**b`),
/// replacing the 3-byte CJK punctuation with a 3-byte non-CJK punctuation
/// marker so `pulldown-cmark`'s `ENABLE_CJK_FRIENDLY_EMPHASIS` matches
/// Electron's `cjkFriendly` rule without shifting byte offsets.
pub(crate) fn mask_cjk_non_electron_punct(src: &str) -> Option<(String, Vec<(char, char)>)> {
    if !cjk_emphasis() || !src.contains('*') {
        return None;
    }
    const MARKERS: &[char] = &[
        '\u{2027}', '\u{2038}', '\u{2041}', '\u{2042}', '\u{2043}', '\u{204B}', '\u{2055}',
        '\u{2056}', '\u{2058}', '\u{2059}', '\u{205A}', '\u{205B}', '\u{205C}', '\u{205D}',
        '\u{205E}',
    ];
    let bytes = src.as_bytes();
    let mut marks: Vec<(usize, char)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'*' {
            i += 1;
            continue;
        }
        let r_start = i;
        while i < bytes.len() && bytes[i] == b'*' {
            i += 1;
        }
        let r_end = i;
        let Some(p) = src[..r_start].chars().next_back() else { continue };
        let Some(n) = src[r_end..].chars().next() else { continue };
        if is_cjk_punct(p)
            && p.len_utf8() == 3
            && !n.is_whitespace()
            && !is_cjk_char(n)
            && !is_non_cjk_punct(n)
        {
            let pos = r_start - 3;
            if marks.last().is_none_or(|&(off, _)| off != pos) {
                marks.push((pos, p));
            }
        }
        if is_cjk_punct(n)
            && n.len_utf8() == 3
            && !p.is_whitespace()
            && !is_cjk_char(p)
            && !is_non_cjk_punct(p)
        {
            if marks.last().is_none_or(|&(off, _)| off != r_end) {
                marks.push((r_end, n));
            }
        }
    }
    if marks.is_empty() {
        return None;
    }
    let mut pairs: Vec<(char, char)> = Vec::new();
    let mut buf = src.as_bytes().to_vec();
    for (pos, orig) in marks {
        let marker = if let Some(&(_, m)) = pairs.iter().find(|&&(o, _)| o == orig) {
            m
        } else {
            let Some(&m) = MARKERS
                .iter()
                .find(|&&c| !src.contains(c) && !pairs.iter().any(|&(_, used)| used == c))
            else {
                continue;
            };
            pairs.push((orig, m));
            m
        };
        let mut utf8 = [0u8; 3];
        marker.encode_utf8(&mut utf8);
        buf[pos..pos + 3].copy_from_slice(&utf8);
    }
    if pairs.is_empty() {
        return None;
    }
    String::from_utf8(buf).ok().map(|s| (s, pairs))
}

pub(crate) fn unmask_cjk_punct(s: &str, map: &[(char, char)]) -> String {
    if map.is_empty() || !map.iter().any(|&(_, m)| s.contains(m)) {
        return s.to_string();
    }
    let mut out = s.to_string();
    for &(orig, marker) in map {
        if out.contains(marker) {
            let mut ob = [0u8; 4];
            out = out.replace(marker, orig.encode_utf8(&mut ob));
        }
    }
    out
}

/// `text` as the Markdown parser is given it here: every formula in the form
/// the parser knows, each byte where it was. `None` when that is `text` itself.
pub fn mask_formulas(text: &str) -> Option<String> {
    let piped = crate::table::mask_math_pipes(text).map(|(masked, _)| masked);
    let masked = crate::mathdelim::mask_for_parse(piped.as_deref().unwrap_or(text)).map(|m| m.src);
    masked.or(piped)
}

fn push_span(src: &str, spans: &mut Vec<Span>, range: Range<usize>, raw: Option<RawKind>) {
    let from = range.start.min(src.len());
    let mut end = range.end.min(src.len());
    // When a container (such as a list item holding an unclosed fence) ends
    // because the next line has too little indent, pulldown-cmark's range.end
    // includes the leading spaces/tabs scanned on that next line before the
    // following block starts. Exclude that partial line so it stays in the
    // gap between the two spans instead of leaving an empty gap.
    if end > from && end < src.len() && !matches!(src.as_bytes()[end], b'\n' | b'\r') {
        if let Some(rel_nl) = src[from..end].rfind('\n') {
            if src[from + rel_nl + 1..end].bytes().all(|b| b == b' ' || b == b'\t') {
                end = from + rel_nl;
            }
        }
    }
    let to = trim_breaks(src, from, end);
    if let Some(last) = spans.last() {
        if from < last.to {
            return;
        }
    }
    if to > from {
        spans.push(Span { from, to, raw });
    }
}

/// The blocks a piece of Markdown reads as (normally one).
pub fn parse_blocks(text: &str) -> Vec<Block> {
    parse_blocks_depth(text, 0)
}

/// Whose folds a reading notes the opening tags of.
#[derive(Clone, Copy)]
pub(crate) enum FoldReader {
    /// The note's: every raw block in it is a block of its own.
    Note,
    /// Those of a raw block drawn this deep (`rawview::raw_depth`).
    Raw(usize),
}

impl FoldReader {
    /// The opening tags in a raw block standing behind `quotes` quotes: those
    /// of the folds its drawing shows, so none where it is shown as source.
    fn raw_tags(self, kind: RawKind, source: &str, quotes: usize) -> Vec<Range<usize>> {
        match self {
            Self::Note => crate::rawview::raw_texts_cached(kind, source).fold_tags().to_vec(),
            Self::Raw(depth) => crate::rawview::raw_depth(kind, depth + quotes)
                .map(|depth| crate::rawview::raw_texts(kind, source, depth).inner_spans)
                .unwrap_or_else(|| vec![0..source.len()]),
        }
    }

    /// For the columns standing behind `quotes` quotes, whose own quotes are
    /// counted anew.
    fn in_columns(self, quotes: usize) -> Self {
        match self {
            Self::Note => Self::Note,
            Self::Raw(depth) => Self::Raw(depth + quotes),
        }
    }
}

/// Opening `<details …>` byte spans matching a parsed block tree, used to
/// map live fold state back to exact source offsets without re-scanning.
#[derive(Debug, Clone)]
pub(crate) enum FoldNode {
    None,
    Details(Range<usize>, Vec<FoldNode>),
    Quote(Vec<FoldNode>),
    List(Vec<Vec<FoldNode>>),
    Columns(Vec<Vec<FoldNode>>),
    HtmlOpen {
        open_tag: Range<usize>,
        raw_tags: Vec<Range<usize>>,
    },
    Raw(Vec<Range<usize>>),
}

impl FoldNode {
    /// The folds of a raw block standing behind `quotes` quotes.
    pub(crate) fn raw(
        reader: FoldReader,
        kind: RawKind,
        source: &str,
        quotes: usize,
        map: impl Fn(Range<usize>) -> Range<usize>,
    ) -> Self {
        let tags = reader.raw_tags(kind, source, quotes);
        if tags.is_empty() { Self::None } else { Self::Raw(tags.into_iter().map(map).collect()) }
    }

    pub(crate) fn map_ranges(&mut self, map: &impl Fn(Range<usize>) -> Range<usize>) {
        match self {
            Self::None => {}
            Self::Details(open, children) => {
                *open = map(open.clone());
                for c in children {
                    c.map_ranges(map);
                }
            }
            Self::Quote(children) => {
                for c in children {
                    c.map_ranges(map);
                }
            }
            Self::List(items) | Self::Columns(items) => {
                for item in items {
                    for c in item {
                        c.map_ranges(map);
                    }
                }
            }
            Self::HtmlOpen { open_tag, raw_tags } => {
                *open_tag = map(open_tag.clone());
                for r in raw_tags {
                    *r = map(r.clone());
                }
            }
            Self::Raw(tags) => {
                for r in tags {
                    *r = map(r.clone());
                }
            }
        }
    }

    fn collect_tags(&self, out: &mut Vec<Range<usize>>) {
        match self {
            Self::None => {}
            Self::Details(open, children) => {
                out.push(open.clone());
                for c in children {
                    c.collect_tags(out);
                }
            }
            Self::Quote(children) => {
                for c in children {
                    c.collect_tags(out);
                }
            }
            Self::List(items) | Self::Columns(items) => {
                for item in items {
                    for c in item {
                        c.collect_tags(out);
                    }
                }
            }
            Self::HtmlOpen { raw_tags, .. } | Self::Raw(raw_tags) => {
                out.extend(raw_tags.iter().cloned());
            }
        }
    }

    fn collect_by_path(
        &self,
        steps: &mut Vec<crate::edit::Step>,
        out: &mut std::collections::HashMap<(Vec<crate::edit::Step>, Option<usize>), Range<usize>>,
    ) {
        use crate::edit::Step;
        match self {
            Self::None => {}
            Self::Details(open, children) => {
                out.insert((steps.clone(), None), open.clone());
                for (i, c) in children.iter().enumerate() {
                    steps.push(Step::Details(i));
                    c.collect_by_path(steps, out);
                    steps.pop();
                }
            }
            Self::Quote(children) => {
                for (i, c) in children.iter().enumerate() {
                    steps.push(Step::Quote(i));
                    c.collect_by_path(steps, out);
                    steps.pop();
                }
            }
            Self::List(items) => {
                for (ii, item) in items.iter().enumerate() {
                    for (bi, c) in item.iter().enumerate() {
                        steps.push(Step::List(ii, bi));
                        c.collect_by_path(steps, out);
                        steps.pop();
                    }
                }
            }
            Self::Columns(cols) => {
                for (ci, col) in cols.iter().enumerate() {
                    for (bi, c) in col.iter().enumerate() {
                        steps.push(Step::Column(ci, bi));
                        c.collect_by_path(steps, out);
                        steps.pop();
                    }
                }
            }
            Self::HtmlOpen { raw_tags, .. } | Self::Raw(raw_tags) => {
                for (k, r) in raw_tags.iter().enumerate() {
                    out.insert((steps.clone(), Some(k)), r.clone());
                }
            }
        }
    }
}

/// Kind of block carrying footnote references for `(line, kind)` lookup in export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BlockRefKind {
    Paragraph,
    Heading,
    Table,
    DetailsSummary,
    RawHtml,
}

/// Tree mirroring parsed [`Block`]s that stores source byte offsets of every
/// block that can carry footnote references. All traversals and `Drop` are
/// iterative so deeply nested lists/quotes never overflow the call stack.
pub(crate) enum LocNode {
    None,
    Leaf(usize, BlockRefKind),
    Details(usize, Vec<LocNode>),
    Quote(Vec<LocNode>),
    List(Vec<Vec<LocNode>>),
    Columns(Vec<Vec<LocNode>>),
}

impl Drop for LocNode {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        let take_children = |node: &mut LocNode, stack: &mut Vec<LocNode>| match node {
            LocNode::Details(_, cs) | LocNode::Quote(cs) => stack.append(cs),
            LocNode::List(groups) | LocNode::Columns(groups) => {
                for mut g in std::mem::take(groups) {
                    stack.append(&mut g);
                }
            }
            LocNode::None | LocNode::Leaf(_, _) => {}
        };
        take_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            take_children(&mut node, &mut stack);
        }
    }
}

impl LocNode {
    pub(crate) fn map_offsets(nodes: &mut [LocNode], map: impl Fn(usize) -> usize) {
        let mut stack: Vec<&mut LocNode> = nodes.iter_mut().collect();
        while let Some(node) = stack.pop() {
            match node {
                LocNode::None => {}
                LocNode::Leaf(off, _) => *off = map(*off),
                LocNode::Details(off, cs) => {
                    *off = map(*off);
                    stack.extend(cs.iter_mut());
                }
                LocNode::Quote(cs) => stack.extend(cs.iter_mut()),
                LocNode::List(groups) | LocNode::Columns(groups) => {
                    for g in groups.iter_mut() {
                        stack.extend(g.iter_mut());
                    }
                }
            }
        }
    }

    pub(crate) fn collect_into(
        nodes: Vec<LocNode>,
        base_block: usize,
        line_of: impl Fn(usize) -> u32,
        out: &mut HashMap<(u32, BlockRefKind), crate::edit::TextPath>,
    ) {
        use crate::edit::{Step, TextPath};
        let mut stack: Vec<(TextPath, LocNode)> = nodes
            .into_iter()
            .enumerate()
            .rev()
            .map(|(i, n)| (TextPath::top(base_block + i), n))
            .collect();
        while let Some((path, mut node)) = stack.pop() {
            // `LocNode` has a `Drop`, so its children are taken out, not moved.
            match &mut node {
                LocNode::None => {}
                LocNode::Leaf(off, kind) => {
                    out.entry((line_of(*off), *kind)).or_insert(path);
                }
                LocNode::Details(off, children) => {
                    let mut sum = path.clone();
                    sum.steps.push(Step::Details(0));
                    out.entry((line_of(*off), BlockRefKind::DetailsSummary)).or_insert(sum);
                    for (i, c) in std::mem::take(children).into_iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Details(i));
                        stack.push((cp, c));
                    }
                }
                LocNode::Quote(children) => {
                    for (i, c) in std::mem::take(children).into_iter().enumerate().rev() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Quote(i));
                        stack.push((cp, c));
                    }
                }
                LocNode::List(items) => {
                    for (ii, item) in std::mem::take(items).into_iter().enumerate().rev() {
                        for (bi, c) in item.into_iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::List(ii, bi));
                            stack.push((cp, c));
                        }
                    }
                }
                LocNode::Columns(cols) => {
                    for (ci, col) in std::mem::take(cols).into_iter().enumerate().rev() {
                        for (bi, c) in col.into_iter().enumerate().rev() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::Column(ci, bi));
                            stack.push((cp, c));
                        }
                    }
                }
            }
        }
    }
}

/// Parses `text` as [`parse_blocks`] and records the source byte span in `text`
/// of each parsed `Block::Heading` in `for_each_heading` order (including
/// headings inside quotes, lists, folds and columns).
pub(crate) fn parse_blocks_with_heading_spans(text: &str) -> (Vec<Block>, Vec<Option<Range<usize>>>) {
    let mut spans = Vec::new();
    let blocks = parse_blocks_depth_inner(text, 0, Some(&mut spans), None, None);
    (blocks, spans)
}

/// Parses `text` as [`parse_blocks`] and records the source-offset tree of
/// blocks that may hold footnote references.
pub(crate) fn parse_blocks_with_locs(text: &str) -> (Vec<Block>, Vec<LocNode>) {
    let mut locs = Vec::new();
    let blocks = parse_blocks_depth_inner(text, 0, None, None, Some(&mut locs));
    (blocks, locs)
}

pub(crate) fn parse_blocks_depth_with_spans(
    text: &str,
    quote_depth: usize,
    want_headings: bool,
    want_folds: Option<FoldReader>,
    want_locs: bool,
) -> (Vec<Block>, Vec<Option<Range<usize>>>, Vec<FoldNode>, Vec<LocNode>) {
    let mut spans = Vec::new();
    let mut folds = Vec::new();
    let mut locs = Vec::new();
    let blocks = parse_blocks_depth_inner(
        text,
        quote_depth,
        want_headings.then_some(&mut spans),
        want_folds.map(|reader| (reader, &mut folds)),
        want_locs.then_some(&mut locs),
    );
    (blocks, spans, folds, locs)
}

fn parse_blocks_with_folds(text: &str, reader: FoldReader) -> (Vec<Block>, Vec<FoldNode>) {
    let mut folds = Vec::new();
    let blocks = parse_blocks_depth_inner(text, 0, None, Some((reader, &mut folds)), None);
    (blocks, folds)
}

/// The blocks of a text in a raw block and, for the raw block drawn `depth`
/// deep, the fold openers and code spans in reading order. Only the raw
/// reader carries both. The note reader still reports just fold openers.
pub(crate) fn parse_blocks_in_raw(text: &str, depth: Option<usize>) -> (Vec<Block>, Vec<Range<usize>>) {
    let Some(depth) = depth else { return (parse_blocks(text), Vec::new()) };
    let (blocks, folds) = parse_blocks_with_folds(text, FoldReader::Raw(depth));
    let mut tags = Vec::new();
    for f in &folds {
        f.collect_tags(&mut tags);
    }
    (blocks, tags)
}

/// Maps every `<details>` opening tag inside a single saved top-level block's
/// `text` by `(steps, raw_fold_index)`: `None` for a structured `Block::Details`,
/// `Some(k)` for fold `k` inside a raw block at `steps`.
pub fn block_fold_tags(
    text: &str,
) -> std::collections::HashMap<(Vec<crate::edit::Step>, Option<usize>), Range<usize>> {
    let (_, folds) = parse_blocks_with_folds(text, FoldReader::Note);
    let mut out = std::collections::HashMap::new();
    if let [only] = folds.as_slice() {
        let mut steps = Vec::new();
        only.collect_by_path(&mut steps, &mut out);
    } else {
        for f in &folds {
            let mut steps = Vec::new();
            f.collect_by_path(&mut steps, &mut out);
        }
    }
    out
}

/// Parses `text` with an explicit CJK-emphasis flag (independent of the global setting).
pub fn parse_blocks_with_cjk(text: &str, cjk: bool) -> Vec<Block> {
    with_cjk_emphasis(cjk, || parse_blocks(text))
}

/// What the Markdown parser gives for `src`, whose formulas are masked, with the
/// links that the active reference definitions make of it.
pub(crate) fn parse_events(src: &str) -> Vec<(Event<'_>, Range<usize>)> {
    if !has_active_ref_defs() {
        return Parser::new_ext(src, options()).into_offset_iter().collect();
    }
    // Whether the label is defined is all that counts here: the model keeps
    // the label, and an image its source.
    let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
        lookup_active_ref_def(&broken.reference).map(|_| (CowStr::Borrowed(""), CowStr::Borrowed("")))
    };
    Parser::new_with_broken_link_callback(src, options(), Some(&mut cb)).into_offset_iter().collect()
}

pub(crate) fn parse_blocks_depth(text: &str, quote_depth: usize) -> Vec<Block> {
    parse_blocks_depth_inner(text, quote_depth, None, None, None)
}

fn parse_blocks_depth_inner(
    text: &str,
    quote_depth: usize,
    mut heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) -> Vec<Block> {
    if let Some(cols) = parse_columns(text, heading_spans.is_some()) {
        let mut out = Vec::new();
        let bodies = || crate::columns::Containers::new(text).whole();
        push_columns(text, 0, cols, bodies, quote_depth, &mut out, heading_spans, fold_nodes, loc_nodes);
        return out;
    }
    with_events(text, |events| {
        let containers = crate::columns::Containers::new(text);
        let cx = BlockCx::new(&containers);
        let mut i = 0;
        let mut out = Vec::new();
        let mut nodes = Vec::new();
        let mut locs = Vec::new();
        let want_locs = loc_nodes.is_some();
        let reader = fold_nodes.as_ref().map(|(reader, _)| *reader);
        while i < events.len() {
            let node_out = reader.map(|reader| (reader, &mut nodes));
            let loc_out = want_locs.then_some(&mut locs);
            i = read_block_into(text, events, i, quote_depth, 0, &cx, &mut out, heading_spans.as_deref_mut(), node_out, loc_out);
            if reader.is_some() {
                nodes.resize_with(out.len(), || FoldNode::None);
            }
            if want_locs {
                locs.resize_with(out.len(), || LocNode::None);
            }
        }
        match (fold_nodes, loc_nodes) {
            (Some((_, fn_out)), Some(ln_out)) => {
                let (folded, folded_nodes, folded_locs) =
                    crate::details::fold_blocks_with_folds(out, Some(nodes), Some(locs));
                fn_out.extend(folded_nodes);
                ln_out.extend(folded_locs);
                folded
            }
            (Some((_, fn_out)), None) => {
                let (folded, folded_nodes, _) =
                    crate::details::fold_blocks_with_folds(out, Some(nodes), None);
                fn_out.extend(folded_nodes);
                folded
            }
            (None, Some(ln_out)) => {
                let (folded, _, folded_locs) =
                    crate::details::fold_blocks_with_folds(out, None, Some(locs));
                ln_out.extend(folded_locs);
                folded
            }
            (None, None) => crate::details::fold_blocks(out),
        }
    })
}

/// The folds in each column of `text`, whose bodies stand at `bodies`.
fn column_folds(text: &str, bodies: Vec<Range<usize>>, reader: FoldReader) -> FoldNode {
    let folds = |body: Range<usize>| {
        let (_, mut folds) = parse_blocks_with_folds(&text[body.clone()], reader);
        for f in &mut folds {
            f.map_ranges(&|r| body.start + r.start..body.start + r.end);
        }
        folds
    };
    FoldNode::Columns(bodies.into_iter().map(folds).collect())
}

/// How deep a text stands in others, counted as the reader does: in columns
/// since the last footnote definition, and in quotes since the last of either.
#[derive(Clone, Copy, Default)]
pub(crate) struct Nest {
    quotes: usize,
    definitions: usize,
    columns: usize,
}

impl Nest {
    /// A quote further in; `None` behind the last one that is read.
    pub(crate) fn quote(self) -> Option<Self> {
        (self.quotes < crate::quote::MAX_QUOTE_DEPTH).then(|| Nest { quotes: self.quotes + 1, ..self })
    }

    /// A footnote definition further in, whose text is read as a note's own.
    pub(crate) fn definition(self) -> Option<Self> {
        (self.definitions < crate::quote::MAX_QUOTE_DEPTH)
            .then(|| Nest { definitions: self.definitions + 1, ..Nest::default() })
    }

    /// A column further in, as [`Self::quote`].
    pub(crate) fn column(self) -> Option<Self> {
        (self.columns < crate::columns::MAX_COL_DEPTH).then(|| Nest { quotes: 0, columns: self.columns + 1, ..self })
    }
}

/// A part of a text that is read on its own.
struct Piece<'t> {
    text: Cow<'t, str>,
    /// Where each byte stands in the whole text, and the end; `None` for the
    /// whole text.
    places: Option<Vec<usize>>,
    nest: Nest,
}

impl Piece<'_> {
    /// `text`, which has the lines of the bytes `range` of this piece, or the
    /// ends of them.
    fn part(&self, range: Range<usize>, text: String, nest: Nest) -> Piece<'static> {
        let places = crate::quote::quote_places(&self.text[range.clone()], &text, range.start)
            .into_iter()
            .map(|at| self.place(at))
            .collect();
        Piece { text: Cow::Owned(text), places: Some(places), nest }
    }

    /// Where the byte `at` of this piece stands in the whole text.
    fn place(&self, at: usize) -> usize {
        self.places.as_ref().map_or(at, |places| places[at])
    }
}

/// Where `text` holds what links lead to and not what they show, front to
/// back: what follows the text of a link, which is its target and title or the
/// label it is defined by, and the definitions of labels. What the note reads
/// on its own is read so here: the columns of a container, in a quote and in a
/// footnote definition too, an inline footnote and the summary of a fold.
pub(crate) fn link_tails(text: &str) -> Vec<Range<usize>> {
    let mut tails = Vec::new();
    let mut pieces = vec![Piece { text: Cow::Borrowed(text), places: None, nest: Nest::default() }];
    while let Some(piece) = pieces.pop() {
        let text: &str = &piece.text;
        let containers = crate::columns::Containers::new(text);
        let in_column = piece.nest.column();
        let columns = |bodies: Vec<Range<usize>>, nest: Nest| -> Vec<Piece<'static>> {
            bodies.into_iter().map(|body| piece.part(body.clone(), text[body].to_owned(), nest)).collect()
        };
        if let Some(nest) = in_column
            && let Some(bodies) = containers.whole()
        {
            pieces.extend(columns(bodies, nest));
            continue;
        }
        tails.extend(crate::refdefs::definition_spans(text).map(|def| piece.place(def.start)..piece.place(def.end)));
        with_events(text, |events| {
            let cx = BlockCx::new(&containers);
            let mut i = 0;
            // What stands before this byte holds no columns.
            let mut without = 0;
            while let Some((event, range)) = events.get(i) {
                match event {
                    Event::End(TagEnd::Link) => {
                        // The last thing in the link, or the link when it has none.
                        let from = match &events[i - 1] {
                            (Event::Start(_), link) => link.start,
                            (_, last) => last.end,
                        };
                        tails.push(piece.place(from)..piece.place(range.end));
                    }
                    Event::DisplayMath(_) => {
                        if let Some(body) = crate::footnotes::parse_inline_footnote(&text[range.clone()]) {
                            let start = range.start + "^[".len();
                            pieces.push(piece.part(start..start + body.len(), body.to_owned(), piece.nest));
                        }
                    }
                    Event::Start(Tag::HtmlBlock) => {
                        if let Some(nest) = in_column
                            && let Some((_, next)) = cx.container_at(text, events, i)
                            && let Some((bodies, _)) = containers.bodies_at(range.start)
                        {
                            pieces.extend(columns(bodies, nest));
                            i = next;
                            continue;
                        }
                        let html = &text[range.start..trim_breaks(text, range.start, range.end)];
                        if let Some((head, summary, _)) = crate::details::match_open(html) {
                            let start = range.start + head.len();
                            pieces.push(piece.part(start..start + summary.len(), summary, piece.nest));
                        }
                    }
                    Event::Start(Tag::BlockQuote(_) | Tag::FootnoteDefinition(_))
                        if range.start >= without
                            && !text.get(range.clone()).is_some_and(|raw| raw.contains("<div class=\"columns\">")) =>
                    {
                        without = range.end;
                    }
                    // Its columns are whole lines only without the `>` or the
                    // indentation.
                    Event::Start(tag @ (Tag::BlockQuote(_) | Tag::FootnoteDefinition(_))) if range.start >= without => {
                        let quote = matches!(tag, Tag::BlockQuote(_));
                        let Some(nest) = (if quote { piece.nest.quote() } else { piece.nest.definition() }) else {
                            // Too deep to be read: source, with no link.
                            i = skip(events, i);
                            continue;
                        };
                        let end = trim_breaks(text, range.start, range.end);
                        let raw = &text[range.start..end];
                        let inner = if quote {
                            let line = text[..range.start].rfind('\n').map_or(0, |k| k + 1);
                            Some((range.start, crate::quote::quote_inner(raw, range.start - line)))
                        } else {
                            crate::footnotes::split_def_header(raw)
                                .map(|(_, rest)| (end - rest.len(), crate::footnotes::def_inner(rest)))
                        };
                        if let Some((start, inner)) = inner {
                            pieces.push(piece.part(start..end, inner, nest));
                            i = skip(events, i);
                            continue;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        });
    }
    tails.sort_by_key(|tail| tail.start);
    tails
}

/// Hands `read` what the Markdown parser finds in `text`, each with its byte
/// range there. The masks that [`cow`] and the formulas ask for are in force
/// until `read` returns.
fn with_events<R>(text: &str, read: impl FnOnce(&[(Event, Range<usize>)]) -> R) -> R {
    struct ParseGuard {
        outer_pipe: Option<char>,
        outer_math: Option<HashMap<usize, MathToken>>,
        outer_has_cjk: bool,
        outer_cjk: Vec<(char, char)>,
    }
    impl Drop for ParseGuard {
        fn drop(&mut self) {
            let prev = std::mem::take(&mut self.outer_cjk);
            CJK_PUNCT_MAP.with(|c| c.replace(prev));
            HAS_CJK_MASK.set(self.outer_has_cjk);
            MATH_TOKENS.with(|m| m.replace(self.outer_math.take()));
            PIPE.set(self.outer_pipe);
        }
    }

    let pipe_masked = crate::table::mask_math_pipes(text);
    let pipe_src = pipe_masked.as_ref().map_or(text, |(m, _)| m.as_str());
    let (math_src, math_tokens) = match crate::mathdelim::mask_for_parse(pipe_src) {
        Some(mm) => (Some(mm.src), Some(mm.tokens)),
        None => (None, None),
    };
    let base_src = math_src.as_deref().unwrap_or(pipe_src);
    let cjk_masked = mask_cjk_non_electron_punct(base_src);
    let parse_src = cjk_masked.as_ref().map_or(base_src, |(m, _)| m.as_str());
    let _guard = ParseGuard {
        outer_pipe: PIPE.replace(pipe_masked.as_ref().map(|(_, c)| *c)),
        outer_math: MATH_TOKENS.with(|m| m.replace(math_tokens)),
        outer_has_cjk: HAS_CJK_MASK.replace(cjk_masked.is_some()),
        outer_cjk: CJK_PUNCT_MAP.with(|c| {
            c.replace(cjk_masked.as_ref().map(|(_, m)| m.clone()).unwrap_or_default())
        }),
    };
    read(&parse_events(parse_src))
}

/// Index just after the End matching the Start at `i`.
fn skip(events: &[(Event, Range<usize>)], i: usize) -> usize {
    let mut depth = 0usize;
    let mut j = i;
    while j < events.len() {
        match events[j].0 {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ if depth == 0 => return j + 1,
            _ => {}
        }
        j += 1;
    }
    j
}

fn raw_kind(tag: &Tag) -> RawKind {
    match tag {
        Tag::MetadataBlock(_) => RawKind::FrontMatter,
        Tag::HtmlBlock => RawKind::Html,
        Tag::CodeBlock(_) => RawKind::Code,
        Tag::Table(_) => RawKind::Table,
        Tag::BlockQuote(_) => RawKind::Quote,
        _ => RawKind::Other,
    }
}

fn raw_block(text: &str, range: &Range<usize>, kind: RawKind) -> Block {
    let to = trim_breaks(text, range.start, range.end.min(text.len()));
    Block::raw(&text[range.start..to], kind)
}

fn math_token_at(start: usize) -> Option<MathToken> {
    MATH_TOKENS.with(|m| m.borrow().as_ref().and_then(|map| map.get(&start).cloned()))
}

fn unmask_pipe(s: &str) -> String {
    match PIPE.get() {
        Some(m) if s.contains(m) => s.replace(m, "|"),
        _ => s.to_string(),
    }
}

/// What reading one list of events keeps from block to block: the column
/// containers of the text, and the list's top-level events.
struct BlockCx<'c, 't> {
    containers: &'c crate::columns::Containers<'t>,
    /// The index of each top-level event, once a container asks (`None`
    /// when their starts do not run in order).
    tops: OnceCell<Option<Vec<usize>>>,
}

impl<'c, 't> BlockCx<'c, 't> {
    fn new(containers: &'c crate::columns::Containers<'t>) -> Self {
        BlockCx { containers, tops: OnceCell::new() }
    }

    /// From top-level event `i` on, the top-level events starting before
    /// byte `end`: the index after the last of them, and where it ends.
    /// Found by halving, so a container nested in many others costs no
    /// walk over the blocks of each.
    fn blocks_before(&self, events: &[(Event, Range<usize>)], i: usize, end: usize) -> (usize, usize) {
        let tops = self.tops.get_or_init(|| {
            let mut tops = Vec::new();
            let mut j = 0;
            while j < events.len() {
                tops.push(j);
                j = skip(events, j);
            }
            tops.windows(2).all(|w| events[w[0]].1.start <= events[w[1]].1.start).then_some(tops)
        });
        if let Some(tops) = tops
            && let Ok(p) = tops.binary_search(&i)
        {
            let q = p + 1 + tops[p + 1..].partition_point(|&t| events[t].1.start < end);
            return (tops.get(q).copied().unwrap_or(events.len()), events[tops[q - 1]].1.end);
        }
        let (mut j, mut last_end) = (skip(events, i), events[i].1.end);
        // The end of what holds event `i` is the end of its blocks.
        while j < events.len() && !matches!(events[j].0, Event::End(_)) && events[j].1.start < end {
            last_end = events[j].1.end;
            j = skip(events, j);
        }
        (j, last_end)
    }

    /// The container opening at the HTML block of event `i`, when a block
    /// ends where it does: the byte it ends at, and the index of the event
    /// after it.
    fn container_at(&self, text: &str, events: &[(Event, Range<usize>)], i: usize) -> Option<(usize, usize)> {
        let start = events[i].1.start.min(text.len());
        let end = start + self.containers.len_at(start)?;
        let (next, last_end) = self.blocks_before(events, i, end);
        (trim_breaks(text, start, last_end.min(text.len())) == end).then_some((end, next))
    }
}

/// Whether a blank line stands strictly between `from`'s line and `to`'s line in `text`.
fn has_blank_line_between(text: &str, from: usize, to: usize) -> bool {
    let Some(slice) = text.get(from..to) else { return false };
    let Some((_, rest)) = slice.split_once('\n') else { return false };
    let Some((middle, _)) = rest.rsplit_once('\n') else { return false };
    middle.split('\n').any(|line| line.trim_matches([' ', '\t', '\r']).is_empty())
}

/// Reads the block(s) starting at event `i`, pushing into `out` and returning the next index.
/// Lists nest by calling this again for every level, so what does not lead to a list
/// is read in functions of its own: their variables would take stack at every level.
fn read_block_into(
    text: &str,
    events: &[(Event, Range<usize>)],
    i: usize,
    quote_depth: usize,
    list_indent: usize,
    cx: &BlockCx<'_, '_>,
    out: &mut Vec<Block>,
    heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) -> usize {
    let (event, range) = &events[i];
    let next = skip(events, i);
    match event {
        Event::Start(Tag::Paragraph) => read_paragraph(text, &events[i + 1..next - 1], out, loc_nodes),
        Event::Start(Tag::Heading { level, .. }) => {
            read_heading(text, range, *level as u8, &events[i + 1..next - 1], out, heading_spans, loc_nodes);
        }
        Event::Start(Tag::List(start)) => {
            let list = &events[i..next];
            read_list(text, list, *start, quote_depth, cx.containers, out, heading_spans, fold_nodes, loc_nodes);
        }
        Event::Start(Tag::BlockQuote(_)) if quote_depth < crate::quote::MAX_QUOTE_DEPTH => {
            read_quote(text, range, quote_depth, out, heading_spans, fold_nodes, loc_nodes);
        }
        Event::Start(Tag::HtmlBlock) => {
            return read_html(text, events, i, quote_depth, cx, out, heading_spans, fold_nodes, loc_nodes);
        }
        Event::Start(Tag::CodeBlock(_)) => {
            push_raw_span(range, fold_nodes);
            out.push(Block::raw(code_block_source(text, range, list_indent), RawKind::Code));
        }
        Event::Start(Tag::Table(_)) => {
            if let Some(locs) = loc_nodes {
                locs.push(LocNode::Leaf(range.start.min(text.len()), BlockRefKind::Table));
            }
            let source = code_block_source(text, range, list_indent);
            if matches!(fold_nodes, Some((FoldReader::Raw(_), _)))
                && matches!(crate::rawview::parse(RawKind::Table, &source), crate::rawview::RawView::Fallback)
            {
                push_raw_span(range, fold_nodes);
            }
            out.push(Block::raw(source, RawKind::Table));
        }
        Event::Start(tag) => read_raw(text, range, raw_kind(tag), quote_depth, out, fold_nodes, loc_nodes),
        Event::Rule => out.push(raw_block(text, range, RawKind::Rule)),
        Event::End(_) => return i + 1,
        _ => {
            push_raw_span(range, fold_nodes);
            out.push(raw_block(text, range, RawKind::Other));
        }
    }
    next
}

/// Text a raw block draws as a code card: only the reader inside raw blocks numbers those.
fn push_raw_span(range: &Range<usize>, fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>) {
    if let Some((FoldReader::Raw(_), nodes)) = fold_nodes {
        nodes.push(FoldNode::Raw(vec![range.clone()]));
    }
}

/// A paragraph, or the display formula it is all of.
fn read_paragraph(
    text: &str,
    inner: &[(Event, Range<usize>)],
    out: &mut Vec<Block>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    if let [(Event::DisplayMath(_), range)] = inner {
        let tex = match math_token_at(range.start) {
            Some(tok) => (tok.kind == MathTokenKind::Display).then(|| unmask_pipe(&tok.tex)),
            None => display_math(&text[range.clone()]),
        };
        if let Some(tex) = tex {
            out.push(Block::MathDisplay { tex });
            if let Some(locs) = loc_nodes {
                locs.push(LocNode::None);
            }
            return;
        }
    }
    push_paragraph(text, inner, false, out, loc_nodes);
}

fn read_heading(
    text: &str,
    range: &Range<usize>,
    level: u8,
    inner: &[(Event, Range<usize>)],
    out: &mut Vec<Block>,
    heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    let mut content = read_inlines(text, inner);
    normalise_inlines(&mut content);
    out.push(Block::Heading { level, content });
    let from = range.start.min(text.len());
    if let Some(spans) = heading_spans {
        let to = trim_breaks(text, from, range.end.min(text.len()));
        spans.push(Some(from..to));
    }
    if let Some(locs) = loc_nodes {
        locs.push(LocNode::Leaf(from, BlockRefKind::Heading));
    }
}

/// The list of `events`, its start and end among them.
fn read_list(
    text: &str,
    events: &[(Event, Range<usize>)],
    start: Option<u64>,
    quote_depth: usize,
    containers: &crate::columns::Containers<'_>,
    out: &mut Vec<Block>,
    mut heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    let mut items = Vec::new();
    let mut item_folds = Vec::new();
    let mut item_locs = Vec::new();
    let folds_of = fold_nodes.as_ref().map(|(reader, _)| *reader);
    let mut tight = true;
    let mut prev_empty: Option<usize> = None;
    let mut j = 1;
    while j < events.len() - 1 {
        if !matches!(events[j].0, Event::Start(Tag::Item)) {
            j += 1;
            continue;
        }
        let end = skip(events, j);
        let item_start = events[j].1.start.min(text.len());
        if prev_empty.is_some_and(|prev| has_blank_line_between(text, prev, item_start)) {
            tight = false;
        }
        prev_empty = (j + 1 == end - 1).then_some(item_start);
        let (item, loose, folds, locs) = read_item(
            text,
            &events[j + 1..end - 1],
            quote_depth,
            item_indent(text, &events[j..]),
            containers,
            heading_spans.as_deref_mut(),
            folds_of,
            loc_nodes.is_some(),
        );
        tight &= !loose;
        items.push(item);
        item_folds.push(folds);
        item_locs.push(locs);
        j = end;
    }
    let marker = list_marker(&text[events[0].1.start.min(text.len())..], start.is_some());
    if let Some((_, nodes)) = fold_nodes {
        nodes.push(FoldNode::List(item_folds));
    }
    if let Some(locs) = loc_nodes {
        locs.push(LocNode::List(item_locs));
    }
    out.push(Block::List { start, marker, tight, items });
}

/// The column the content of the item that `events` begins with stands at.
fn item_indent(text: &str, events: &[(Event, Range<usize>)]) -> usize {
    let task = match events.get(1) {
        Some((Event::Start(Tag::Paragraph), _)) => events.get(2),
        first => first,
    };
    let task_start = match task {
        Some((Event::TaskListMarker(_), r)) => Some(r.start),
        _ => None,
    };
    list_item_indent(text, events[0].1.start, task_start)
}

fn read_quote(
    text: &str,
    range: &Range<usize>,
    quote_depth: usize,
    out: &mut Vec<Block>,
    heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    let start = range.start.min(text.len());
    let line_start = text[..start].rfind(['\n', '\r']).map_or(0, |k| k + 1);
    let to = trim_breaks(text, start, range.end.min(text.len()));
    let (children, spans, mut folds, mut locs) = crate::quote::parse_quote_children_with_spans(
        &text[start..to],
        start.saturating_sub(line_start),
        quote_depth + 1,
        heading_spans.is_some(),
        fold_nodes.as_ref().map(|(reader, _)| *reader),
        loc_nodes.is_some(),
    );
    if let Some((_, nodes)) = fold_nodes {
        for f in &mut folds {
            f.map_ranges(&|r| start + r.start..start + r.end);
        }
        nodes.push(FoldNode::Quote(folds));
    }
    if let Some(out) = loc_nodes {
        LocNode::map_offsets(&mut locs, |off| start + off);
        out.push(LocNode::Quote(locs));
    }
    if let Some(out) = heading_spans {
        out.extend(spans.into_iter().map(|opt| opt.map(|r| start + r.start..start + r.end)));
    }
    out.push(Block::Quote(children));
}

/// The column block `source`, with the places of its headings when they are wanted.
fn parse_columns(source: &str, want_headings: bool) -> Option<(Block, Vec<Option<Range<usize>>>)> {
    if want_headings {
        crate::columns::parse_block_with_heading_spans(source)
    } else {
        crate::columns::parse_block(source).map(|cols| (cols, Vec::new()))
    }
}

/// Pushes the column block read at `start` of `text`, whose bodies stand at `bodies`.
fn push_columns(
    text: &str,
    start: usize,
    (cols, spans): (Block, Vec<Option<Range<usize>>>),
    bodies: impl FnOnce() -> Option<Vec<Range<usize>>>,
    quote_depth: usize,
    out: &mut Vec<Block>,
    heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    if let Some(out) = heading_spans {
        out.extend(spans.into_iter().map(|opt| opt.map(|r| start + r.start..start + r.end)));
    }
    if fold_nodes.is_some() || loc_nodes.is_some() {
        let bodies = bodies().unwrap_or_default();
        if let Some(locs) = loc_nodes {
            locs.push(column_locs(text, &bodies, |off| off));
        }
        if let Some((reader, nodes)) = fold_nodes {
            nodes.push(column_folds(text, bodies, reader.in_columns(quote_depth)));
        }
    }
    out.push(cols);
}

/// The column block or the HTML block starting at event `i`; the index of the event after it.
fn read_html(
    text: &str,
    events: &[(Event, Range<usize>)],
    i: usize,
    quote_depth: usize,
    cx: &BlockCx<'_, '_>,
    out: &mut Vec<Block>,
    heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) -> usize {
    let range = &events[i].1;
    let start = range.start.min(text.len());
    if let Some((end, after)) = cx.container_at(text, events, i)
        && let Some(cols) = parse_columns(&text[start..end], heading_spans.is_some())
    {
        let bodies = || cx.containers.bodies_at(start).map(|(b, _)| b);
        push_columns(text, start, cols, bodies, quote_depth, out, heading_spans, fold_nodes, loc_nodes);
        return after;
    }
    let next = skip(events, i);
    let source = html_block_source(text, range, &events[i + 1..next - 1]);
    if fold_nodes.is_some() || loc_nodes.is_some() {
        let to = trim_breaks(text, start, range.end.min(text.len()));
        let places = crate::quote::quote_places(&text[start..to], &source, start);
        if let Some((reader, nodes)) = fold_nodes {
            let map_span = |r| crate::quote::quote_range(&places, r).unwrap_or(start..start);
            if crate::details::match_open(&source).is_some()
                && let Some(len) = crate::details::open_tag_len(&source)
            {
                let raw_tags = reader.raw_tags(RawKind::Html, &source, quote_depth).into_iter().map(map_span).collect();
                nodes.push(FoldNode::HtmlOpen { open_tag: map_span(0..len), raw_tags });
            } else {
                nodes.push(FoldNode::raw(reader, RawKind::Html, &source, quote_depth, map_span));
            }
        }
        if let Some(locs) = loc_nodes {
            locs.push(raw_loc(RawKind::Html, &source, |off| places.get(off).copied().unwrap_or(start)));
        }
    }
    out.push(Block::raw(source, RawKind::Html));
    next
}

/// A block kept as its source: a quote deeper than quotes are read, or anything unknown.
fn read_raw(
    text: &str,
    range: &Range<usize>,
    kind: RawKind,
    quote_depth: usize,
    out: &mut Vec<Block>,
    fold_nodes: Option<(FoldReader, &mut Vec<FoldNode>)>,
    loc_nodes: Option<&mut Vec<LocNode>>,
) {
    let block = raw_block(text, range, kind);
    let start = range.start.min(text.len());
    if let Block::Raw { source, .. } = &block {
        if let Some((reader, nodes)) = fold_nodes
            && (kind == RawKind::Quote || (kind == RawKind::Other && matches!(reader, FoldReader::Raw(_))))
        {
            nodes.push(FoldNode::raw(reader, kind, source, quote_depth, |r| start + r.start..start + r.end));
        }
        if kind == RawKind::Quote
            && let Some(locs) = loc_nodes
        {
            locs.push(raw_loc(kind, source, |off| start + off));
        }
    }
    out.push(block);
}

/// Where the texts of the raw block `source` stand; `at` gives the place of an offset in it.
pub(crate) fn raw_loc(kind: RawKind, source: &str, at: impl Fn(usize) -> usize) -> LocNode {
    match kind {
        RawKind::Table => LocNode::Leaf(at(0), BlockRefKind::Table),
        RawKind::Html => {
            let bodies = crate::columns::parse(source).and_then(|_| crate::columns::Containers::new(source).whole());
            match bodies {
                Some(bodies) => column_locs(source, &bodies, at),
                None => LocNode::Leaf(at(0), BlockRefKind::RawHtml),
            }
        }
        RawKind::Quote if source.contains("[^") || source.contains("^[") => {
            let inner = crate::quote::quote_inner(source, 0);
            if inner.trim().is_empty() {
                return LocNode::None;
            }
            let places = crate::quote::quote_places(source, &inner, 0);
            let (_, mut locs) = parse_blocks_with_locs(&inner);
            LocNode::map_offsets(&mut locs, |off| at(places.get(off).copied().unwrap_or(0)));
            LocNode::Quote(locs)
        }
        _ => LocNode::None,
    }
}

/// The places in each column of `text`, whose bodies stand at `bodies`.
fn column_locs(text: &str, bodies: &[Range<usize>], at: impl Fn(usize) -> usize) -> LocNode {
    let locs = |body: &Range<usize>| {
        let (_, mut locs) = parse_blocks_with_locs(&text[body.clone()]);
        LocNode::map_offsets(&mut locs, |off| at(body.start + off));
        locs
    };
    LocNode::Columns(bodies.iter().map(locs).collect())
}

/// `$$…$$` written as a paragraph of its own: the TeX inside.
fn display_math(source: &str) -> Option<String> {
    let inner = source.strip_prefix("$$")?.strip_suffix("$$")?;
    Some(normalize_math_tex(inner, true))
}

fn normalize_math_tex(s: &str, trim_nl: bool) -> String {
    let norm;
    let body = if s.contains('\r') {
        norm = s.replace("\r\n", "\n");
        norm.as_str()
    } else {
        s
    };
    if trim_nl { body.trim_matches('\n') } else { body }.to_string()
}

/// Whether `r` stands on lines of its own: only indent before it on its first
/// line (or it opens the block's text: `opens`), nothing after it on its last.
fn on_own_lines(text: &str, r: &Range<usize>, opens: bool) -> bool {
    let (from, to) = (r.start.min(text.len()), r.end.min(text.len()));
    let line_start = text[..from].rfind('\n').map_or(0, |k| k + 1);
    let line_end = text[to..].find('\n').map_or(text.len(), |k| to + k);
    (opens || text[line_start..from].trim().is_empty()) && text[to..line_end].trim().is_empty()
}

/// The TeX of a display formula that interrupts the paragraph it is read in:
/// a masked `\[…\]`-style token, or a `$$…$$` on lines of its own (Electron's
/// `folio_math_block` interrupts a paragraph, in a list item or a quote too,
/// and opens one: `- $$x$$` right after a list marker is a block). In a tight
/// item's text a token right after the list marker stays inline.
fn display_in_paragraph(text: &str, event: &Event, r: &Range<usize>, tight_item: bool, opens: bool) -> Option<String> {
    let Event::DisplayMath(tex) = event else { return None };
    match math_token_at(r.start) {
        Some(tok) => (tok.kind == MathTokenKind::Display && (!tight_item || on_own_lines(text, r, false)))
            .then(|| unmask_pipe(&tok.tex)),
        None => on_own_lines(text, r, opens).then(|| normalize_math_tex(&cow(tex), true)),
    }
}

/// A paragraph's inline events as blocks: one paragraph, split around the
/// display formulas that interrupt it (`display_in_paragraph`).
fn push_paragraph(
    text: &str,
    inner: &[(Event, Range<usize>)],
    tight_item: bool,
    out: &mut Vec<Block>,
    mut loc_nodes: Option<&mut Vec<LocNode>>,
) {
    let splits: Vec<(usize, String)> = inner
        .iter()
        .enumerate()
        .filter_map(|(k, (ev, r))| display_in_paragraph(text, ev, r, tight_item, k == 0).map(|tex| (k, tex)))
        .collect();
    if splits.is_empty() {
        let mut inlines = read_inlines(text, inner);
        normalise_inlines(&mut inlines);
        out.push(Block::Paragraph(inlines));
        if let Some(locs) = loc_nodes {
            let node = inner
                .first()
                .map_or(LocNode::None, |(_, r)| LocNode::Leaf(r.start.min(text.len()), BlockRefKind::Paragraph));
            locs.push(node);
        }
        return;
    }
    let flush_para = |slice: &[(Event, Range<usize>)], out: &mut Vec<Block>, locs: &mut Option<&mut Vec<LocNode>>| {
        let mut a = 0usize;
        let mut b = slice.len();
        while a < b && matches!(slice[a].0, Event::SoftBreak | Event::HardBreak) {
            a += 1;
        }
        while b > a && matches!(slice[b - 1].0, Event::SoftBreak | Event::HardBreak) {
            b -= 1;
        }
        if a < b {
            let mut inlines = read_inlines(text, &slice[a..b]);
            normalise_inlines(&mut inlines);
            if !inlines.is_empty() {
                out.push(Block::Paragraph(inlines));
                if let Some(locs) = locs.as_deref_mut() {
                    locs.push(LocNode::Leaf(slice[a].1.start.min(text.len()), BlockRefKind::Paragraph));
                }
            }
        }
    };
    let mut seg_start = 0usize;
    for (k, tex) in splits {
        flush_para(&inner[seg_start..k], out, &mut loc_nodes);
        out.push(Block::MathDisplay { tex });
        if let Some(locs) = loc_nodes.as_deref_mut() {
            locs.push(LocNode::None);
        }
        seg_start = k + 1;
    }
    flush_para(&inner[seg_start..], out, &mut loc_nodes);
}

/// Raw HTML block source built from its inner `Event::Html` line slices so
/// enclosing list-item indentation is stripped while unmasked bytes remain intact.
fn html_block_source(text: &str, range: &Range<usize>, inner: &[(Event, Range<usize>)]) -> String {
    let mut out = String::new();
    let mut any = false;
    for (k, (ev, r)) in inner.iter().enumerate() {
        if let Event::Html(_) = ev {
            any = true;
            let from = r.start.min(text.len());
            let to = r.end.min(text.len());
            if from < to {
                out.push_str(&text[from..to]);
            }
            // A CRLF line's slice stops before its `\r\n`: keep the line end
            // unless the next slice covers it (an LF slice already has its `\n`).
            let rest = &text[to..];
            let brk = if rest.starts_with("\r\n") { 2 } else { usize::from(rest.starts_with('\n')) };
            let next = inner[k + 1..].iter().find(|(e, _)| matches!(e, Event::Html(_))).map(|(_, r)| r.start);
            if brk > 0 && !out.ends_with('\n') && next.is_none_or(|s| s >= to + brk) {
                out.push_str(&text[to..to + brk]);
            }
        }
    }
    if any {
        while out.ends_with(['\n', '\r']) {
            out.pop();
        }
        return out;
    }
    let from = range.start.min(text.len());
    let to = trim_breaks(text, from, range.end.min(text.len()));
    text[from..to].to_string()
}

/// CommonMark §5.2 continuation column of the list item starting at `item_start`.
pub(crate) fn list_item_indent(text: &str, item_start: usize, task_start: Option<usize>) -> usize {
    let mut pos = item_start.min(text.len());
    let line_start = text[..pos].rfind('\n').map_or(0, |k| k + 1);
    if let Some(box_start) = task_start
        && box_start >= line_start
        && box_start < pos
    {
        let head = text[line_start..box_start].trim_end_matches([' ', '\t']);
        let before = head.strip_suffix(['-', '*', '+']).or_else(|| {
            let digits = head.strip_suffix(['.', ')'])?;
            let trimmed = digits.trim_end_matches(|c: char| c.is_ascii_digit());
            (trimmed.len() < digits.len()).then_some(trimmed)
        });
        if let Some(before) = before {
            pos = line_start + before.len();
        }
    }
    list_item_prefix(&text[line_start..], pos - line_start).content
}

pub(crate) struct ItemPrefix {
    pub marker: Range<usize>,
    pub gap_end: usize,
    pub indent: usize,
    pub content: usize,
}

/// The marker bytes and both columns, relative to the start of this line.
pub(crate) fn list_item_prefix(text: &str, pos: usize) -> ItemPrefix {
    let mut col = crate::codeblock::column_after(0, &text[..pos]);
    let bytes = text.as_bytes();
    let mut i = pos;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                col += 1;
                i += 1;
            }
            b'\t' => {
                col += 4 - (col % 4);
                i += 1;
            }
            _ => break,
        }
    }
    let start = i;
    let indent = col;
    if i < bytes.len() && matches!(bytes[i], b'-' | b'*' | b'+') {
        col += 1;
        i += 1;
    } else {
        let mut d = i;
        while d < bytes.len() && bytes[d].is_ascii_digit() {
            d += 1;
        }
        if d > i && d < bytes.len() && matches!(bytes[d], b'.' | b')') {
            let marker_len = d + 1 - i;
            col += marker_len;
            i = d + 1;
        } else {
            return ItemPrefix { marker: start..start, gap_end: start, indent, content: col };
        }
    }
    let marker = start..i;
    let after_marker = col;
    let mut ws_cols = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                ws_cols += 1;
                col += 1;
                i += 1;
            }
            b'\t' => {
                let step = 4 - (col % 4);
                ws_cols += step;
                col += step;
                i += 1;
            }
            _ => break,
        }
    }
    // Empty items and indented code consume one column of padding.
    // The rest of that whitespace belongs to the body.
    let (content, gap_end) = if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\r') || ws_cols >= 5 {
        (after_marker + 1, marker.end + usize::from(i > marker.end))
    } else {
        (after_marker + ws_cols.max(1), i)
    };
    ItemPrefix { marker, gap_end, indent, content }
}

/// Appends `line` to `out` with up to `max_cols` leading indentation columns
/// (4-column tab stops) removed. When `marker_line` is true, non-whitespace
/// characters before `max_cols` (list markers on the first line) count toward
/// the stripped columns; otherwise a short line's content is kept intact.
pub(crate) fn push_stripped_cols(out: &mut String, line: &str, max_cols: usize, marker_line: bool) {
    let mut col = 0usize;
    for (i, ch) in line.char_indices() {
        if col >= max_cols {
            out.push_str(&line[i..]);
            return;
        }
        match ch {
            ' ' => col += 1,
            '\t' => {
                let next = col + (4 - (col % 4));
                if next > max_cols {
                    for _ in 0..(next - max_cols) {
                        out.push(' ');
                    }
                    out.push_str(&line[i + 1..]);
                    return;
                }
                col = next;
            }
            '\r' => {
                out.push_str(&line[i..]);
                return;
            }
            _ if marker_line => col += 1,
            _ => {
                out.push_str(&line[i..]);
                return;
            }
        }
    }
}

fn code_block_source(text: &str, range: &Range<usize>, list_indent: usize) -> String {
    let from = range.start.min(text.len());
    let to = trim_breaks(text, from, range.end.min(text.len()));
    if list_indent == 0 {
        return text[from..to].to_string();
    }
    let line_start = text[..from].rfind('\n').map_or(0, |k| k + 1);
    let mut out = String::with_capacity(to.saturating_sub(line_start));
    for (k, line) in text[line_start..to].split('\n').enumerate() {
        if k > 0 {
            out.push('\n');
        }
        push_stripped_cols(&mut out, line, list_indent, k == 0);
    }
    while out.ends_with(['\n', '\r']) {
        out.pop();
    }
    out
}

/// A list item: its blocks, and whether it reads as loose.
fn read_item(
    text: &str,
    events: &[(Event, Range<usize>)],
    quote_depth: usize,
    list_indent: usize,
    containers: &crate::columns::Containers<'_>,
    mut heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
    folds_of: Option<FoldReader>,
    want_locs: bool,
) -> (ListItem, bool, Vec<FoldNode>, Vec<LocNode>) {
    let want_folds = folds_of.is_some();
    let cx = BlockCx::new(containers);
    let mut task = None;
    let mut blocks = Vec::new();
    let mut nodes = Vec::new();
    let mut locs = Vec::new();
    let mut loose = false;
    let mut inline_run: Vec<(Event, Range<usize>)> = Vec::new();
    let flush = |run: &mut Vec<(Event, Range<usize>)>, blocks: &mut Vec<Block>, locs: &mut Vec<LocNode>| {
        if !run.is_empty() {
            push_paragraph(text, run, true, blocks, want_locs.then_some(locs));
            run.clear();
        }
    };
    // One node for each block read so far.
    let fill = |len: usize, nodes: &mut Vec<FoldNode>, locs: &mut Vec<LocNode>| {
        if want_folds {
            nodes.resize_with(len, || FoldNode::None);
        }
        if want_locs {
            locs.resize_with(len, || LocNode::None);
        }
    };
    let mut j = 0;
    while j < events.len() {
        match &events[j].0 {
            Event::TaskListMarker(checked) => {
                task = Some(*checked);
                j += 1;
            }
            Event::Start(tag) if is_block_tag(tag) => {
                flush(&mut inline_run, &mut blocks, &mut locs);
                fill(blocks.len(), &mut nodes, &mut locs);
                if matches!(tag, Tag::Paragraph) {
                    loose = true;
                    if j == 0 && task.is_none() && blocks.is_empty() {
                        if let Some((Event::TaskListMarker(checked), _)) = events.get(j + 1) {
                            task = Some(*checked);
                            let end = skip(events, j);
                            push_paragraph(text, &events[j + 2..end - 1], false, &mut blocks, want_locs.then_some(&mut locs));
                            fill(blocks.len(), &mut nodes, &mut locs);
                            j = end;
                            continue;
                        }
                    }
                }
                let node_out = folds_of.map(|reader| (reader, &mut nodes));
                let loc_out = want_locs.then_some(&mut locs);
                j = read_block_into(
                    text,
                    events,
                    j,
                    quote_depth,
                    list_indent,
                    &cx,
                    &mut blocks,
                    heading_spans.as_deref_mut(),
                    node_out,
                    loc_out,
                );
                fill(blocks.len(), &mut nodes, &mut locs);
            }
            // A block without a tag of its own.
            Event::Rule => {
                flush(&mut inline_run, &mut blocks, &mut locs);
                blocks.push(raw_block(text, &events[j].1, RawKind::Rule));
                fill(blocks.len(), &mut nodes, &mut locs);
                j += 1;
            }
            _ => {
                let end = skip(events, j);
                inline_run.extend(events[j..end].iter().cloned());
                j = end;
            }
        }
    }
    flush(&mut inline_run, &mut blocks, &mut locs);
    fill(blocks.len(), &mut nodes, &mut locs);
    let (mut blocks, mut out_nodes, mut out_locs) = if want_folds || want_locs {
        crate::details::fold_blocks_with_folds(
            blocks,
            want_folds.then_some(nodes),
            want_locs.then_some(locs),
        )
    } else {
        (crate::details::fold_blocks(blocks), Vec::new(), Vec::new())
    };
    if blocks.is_empty() {
        // As the editor leaves an item it emptied: a place to type in.
        blocks.push(Block::empty_paragraph());
        if want_folds {
            out_nodes.push(FoldNode::None);
        }
        if want_locs {
            out_locs.push(LocNode::None);
        }
    }
    (ListItem::new(task, blocks), loose, out_nodes, out_locs)
}

fn is_block_tag(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Table(_)
            | Tag::FootnoteDefinition(_)
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
    )
}

fn cow(s: &CowStr) -> String {
    let pipe_fixed = match PIPE.get() {
        Some(m) if s.contains(m) => Cow::Owned(s.replace(m, "|")),
        _ => Cow::Borrowed(s.as_ref()),
    };
    if !HAS_CJK_MASK.get() {
        return pipe_fixed.into_owned();
    }
    CJK_PUNCT_MAP.with(|map| {
        let map = map.borrow();
        if map.is_empty() {
            pipe_fixed.into_owned()
        } else {
            unmask_cjk_punct(&pipe_fixed, &map)
        }
    })
}

fn wrap_html(mut node: Inline, stack: &[HtmlMark]) -> Inline {
    let mut seen: Vec<&HtmlMark> = Vec::new();
    for m in stack {
        if !seen.contains(&m) {
            seen.push(m);
        }
    }
    for m in seen.into_iter().rev() {
        node = Inline::Html { mark: m.clone(), children: vec![node] };
    }
    node
}

fn emit_text_splitting_footnotes(
    buf: &str,
    marks: Marks,
    html_stack: &[HtmlMark],
    link_stack: &mut Vec<(String, String, Option<LinkRef>, Vec<Inline>)>,
    out: &mut Vec<Inline>,
) {
    let push_node = |node: Inline,
                     html_stack: &[HtmlMark],
                     link_stack: &mut Vec<(String, String, Option<LinkRef>, Vec<Inline>)>,
                     out: &mut Vec<Inline>| {
        let wrapped = wrap_html(node, html_stack);
        if let Some((_, _, _, children)) = link_stack.last_mut() {
            children.push(wrapped);
        } else {
            out.push(wrapped);
        }
    };
    let mut pos = 0;
    while let Some(rel) = buf[pos..].find("[^") {
        let start = pos + rel;
        if let Some(close_rel) = buf[start + 2..].find(']') {
            let end = start + 2 + close_rel + 1;
            let cand = &buf[start..end];
            if crate::footnotes::parse_footnote_ref(cand).is_some() {
                if start > pos {
                    push_node(
                        Inline::Text { text: buf[pos..start].to_string(), marks },
                        html_stack,
                        link_stack,
                        out,
                    );
                }
                push_node(Inline::Raw { source: cand.to_string() }, html_stack, link_stack, out);
                pos = end;
                continue;
            }
        }
        // Not a valid `[^label]`: emit up through `[^` and keep scanning after it.
        push_node(
            Inline::Text { text: buf[pos..start + 2].to_string(), marks },
            html_stack,
            link_stack,
            out,
        );
        pos = start + 2;
    }
    if pos < buf.len() {
        push_node(Inline::Text { text: buf[pos..].to_string(), marks }, html_stack, link_stack, out);
    }
}

fn link_ref_label(link_type: LinkType, id: &CowStr, raw: &str) -> Option<LinkRef> {
    let fallback_label = || {
        let s = raw.trim();
        match link_type {
            LinkType::Reference | LinkType::ReferenceUnknown => {
                let inner = s.strip_suffix(']')?;
                let open = inner.rfind('[')?;
                Some(inner[open + 1..].to_string())
            }
            LinkType::Collapsed | LinkType::CollapsedUnknown => {
                let inner = s.strip_prefix('[')?.strip_suffix("][]")?;
                Some(inner.to_string())
            }
            LinkType::Shortcut | LinkType::ShortcutUnknown => {
                let inner = s.strip_prefix('[')?.strip_suffix(']')?;
                Some(inner.to_string())
            }
            _ => None,
        }
    };
    let label = || {
        let s = cow(id);
        if s.is_empty() { fallback_label().unwrap_or(s) } else { s }
    };
    match link_type {
        LinkType::Reference | LinkType::ReferenceUnknown => Some(LinkRef::Full(label())),
        LinkType::Collapsed | LinkType::CollapsedUnknown => Some(LinkRef::Collapsed(label())),
        LinkType::Shortcut | LinkType::ShortcutUnknown => Some(LinkRef::Shortcut(label())),
        _ => None,
    }
}

fn read_inlines(text: &str, events: &[(Event, Range<usize>)]) -> Vec<Inline> {
    let (open_html, close_html) = pair_html_events(events);
    let mut out = Vec::new();
    let mut marks = Marks::default();
    let mut html_stack: Vec<HtmlMark> = Vec::new();
    let mut link_stack: Vec<(String, String, Option<LinkRef>, Vec<Inline>)> = Vec::new();
    let mut text_buf = String::new();
    let flush_text = |buf: &mut String,
                      marks: Marks,
                      html_stack: &[HtmlMark],
                      link_stack: &mut Vec<(String, String, Option<LinkRef>, Vec<Inline>)>,
                      out: &mut Vec<Inline>| {
        if !buf.is_empty() {
            emit_text_splitting_footnotes(buf, marks, html_stack, link_stack, out);
            buf.clear();
        }
    };
    let emit = |node: Inline,
                html_stack: &[HtmlMark],
                link_stack: &mut Vec<(String, String, Option<LinkRef>, Vec<Inline>)>,
                out: &mut Vec<Inline>| {
        let wrapped = wrap_html(node, html_stack);
        if let Some((_, _, _, children)) = link_stack.last_mut() {
            children.push(wrapped);
        } else {
            out.push(wrapped);
        }
    };
    let mut j = 0;
    while j < events.len() {
        let (event, range) = &events[j];
        match event {
            Event::Text(t) => {
                let raw_escaped = text.get(range.clone()).is_some_and(|s| s.starts_with('\\'));
                if raw_escaped || !link_stack.is_empty() {
                    flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                    emit(Inline::Text { text: cow(t), marks }, &html_stack, &mut link_stack, &mut out);
                } else {
                    text_buf.push_str(&cow(t));
                }
            }
            Event::Code(t) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                emit(Inline::Code { text: cow(t), marks }, &html_stack, &mut link_stack, &mut out);
            }
            Event::InlineMath(t) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                let tex = normalize_math_tex(&cow(t), false);
                emit(Inline::Math { tex, delim: MathDelim::Dollar }, &html_stack, &mut link_stack, &mut out);
            }
            Event::DisplayMath(t) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                let node = match math_token_at(range.start) {
                    Some(tok) if tok.kind == MathTokenKind::InlineParen => {
                        Inline::Math { tex: unmask_pipe(&tok.tex), delim: MathDelim::Paren }
                    }
                    Some(tok) if tok.kind == MathTokenKind::Display => {
                        let raw = text.get(range.clone()).unwrap_or("").trim();
                        let delim = if raw.starts_with("\\[") && raw.ends_with("\\]") {
                            MathDelim::Bracket
                        } else if raw.starts_with("\\begin{") {
                            MathDelim::Env
                        } else {
                            MathDelim::DoubleDollar
                        };
                        Inline::Math { tex: unmask_pipe(&tok.tex), delim }
                    }
                    Some(tok) if tok.kind == MathTokenKind::InlineFootnote => {
                        Inline::Raw { source: text[range.clone()].to_string() }
                    }
                    _ => {
                        let tex = text
                            .get(range.clone())
                            .and_then(display_math)
                            .unwrap_or_else(|| cow(t));
                        Inline::Math { tex, delim: MathDelim::DoubleDollar }
                    }
                };
                emit(node, &html_stack, &mut link_stack, &mut out);
            }
            Event::SoftBreak => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                emit(Inline::SoftBreak, &html_stack, &mut link_stack, &mut out);
            }
            Event::HardBreak => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                emit(Inline::HardBreak, &html_stack, &mut link_stack, &mut out);
            }
            Event::Start(Tag::Emphasis) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.em = true;
            }
            Event::End(TagEnd::Emphasis) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.em = false;
            }
            Event::Start(Tag::Strong) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.strong = true;
            }
            Event::End(TagEnd::Strong) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.strong = false;
            }
            Event::Start(Tag::Strikethrough) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.strike = true;
            }
            Event::End(TagEnd::Strikethrough) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                marks.strike = false;
            }
            Event::Start(Tag::Link {
                link_type: link_type @ (LinkType::Inline
                    | LinkType::Reference
                    | LinkType::ReferenceUnknown
                    | LinkType::Collapsed
                    | LinkType::CollapsedUnknown
                    | LinkType::Shortcut
                    | LinkType::ShortcutUnknown),
                dest_url,
                title,
                id,
            }) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                let ref_label = link_ref_label(*link_type, id, text.get(range.clone()).unwrap_or(""));
                let (dest, title) = if ref_label.is_some() {
                    (String::new(), String::new())
                } else {
                    (cow(dest_url), cow(title))
                };
                link_stack.push((dest, title, ref_label, Vec::new()));
            }
            Event::End(TagEnd::Link) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                if let Some((dest, title, ref_label, children)) = link_stack.pop() {
                    let node = Inline::Link { dest, title, ref_label, children };
                    if let Some((_, _, _, parent)) = link_stack.last_mut() {
                        parent.push(node);
                    } else {
                        out.push(node);
                    }
                }
            }
            Event::InlineHtml(_) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                if let Some(m) = open_html.get(&j) {
                    html_stack.push(m.clone());
                } else if let Some(m) = close_html.get(&j) {
                    if let Some(pos) = html_stack.iter().rposition(|x| x == m) {
                        html_stack.remove(pos);
                    }
                } else {
                    emit(Inline::Raw { source: text[range.clone()].to_string() }, &html_stack, &mut link_stack, &mut out);
                }
            }
            Event::Start(_) => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                // Images, other links, footnote references: verbatim.
                let end = skip(events, j);
                emit(Inline::Raw { source: text[range.clone()].to_string() }, &html_stack, &mut link_stack, &mut out);
                j = end;
                continue;
            }
            Event::End(_) => {}
            _ => {
                flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
                emit(Inline::Raw { source: text[range.clone()].to_string() }, &html_stack, &mut link_stack, &mut out);
            }
        }
        j += 1;
    }
    flush_text(&mut text_buf, marks, &html_stack, &mut link_stack, &mut out);
    while let Some((dest, title, ref_label, children)) = link_stack.pop() {
        let node = Inline::Link { dest, title, ref_label, children };
        if let Some((_, _, _, parent)) = link_stack.last_mut() {
            parent.push(node);
        } else {
            out.push(node);
        }
    }
    out
}

/// The marker character of a list whose first item starts `at`.
fn list_marker(at: &str, ordered: bool) -> char {
    let s = at.trim_start_matches([' ', '\t']);
    if ordered {
        s.trim_start_matches(|c: char| c.is_ascii_digit()).chars().next().filter(|&c| c == ')').unwrap_or('.')
    } else {
        s.chars().next().filter(|&c| c == '*' || c == '+').unwrap_or('-')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::round_trips;

    fn render_marks(inlines: &[Inline]) -> String {
        let mut out = String::new();
        for item in inlines {
            match item {
                Inline::Text { text, marks } => {
                    if marks.strong {
                        out.push_str("<strong>");
                    }
                    if marks.em {
                        out.push_str("<em>");
                    }
                    if marks.strike {
                        out.push_str("<del>");
                    }
                    out.push_str(text);
                    if marks.strike {
                        out.push_str("</del>");
                    }
                    if marks.em {
                        out.push_str("</em>");
                    }
                    if marks.strong {
                        out.push_str("</strong>");
                    }
                }
                Inline::Code { text, .. } => {
                    out.push_str("<code>");
                    out.push_str(text);
                    out.push_str("</code>");
                }
                Inline::Link { dest, ref_label, children, .. } => {
                    let resolved = ref_label
                        .as_ref()
                        .and_then(|lr| crate::read::lookup_active_ref_def(lr.label()));
                    let href = resolved.as_ref().map_or(dest.as_str(), |(d, _)| &**d);
                    out.push_str(&format!("<a href=\"{href}\">{}</a>", render_marks(children)));
                }
                Inline::Math { tex, delim } => out.push_str(&delim.wrap(tex)),
                Inline::Raw { source } => out.push_str(source),
                Inline::SoftBreak => out.push('\n'),
                Inline::HardBreak => out.push_str("<br>"),
                Inline::Html { mark, children } => {
                    out.push_str(&mark.open);
                    out.push_str(&render_marks(children));
                    out.push_str(&mark.close);
                }
            }
        }
        out
    }

    fn para_marks(src: &str, cjk: bool) -> String {
        let blocks = parse_blocks_with_cjk(src, cjk);
        match blocks.as_slice() {
            [Block::Paragraph(inlines)] => render_marks(inlines),
            other => panic!("expected single paragraph for {src:?}, got {other:?}"),
        }
    }

    #[test]
    fn cjk_emphasis_matches_electron_off_and_on() {
        let cases: &[(&str, &str, &str)] = &[
            // Electron's primary example and punctuation-closed emphasis beside CJK
            ("**定义：**其中", "**定义：**其中", "<strong>定义：</strong>其中"),
            ("*定义：*其中", "*定义：*其中", "<em>定义：</em>其中"),
            ("**（定义）**其中", "**（定义）**其中", "<strong>（定义）</strong>其中"),
            ("*斜体*。", "<em>斜体</em>。", "<em>斜体</em>。"),
            ("中**粗**文", "中<strong>粗</strong>文", "中<strong>粗</strong>文"),
            ("中文**（注）**中文", "中文**（注）**中文", "中文<strong>（注）</strong>中文"),
            ("中文*(note)*中文", "中文*(note)*中文", "中文<em>(note)</em>中文"),
            ("**foo:**中文", "**foo:**中文", "<strong>foo:</strong>中文"),
            // Two bold runs in one line
            ("**定义：**其中**重点**", "<strong>定义：其中</strong>重点", "<strong>定义：</strong>其中<strong>重点</strong>"),
            ("**定义：**其中 **重点**", "**定义：**其中 <strong>重点</strong>", "<strong>定义：</strong>其中 <strong>重点</strong>"),
            // Mixed Latin: CJK punctuation before/after Latin stays literal in both modes
            ("**定义：**foo", "**定义：**foo", "**定义：**foo"),
            ("a**（注）**b", "a**（注）**b", "a**（注）**b"),
            ("a*（b）*中文", "a*（b）*中文", "a*（b）*中文"),
            ("（*a*）", "（<em>a</em>）", "（<em>a</em>）"),
            ("foo**定义：**其中", "foo**定义：**其中", "foo<strong>定义：</strong>其中"),
            ("**a:**b", "**a:**b", "**a:**b"),
            ("a**b**c", "a<strong>b</strong>c", "a<strong>b</strong>c"),
            // Nested emphasis
            ("**外*内：*外**其中", "<strong>外*内：*外</strong>其中", "<strong>外</strong><strong><em>内：</em></strong><strong>外</strong>其中"),
            ("**外*内：*外：**其中", "**外*内：*外：**其中", "<strong>外</strong><strong><em>内：</em></strong><strong>外：</strong>其中"),
            ("中***粗斜：***文", "中***粗斜：***文", "中<strong><em>粗斜：</em></strong>文"),
            // Underscore stays strict CommonMark in both modes
            ("__定义：__其中", "__定义：__其中", "__定义：__其中"),
            ("中_斜_文", "中_斜_文", "中_斜_文"),
            ("_斜体_。", "<em>斜体</em>。", "<em>斜体</em>。"),
            // Code spans and escaped asterisks stay untouched
            ("`**定义：**其中`", "<code>**定义：**其中</code>", "<code>**定义：**其中</code>"),
            ("`a**（注）**b`", "<code>a**（注）**b</code>", "<code>a**（注）**b</code>"),
            (r"\*斜体\*", "*斜体*", "*斜体*"),
            (r"\*\*定义：\*\*其中", "**定义：**其中", "**定义：**其中"),
            (r"**定义：\*其中**", "<strong>定义：*其中</strong>", "<strong>定义：*其中</strong>"),
            // Japanese and Korean
            ("**定義：**ここ", "**定義：**ここ", "<strong>定義：</strong>ここ"),
            ("**정의:**여기", "**정의:**여기", "<strong>정의:</strong>여기"),
        ];

        for &(src, expect_off, expect_on) in cases {
            assert_eq!(para_marks(src, false), expect_off, "OFF mismatch for {src:?}");
            assert_eq!(para_marks(src, true), expect_on, "ON mismatch for {src:?}");
            for cjk in [false, true] {
                with_cjk_emphasis(cjk, || {
                    assert!(round_trips(src), "round_trips failed (cjk={cjk}) for {src:?}");
                });
            }
        }
    }

    #[test]
    fn cjk_emphasis_in_headings_quotes_links_and_roundtrips() {
        let doc_src = "# **定义：**标题\n\n> *引文：*其中\n\n[链接：**标签：**这里](https://example.com)\n\n| 列 |\n| --- |\n| **定义：**其中 |\n\n```md\n**定义：**foo\n```\n";
        for cjk in [false, true] {
            with_cjk_emphasis(cjk, || {
                assert!(round_trips(doc_src), "doc round_trips failed (cjk={cjk})");
                let blocks = parse_blocks(doc_src);
                match &blocks[0] {
                    Block::Heading { content, .. } => {
                        let rendered = render_marks(content);
                        if cjk {
                            assert_eq!(rendered, "<strong>定义：</strong>标题");
                        } else {
                            assert_eq!(rendered, "**定义：**标题");
                        }
                    }
                    other => panic!("expected heading, got {other:?}"),
                }
                match &blocks[1] {
                    Block::Quote(children) => match &children[0] {
                        Block::Paragraph(inl) => {
                            let rendered = render_marks(inl);
                            if cjk {
                                assert_eq!(rendered, "<em>引文：</em>其中");
                            } else {
                                assert_eq!(rendered, "*引文：*其中");
                            }
                        }
                        other => panic!("expected paragraph in quote, got {other:?}"),
                    },
                    other => panic!("expected quote, got {other:?}"),
                }
                match &blocks[4] {
                    Block::Raw { source, kind: RawKind::Code, .. } => {
                        assert_eq!(source, "```md\n**定义：**foo\n```");
                    }
                    other => panic!("expected raw code block, got {other:?}"),
                }
            });
        }
    }

    #[test]
    fn tex_math_delimiters_and_mid_paragraph_display_math() {
        let src = concat!(
            "## Heading \\(x^2\\) and $$y^2$$\n\n",
            "Area \\(x^2\\), then $$y^2$$, plus 2\\(z_1\\)2 and \\( a | b \\).\n\n",
            "\\[x^2\\]\n\n",
            "Before\n\\[\na+b\n\\]\nAfter\n\n",
            "\\begin{align*}\na &= b\n\\end{align*}\n\n",
            "- \\(item\\)\n- \\[blk\\]\n\n",
            "> Quote \\(q\\) and $$r$$\n>\n> \\[dq\\]\n",
        );
        let doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        assert!(doc.editable());
        match &doc.blocks[0].block {
            Block::Heading { content, .. } => {
                assert!(matches!(
                    content.as_slice(),
                    [
                        Inline::Text { .. },
                        Inline::Math { tex: t1, delim: MathDelim::Paren },
                        Inline::Text { .. },
                        Inline::Math { tex: t2, delim: MathDelim::DoubleDollar },
                    ] if t1 == "x^2" && t2 == "y^2"
                ));
            }
            other => panic!("expected heading, got {other:?}"),
        }
        match &doc.blocks[1].block {
            Block::Paragraph(inl) => {
                let maths: Vec<_> = inl
                    .iter()
                    .filter_map(|i| match i {
                        Inline::Math { tex, delim } => Some((tex.as_str(), *delim)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    maths,
                    vec![
                        ("x^2", MathDelim::Paren),
                        ("y^2", MathDelim::DoubleDollar),
                        ("z_1", MathDelim::Paren),
                        (" a | b ", MathDelim::Paren),
                    ]
                );
            }
            other => panic!("expected paragraph, got {other:?}"),
        }
        assert!(matches!(&doc.blocks[2].block, Block::MathDisplay { tex } if tex == "x^2"));
        assert!(matches!(&doc.blocks[3].block, Block::Paragraph(_)));
        assert!(matches!(&doc.blocks[4].block, Block::MathDisplay { tex } if tex == "a+b"));
        assert!(matches!(&doc.blocks[5].block, Block::Paragraph(_)));
        assert!(matches!(
            &doc.blocks[6].block,
            Block::MathDisplay { tex } if tex == "\\begin{align*}\na &= b\n\\end{align*}"
        ));
    }

    #[test]
    fn reference_links_and_images_resolve_document_wide_and_preserve_syntax() {
        let src = concat!(
            "[Area][a], [Col][], [Short], and ![Plot][p].\n\n",
            "| [Cell][a] |\n| --- |\n| ![Img][p] |\n\n",
            "[a]: area.md \"Area Note\"\n",
            "[col]: col.md\n",
            "[short]: short.md\n",
            "[p]: plot.png \"Diagram\"\n",
        );
        let mut doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        assert!(doc.editable());

        let Block::Paragraph(inl) = &doc.blocks[0].block else { panic!() };
        assert!(matches!(&inl[0], Inline::Link { ref_label: Some(LinkRef::Full(id)), .. } if id == "a"));
        assert!(matches!(&inl[2], Inline::Link { ref_label: Some(LinkRef::Collapsed(id)), .. } if id == "Col"));
        assert!(matches!(&inl[4], Inline::Link { ref_label: Some(LinkRef::Shortcut(id)), .. } if id == "Short"));
        assert!(matches!(&inl[6], Inline::Raw { source } if source == "![Plot][p]"));

        let f0 = doc.flat(&crate::edit::TextPath::top(0)).unwrap();
        let ranges0 = f0.link_ranges();
        assert_eq!(ranges0.len(), 3);
        assert_eq!(ranges0[0].1.dest, "area.md");
        assert_eq!(ranges0[0].1.title, "Area Note");
        assert_eq!(ranges0[1].1.dest, "col.md");
        assert_eq!(ranges0[2].1.dest, "short.md");
        let img_spec = with_ref_defs_arc(doc.ref_defs_arc(), || {
            crate::images::parse_inline_image("![Plot][p]").unwrap()
        });
        assert_eq!(&*img_spec.src, "plot.png");
        assert_eq!(img_spec.title.as_deref(), Some("Diagram"));

        // Table cell reference resolution (editable grid).
        let cell_p = crate::edit::TextPath { block: 1, steps: Vec::new(), cell: Some((0, 0)) };
        let cell_flat = doc.flat(&cell_p).unwrap();
        assert_eq!(cell_flat.text, "Cell");
        assert_eq!(cell_flat.link_at_byte(0).map(|l| l.dest.as_str()), Some("area.md"));

        // Editing adjacent text preserves `[Area][a]` syntax.
        let p0 = crate::edit::TextPath::top(0);
        let end = doc.flat(&p0).unwrap().text.len();
        doc.insert_text(&crate::edit::Caret { path: p0, at: end }, "!");
        let saved = doc.save();
        assert!(saved.contains("[Area][a]"), "saved: {saved}");
        assert!(saved.contains("![Plot][p].!"), "saved: {saved}");

        // FootnoteIndex marks the link reference definition block as hidden in Read, editable in Edit.
        let fn_idx = crate::footnotes::FootnoteIndex::build(&doc);
        assert!(fn_idx.is_def_block(2));
        assert!(fn_idx.is_empty());
        assert!(doc.is_footnote_def(&crate::edit::TextPath::top(2)));
    }

    #[test]
    fn dollar_formula_on_own_lines_interrupts_paragraphs_in_items_and_at_top() {
        let src = concat!(
            "- <a id=\"ref-subgrad\"></a>**Def.** $a$ iff\n",
            "  $$\n  \\psi(z)\\geq 0.\n  $$\n",
            "  The book; see [the rule](#ref-opt).\n",
            "- Plain item, then a formula:\n  $$\n  f(v)\\leq 1.\n  $$\n\n",
            "Text directly followed by a formula\n$$\na^2+b^2=c^2\n$$\nand more text.\n\n",
            "> Quoted\n> $$\n> q\n> $$\n\n",
            "Inline $$y$$ stays inline, as does\n$$z$$ and text.\n",
        );
        let mut doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        assert!(doc.editable());
        let Block::List { items, tight, .. } = &doc.blocks[0].block else { panic!("{:?}", doc.blocks[0].block) };
        assert!(*tight);
        assert!(matches!(
            items[0].blocks.as_slice(),
            [Block::Paragraph(_), Block::MathDisplay { tex }, Block::Paragraph(_)] if tex == "\\psi(z)\\geq 0."
        ));
        assert!(matches!(
            items[1].blocks.as_slice(),
            [Block::Paragraph(_), Block::MathDisplay { tex }] if tex == "f(v)\\leq 1."
        ));
        // Top level: three blocks, each its own slot, so the note stays editable.
        assert!(matches!(&doc.blocks[1].block, Block::Paragraph(_)));
        assert!(matches!(&doc.blocks[2].block, Block::MathDisplay { tex } if tex == "a^2+b^2=c^2"));
        assert!(matches!(&doc.blocks[3].block, Block::Paragraph(_)));
        let Block::Quote(children) = &doc.blocks[4].block else { panic!("{:?}", doc.blocks[4].block) };
        assert!(matches!(children.as_slice(), [Block::Paragraph(_), Block::MathDisplay { tex }] if tex == "q"));
        // Not on a line of its own: still an inline formula.
        assert!(matches!(&doc.blocks[5].block, Block::Paragraph(_)));
        // Editing the formula in the item changes only its line.
        let p = crate::edit::TextPath { block: 0, steps: vec![crate::edit::Step::List(0, 1)], cell: None };
        assert!(doc.set_math_display_tex(&p, "\\psi(z)\\geq 1."));
        assert_eq!(doc.save(), src.replace("\\geq 0.", "\\geq 1."));
    }

    #[test]
    fn a_rule_in_a_list_item_is_a_block_of_its_own() {
        use crate::edit::{Caret, Step, TextPath};
        for (src, steps, count, want) in [
            ("- a\n  ***\n  b\n- c\n", vec![Step::List(0, 0)], 3, "- a!\n  ***\n  b\n- c\n"),
            ("- a\n  ***\n  b\n- c\n", vec![Step::List(0, 2)], 3, "- a\n  ***\n  b!\n- c\n"),
            ("- a\n\n  ---\n\n  b\n", vec![Step::List(0, 2)], 3, "- a\n\n  ---\n\n  b!\n"),
            ("1. ***\n   a\n2. c\n", vec![Step::List(0, 1)], 2, "1. ***\n   a!\n2. c\n"),
            ("> - a\n>   ***\n>   b\n", vec![Step::Quote(0), Step::List(0, 2)], 3, "> - a\n>   ***\n>   b!\n"),
        ] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                let path = TextPath { block: 0, steps: steps.clone(), cell: None };
                let list = TextPath { block: 0, steps: steps[..steps.len() - 1].to_vec(), cell: None };
                let Some(Block::List { items, .. }) = doc.node(&list) else { panic!("{src:?}") };
                assert_eq!(items[0].blocks.len(), count, "{src:?}");
                assert!(matches!(&items[0].blocks[count - 2], Block::Raw { source, kind: RawKind::Rule, .. } if source.len() == 3));
                doc.insert_text(&Caret { path, at: 1 }, "!");
                assert_eq!(doc.save(), want.replace('\n', eol));
            }
        }
    }

    #[test]
    fn dollar_formula_right_after_a_list_marker_is_a_block() {
        let src = "- $$x^2$$\n- $$\n  y\n  $$\n  then text\n- $$z$$ and more\n";
        let mut doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        let Block::List { items, tight: true, .. } = &doc.blocks[0].block else { panic!("{:?}", doc.blocks[0].block) };
        assert!(matches!(items[0].blocks.as_slice(), [Block::MathDisplay { tex }] if tex == "x^2"));
        assert!(matches!(
            items[1].blocks.as_slice(),
            [Block::MathDisplay { tex }, Block::Paragraph(_)] if tex == "y"
        ));
        // Text after it on the same line: an inline formula, as before.
        assert!(matches!(items[2].blocks.as_slice(), [Block::Paragraph(_)]));
        let p = crate::edit::TextPath { block: 0, steps: vec![crate::edit::Step::List(0, 0)], cell: None };
        assert!(doc.set_math_display_tex(&p, "x^3"));
        assert_eq!(doc.save(), src.replace("x^2", "x^3"));
    }

    #[test]
    fn bracket_formula_in_tight_list_preserves_authored_delimiters() {
        let src = "- \\[x^2\\]\n- second\n";
        let mut doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        let p0 = crate::edit::TextPath {
            block: 0,
            steps: vec![crate::edit::Step::List(0, 0)],
            cell: None,
        };
        let f0 = doc.flat(&p0).unwrap();
        assert!(matches!(
            f0.atoms.first(),
            Some(Inline::Math { tex, delim: MathDelim::Bracket }) if tex == "x^2"
        ));

        let opened = doc.open_formula(&p0, 0).unwrap();
        assert_eq!(doc.flat(&p0).unwrap().text, "\\[x^2\\]");
        doc.insert_text(&crate::edit::Caret { path: p0.clone(), at: opened.end - 2 }, "+1");
        doc.close_formulas(&p0, None);
        assert_eq!(doc.save(), "- \\[x^2+1\\]\n- second\n");
    }

    #[test]
    fn undefined_reference_links_stay_literal_on_open_edit_and_export() {
        let export_html = |md: &str| {
            crate::export::export_html_document(
                md,
                &crate::export::ExportOptions { toc: false, ..Default::default() },
                &mut crate::export::PlainFormulaRenderer,
                &crate::export::NoopHighlighter,
            )
            .unwrap()
            .html
        };

        // Test A: opening notes with undefined `[Ref][r]` (no `[r]: ...` definition).
        let bare = "[Ref][r], [*Em*][r], [Col][], [Short]\n\n# [Ref][r]\n\n> [Ref][r]\n\n| [Ref][r] |\n| --- |\n| x |\n";
        let doc_bare = crate::Document::open(bare);
        assert_eq!(doc_bare.save(), bare);
        let f0 = doc_bare.flat(&crate::edit::TextPath::top(0)).unwrap();
        assert_eq!(f0.text, "[Ref][r], [Em][r], [Col][], [Short]");
        assert!(f0.link_ranges().is_empty());
        let f1 = doc_bare.flat(&crate::edit::TextPath::top(1)).unwrap();
        assert_eq!(f1.text, "[Ref][r]");
        assert!(f1.link_ranges().is_empty());
        let q_flat = doc_bare
            .flat(&crate::edit::TextPath { block: 2, steps: vec![crate::edit::Step::Quote(0)], cell: None })
            .unwrap();
        assert_eq!(q_flat.text, "[Ref][r]");
        assert!(q_flat.link_ranges().is_empty());
        let cell_flat = doc_bare
            .flat(&crate::edit::TextPath { block: 3, steps: Vec::new(), cell: Some((0, 0)) })
            .unwrap();
        assert_eq!(cell_flat.text, "[Ref][r]");
        assert!(cell_flat.link_ranges().is_empty());
        let html_bare = export_html(bare);
        assert!(html_bare.contains("[Ref][r], [<em>Em</em>][r], [Col][], [Short]") || html_bare.contains("[Ref][r], "));
        assert!(!html_bare.contains("<a "));

        // Mixed: `[Ok][a]` resolves when `[a]` exists, while `[Ref][r]` stays literal.
        let mixed = "[Ref][r] and [Ok][a]\n\n[a]: a.md\n";
        let doc_mixed = crate::Document::open(mixed);
        let fm = doc_mixed.flat(&crate::edit::TextPath::top(0)).unwrap();
        assert_eq!(fm.text, "[Ref][r] and Ok");
        assert_eq!(fm.link_ranges().len(), 1);
        assert_eq!(fm.link_ranges()[0].1.dest, "a.md");
        let html_mixed = export_html(mixed);
        assert!(html_mixed.contains("[Ref][r] and <a href=\"a.md\""));

        // Test B: deleting `[r]: target.md` in Edit mode must revert `[Ref][r]` to literal text.
        let src = "[Ref][r]\n\n[r]: target.md\n";
        let mut doc = crate::Document::open(src);
        let p0 = crate::edit::TextPath::top(0);
        assert_eq!(doc.flat(&p0).unwrap().text, "Ref");
        assert_eq!(doc.flat(&p0).unwrap().link_ranges()[0].1.dest, "target.md");

        let p1 = crate::edit::TextPath::top(1);
        doc.set_open_raw_block(Some(p1.clone()));
        let raw_len = doc.flat(&p1).unwrap().text.len();
        doc.delete_range(&p1, 0, raw_len);
        doc.set_open_raw_block(None);
        doc.reclassify_raw_block(&p1);

        let after_flat = doc.flat(&p0).unwrap();
        assert_eq!(after_flat.text, "[Ref][r]");
        assert!(after_flat.link_ranges().is_empty());
        let saved = doc.save();
        assert!(saved.contains("[Ref][r]"), "saved: {saved}");
        let html_after = export_html(&saved);
        assert!(html_after.contains("[Ref][r]"), "html: {html_after}");
        assert!(!html_after.contains("<a "), "html: {html_after}");
    }

    #[test]
    fn loose_task_list_items_keep_checkboxes_and_round_trip() {
        let src = "- [ ] a\n\n- [x] b\n";
        let doc = crate::Document::open(src);
        assert_eq!(doc.save(), src);
        let Block::List { items, tight, .. } = &doc.blocks[0].block else {
            panic!("expected list, got {:?}", doc.blocks[0].block);
        };
        assert!(!tight);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].task, Some(false));
        assert_eq!(items[1].task, Some(true));
        assert_eq!(doc.flat(&crate::edit::TextPath { block: 0, steps: vec![crate::edit::Step::List(0, 0)], cell: None }).unwrap().text, "a");
        assert_eq!(doc.flat(&crate::edit::TextPath { block: 0, steps: vec![crate::edit::Step::List(1, 0)], cell: None }).unwrap().text, "b");
    }

    #[test]
    fn fenced_code_in_list_strips_continuation_indent_and_round_trips() {
        let code_at_path = |doc: &crate::Document, steps: Vec<crate::edit::Step>| -> String {
            let p = crate::edit::TextPath { block: 0, steps, cell: None };
            let Block::Raw { source, kind: RawKind::Code, .. } = doc.node(&p).unwrap() else {
                panic!("expected raw code block at {p:?}");
            };
            source.clone()
        };

        // Spec primary example: 2-space list item containing a fenced code block.
        let src = "- item\n  ```rust\n  let a = 1;\n  ```\n";
        for text in [src.to_string(), src.replace('\n', "\r\n")] {
            let doc = crate::Document::open(&text);
            assert!(doc.editable());
            assert_eq!(doc.save(), text);
            let steps = vec![crate::edit::Step::List(0, 1)];
            let nl = if text.contains('\r') { "\r\n" } else { "\n" };
            assert_eq!(code_at_path(&doc, steps.clone()), "```rust\nlet a = 1;\n```".replace('\n', nl));
            let p = crate::edit::TextPath { block: 0, steps, cell: None };
            assert_eq!(doc.code_at(&p).unwrap().text, "let a = 1;");
        }

        // Nested 2-level lists (including closing fences indented 4+ spaces) and
        // a 2-space fence-indented block inside a 2-space list item.
        let nested_cases = [
            (
                "- outer\n  - inner\n    ```rust\n    let a = 1;\n    ```\n",
                vec![crate::edit::Step::List(0, 1), crate::edit::Step::List(0, 1)],
                "```rust\nlet a = 1;\n```",
            ),
            (
                "1. outer\n   - inner\n     ```rust\n     let a = 1;\n     ```\n",
                vec![crate::edit::Step::List(0, 1), crate::edit::Step::List(0, 1)],
                "```rust\nlet a = 1;\n```",
            ),
            (
                "- - inner\n    ```rust\n    let a = 1;\n    ```\n",
                vec![crate::edit::Step::List(0, 0), crate::edit::Step::List(0, 1)],
                "```rust\nlet a = 1;\n```",
            ),
            (
                "- item\n\n    ```rust\n    let a = 1;\n    ```\n",
                vec![crate::edit::Step::List(0, 1)],
                "  ```rust\n  let a = 1;\n  ```",
            ),
        ];
        for (case, steps, expected_source) in nested_cases {
            for text in [case.to_string(), case.replace('\n', "\r\n")] {
                let doc = crate::Document::open(&text);
                assert!(doc.editable(), "not editable: {text:?}");
                assert_eq!(doc.save(), text);
                let nl = if text.contains('\r') { "\r\n" } else { "\n" };
                assert_eq!(code_at_path(&doc, steps.clone()), expected_source.replace('\n', nl));
                let cb = crate::codeblock::parse(expected_source).unwrap();
                assert_eq!(cb.markup, "```");
                assert_eq!(cb.params, "rust");
                assert_eq!(cb.text, "let a = 1;");
            }
        }
    }

    #[test]
    fn indented_tabs_quotes_blank_and_short_lines_in_list_code() {
        let assert_code = |src: &str, steps: Vec<crate::edit::Step>, expected_src: &str, expected_text: &str| {
            for text in [src.to_string(), src.replace('\n', "\r\n")] {
                let doc = crate::Document::open(&text);
                assert!(doc.editable(), "not editable: {text:?}");
                assert_eq!(doc.save(), text);
                let p = crate::edit::TextPath { block: 0, steps: steps.clone(), cell: None };
                let Block::Raw { source, kind: RawKind::Code, .. } = doc.node(&p).unwrap() else {
                    panic!("expected code at {p:?} in {text:?}");
                };
                // Quoted blocks are read with LF breaks whatever the file uses.
                let nl = if text.contains('\r') && !text.contains('>') { "\r\n" } else { "\n" };
                assert_eq!(*source, expected_src.replace('\n', nl), "source mismatch for {text:?}");
                assert_eq!(doc.code_at(&p).unwrap().text, expected_text, "text mismatch for {text:?}");
            }
        };

        // Indented code inside list items (after a paragraph and directly on marker line).
        assert_code(
            "- item\n\n      let a = 1;\n      let b = 2;\n",
            vec![crate::edit::Step::List(0, 1)],
            "    let a = 1;\n    let b = 2;",
            "let a = 1;\nlet b = 2;",
        );
        assert_code(
            "-     let a = 1;\n      let b = 2;\n",
            vec![crate::edit::Step::List(0, 0)],
            "    let a = 1;\n    let b = 2;",
            "let a = 1;\nlet b = 2;",
        );

        // Tabs as list marker gap and crossing a 2-column continuation indent.
        assert_code(
            "-\t```rust\n\tlet a = 1;\n\t```\n",
            vec![crate::edit::Step::List(0, 0)],
            "```rust\nlet a = 1;\n```",
            "let a = 1;",
        );
        assert_code(
            "- item\n  ```rust\n\tlet a = 1;\n  ```\n",
            vec![crate::edit::Step::List(0, 1)],
            "```rust\n  let a = 1;\n```",
            "  let a = 1;",
        );

        // List inside quote and quote inside list.
        assert_code(
            "> - item\n>   ```rust\n>   let a = 1;\n>   ```\n",
            vec![crate::edit::Step::Quote(0), crate::edit::Step::List(0, 1)],
            "```rust\nlet a = 1;\n```",
            "let a = 1;",
        );
        assert_code(
            "- item\n\n  > ```rust\n  > let a = 1;\n  > ```\n",
            vec![crate::edit::Step::List(0, 1), crate::edit::Step::Quote(0)],
            "```rust\nlet a = 1;\n```",
            "let a = 1;",
        );

        // Internal blank lines with 0, 1, 2, 4 spaces.
        assert_code(
            "- item\n\n  ```rust\n  let a = 1;\n\n \n  \n    \n  let b = 2;\n  ```\n",
            vec![crate::edit::Step::List(0, 1)],
            "```rust\nlet a = 1;\n\n\n\n  \nlet b = 2;\n```",
            "let a = 1;\n\n\n\n  \nlet b = 2;",
        );

        // Short/lazy line inside a 4-space fence in a 2-space list, plus a line
        // indented less than the list continuation indent (closes the item).
        assert_code(
            "- item\n\n    ```rust\n    let a = 1;\n  short\n    ```\n",
            vec![crate::edit::Step::List(0, 1)],
            "  ```rust\n  let a = 1;\nshort\n  ```",
            "let a = 1;\nshort",
        );
        let lazy_break = "- item\n\n  ```rust\n  let a = 1;\n short\n  ```\n";
        for text in [lazy_break.to_string(), lazy_break.replace('\n', "\r\n")] {
            let doc = crate::Document::open(&text);
            assert_eq!(doc.save(), text);
        }
    }

    #[test]
    fn under_indented_block_after_list_fence_round_trips() {
        for src in [
            "- item\n\n  ```rust\n  let a = 1;\n  \n short\n  ```\n",
            "123. item\n\n     ```rust\n     let a = 1;\n    code\n",
            "123. item\n\n     ```rust\n     let a = 1;\n\tcode\n",
            "- item\n\n  # heading\n short\n",
            // Deeper nesting: list inside list (exit inner only; exit both).
            "- outer\n  - inner\n    ```rust\n    let a = 1;\n  middle\n",
            "- outer\n  - inner\n    ```rust\n    let a = 1;\n outside\n",
            // Deeper nesting: fence inside blockquote inside list.
            "- item\n\n  > ```rust\n  > let a = 1;\n short\n",
            "- item\n\n  > ```rust\n  > let a = 1;\n  short\n",
            "- item\n\n  > ```rust\n  > let a = 1;\n > quote\n",
            // Indents of 2, 3, 5, 6, 7 spaces (4 spaces is covered above).
            "1. item\n\n   ```rust\n   let a = 1;\n  short\n",
            "10. item\n\n    ```rust\n    let a = 1;\n   short\n",
            "1234. item\n\n      ```rust\n      let a = 1;\n     code\n",
            "12345. item\n\n       ```rust\n       let a = 1;\n      code\n",
            "123456. item\n\n        ```rust\n        let a = 1;\n       code\n",
            // Tabs mixed with spaces (including a tab on the list marker line).
            "123. item\n\n     ```rust\n     let a = 1;\n \tcode\n",
            "1234. item\n\n      ```rust\n      let a = 1;\n\t code\n",
            "123456. item\n\n        ```rust\n        let a = 1;\n  \t   code\n",
            "-\titem\n\n    ```rust\n    let a = 1;\n   short\n",
            // Under-indented line that is itself a list marker (same, different, or 4-space code).
            "- item\n\n  ```rust\n  let a = 1;\n - next\n",
            "- item\n\n  ```rust\n  let a = 1;\n * next\n",
            "123. item\n\n     ```rust\n     let a = 1;\n   - next\n",
            "123. item\n\n     ```rust\n     let a = 1;\n    - next\n",
            // Fences opened with ~~~ and with four backticks, plus an under-indented fence line.
            "- item\n\n  ~~~rust\n  let a = 1;\n short\n",
            "- item\n\n  ````rust\n  ```\n  let a = 1;\n short\n",
            "- item\n\n  ```rust\n  let a = 1;\n ```\n",
            // Missing final newline.
            "- item\n\n  ```rust\n  let a = 1;\n short",
            "123. item\n\n     ```rust\n     let a = 1;\n    code",
            // Line with only spaces at EOF (unclosed fence, closed fence, and after under-indented line).
            "- item\n\n  ```rust\n  let a = 1;\n   ",
            "- item\n\n  ```rust\n  let a = 1;\n \n",
            "- item\n\n  ```rust\n  let a = 1;\n  ```\n   ",
            "- item\n\n  ```rust\n  let a = 1;\n short\n   ",
            // Other mid-line container exits: top-level blockquote, footnote definition, link ref def.
            "> ```rust\n> let a = 1;\n short\n",
            "[^a]: item\n\n    ```rust\n    let a = 1;\n  short\n",
            "- item\n\n  ```rust\n  let a = 1;\n [a]: https://example.com\n",
        ] {
            for text in [src.to_string(), src.replace('\n', "\r\n")] {
                let doc = crate::Document::open(&text);
                assert!(doc.editable(), "not editable: {text:?}");
                assert_eq!(doc.save(), text);
            }
        }
    }

    #[test]
    fn loose_empty_lists_read_as_loose_and_tight_empty_lists_stay_tight() {
        for eol in ["\n", "\r\n"] {
            for src in ["-\n\n-\n", "- \n\n- \n", "1.\n\n2.\n", "-\n  \n-\n-\n"] {
                let text = src.replace('\n', eol);
                let blocks = parse_blocks(&text);
                let [Block::List { tight, .. }] = blocks.as_slice() else { panic!("{text:?} -> {blocks:?}") };
                assert!(!*tight, "expected loose for {text:?}");
            }
            let quoted = "> -\n>\n> -\n".replace('\n', eol);
            let blocks = parse_blocks(&quoted);
            let [Block::Quote(children)] = blocks.as_slice() else { panic!("{quoted:?} -> {blocks:?}") };
            let [Block::List { tight, .. }] = children.as_slice() else { panic!("{quoted:?} -> {blocks:?}") };
            assert!(!*tight, "expected loose for {quoted:?}");

            for src in ["-\n-\n", "- \n- \n", "-\n\n", "- [r]:\n  /url\n-\n"] {
                let text = src.replace('\n', eol);
                let blocks = parse_blocks(&text);
                let [Block::List { tight, .. }] = blocks.as_slice() else { panic!("{text:?} -> {blocks:?}") };
                assert!(*tight, "expected tight for {text:?}");
            }

            let src = "- \n\n- \n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let path = crate::edit::TextPath { block: 0, steps: vec![crate::edit::Step::List(1, 0)], cell: None };
            doc.insert_text(&crate::edit::Caret { path: path.clone(), at: 0 }, "ab");
            doc.enter(&crate::edit::Caret { path, at: 1 });
            assert_eq!(doc.save(), "- \n\n- a\n\n- b\n".replace('\n', eol));
        }
    }

    #[test]
    fn display_formulas_in_one_quote_scale_linearly() {
        for eol in ["\n", "\r\n"] {
            let chunk = format!("> $$x$${eol}>{eol}");
            let mut counts = Vec::new();
            for n in [500usize, 2000usize] {
                let src = chunk.repeat(n);
                reset_display_range_visits();
                let doc = crate::Document::open(&src);
                let visits = display_range_visits();
                let saved = doc.save();
                assert_eq!(saved, src);
                let [Block::Quote(children)] = std::slice::from_ref(&doc.blocks[0].block) else {
                    panic!("expected quote for n={n}");
                };
                assert_eq!(children.len(), n, "n={n}");
                assert!(
                    children.iter().all(|b| matches!(b, Block::MathDisplay { tex } if tex == "x")),
                    "unexpected child for n={n}"
                );
                let reopened = crate::Document::open(&saved);
                assert_eq!(reopened.blocks[0].block, doc.blocks[0].block);
                counts.push(visits);
            }
            assert!(counts[0] > 0, "counter must record display-range visits");
            assert!(
                counts[1] <= 4 * 2000 && counts[1] * 10 <= counts[0] * 45,
                "expected linear scaling, got visits(500)={}, visits(2000)={}",
                counts[0],
                counts[1]
            );
        }
    }
}
