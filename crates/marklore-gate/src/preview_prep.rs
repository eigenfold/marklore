//! Off-thread and cached preparation helpers for `linkpreview.rs`:
//! file-stamp (`(mtime, len)`) validation, cached anchor lookup, live open-tab
//! `Document` reuse, and partial-window cold first-frame parsing.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use gpui::{ListOffset, Pixels, px};
use marklore_core::backlinks::{block_for_line_col, line_col_place, parse_line_col_anchor};
use marklore_core::edit::{ATOM, Flat, Step, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::preview_scan::{self, LineStarts, PreviewSlice, ScanResult};
use marklore_core::{Block, Document};

use crate::editor::Editor;
use crate::find::find_in_str;
use crate::sections::{self, Place};
use crate::shell_style::space;

use super::PeekLocation;
use super::render::path_matches_hit;

pub(super) const PREVIEW_HINT_COL_W: f32 = 512.0;

pub(super) type FileStamp = (Option<SystemTime>, u64);

/// The footnotes of the note open in `ed`, as it is there now. A tab in the
/// background that was read again from disk has not drawn since, and drawing is
/// what brings its index up to date.
pub(crate) fn footnotes_now(ed: &Editor) -> Arc<FootnoteIndex> {
    if ed.footnotes_rev == ed.doc_rev() {
        Arc::clone(&ed.footnotes)
    } else {
        Arc::new(FootnoteIndex::build(&ed.doc))
    }
}

pub(crate) struct LivePreviewDoc {
    pub doc: Document,
    /// The editor's own, and the text size they are for, while they are up to date.
    pub places: Option<(f32, Vec<Place>)>,
    pub footnotes: Arc<FootnoteIndex>,
    pub doc_rev: u64,
    pub draft: bool,
    pub source: Option<String>,
}

impl LivePreviewDoc {
    /// The note open in `ed`, as it is there now.
    pub(crate) fn of(ed: &Editor, need_source: bool) -> Self {
        Self {
            doc: ed.doc.clone(),
            places: ed.places_now(),
            footnotes: footnotes_now(ed),
            doc_rev: ed.doc_rev(),
            draft: ed.is_dirty(),
            source: need_source.then(|| ed.doc.save()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeekHitHighlight {
    Terms(Vec<String>),
    Backlink {
        link_text: Option<String>,
        link_ordinal: Option<usize>,
        /// The table cell the numbered link is in.
        cell: Option<(usize, usize)>,
    },
}

/// Words or a link found: the text they are in, with its cell in a table, and
/// their place there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeekHit {
    pub path: TextPath,
    pub range: Range<usize>,
}

/// All that is marked in the card's texts, by the text: words, links, or the
/// whole of one text.
pub(super) type Hits = HashMap<TextPath, Vec<Range<usize>>>;

#[derive(Clone)]
pub(super) struct ResolvedLoc {
    pub path: Option<TextPath>,
    pub hit_highlight: Option<Arc<PeekHitHighlight>>,
    /// Of the hits, the one the card is opened for.
    pub hit: Option<PeekHit>,
    pub status: String,
}

#[derive(Clone)]
pub(super) struct PreviewBundle {
    pub key: String,
    pub note_key: String,
    pub file_stamp: Option<FileStamp>,
    pub doc: Arc<Document>,
    pub places: Arc<Vec<Place>>,
    pub footnotes: Arc<FootnoteIndex>,
    pub sections: Arc<crate::sectionfold::Sections>,
    pub hints: Arc<Vec<Pixels>>,
    /// The text size `places` and `hints` are for.
    pub preview_px: f32,
    /// The line height `hints` are for.
    pub line_height: f32,
    /// The card inner width `hints` are for.
    pub col_w: f32,
    /// The card body viewport height `hints` are for.
    pub viewport_h: f32,
    /// The reading style `hints` are for.
    pub reading_style: crate::settings::ReadingStyle,
    pub anchor_cache: Arc<Mutex<HashMap<String, Option<TextPath>>>>,
    pub loc_cache: Arc<Mutex<HashMap<String, ResolvedLoc>>>,
    pub is_partial: bool,
}

pub(super) struct PreparedPreview {
    pub path: PathBuf,
    pub name: String,
    pub path_label: String,
    pub bundle: PreviewBundle,
    pub target_path: Option<TextPath>,
    pub target_block: Option<usize>,
    pub hit_highlight: Option<Arc<PeekHitHighlight>>,
    pub hit: Option<PeekHit>,
    pub hits: Hits,
    pub status: String,
    pub details_folds: HashMap<TextPath, bool>,
    pub hints: Vec<Pixels>,
    pub initial_offset: Option<ListOffset>,
    #[cfg(feature = "shot")]
    pub timing: PreviewTiming,
}

impl PreparedPreview {
    /// The size or line height may have changed while this was prepared: laid out for what it is shown at.
    #[cfg(test)]
    pub(super) fn at_size(self, preview_px: f32, line_height: f32) -> Self {
        let col_w = self.bundle.col_w;
        self.for_window(preview_px, line_height, col_w, 0.0, None, None)
    }

    /// Corrects background-prepared hints for the UI thread's live window state
    /// (diagram cache/failures, viewport height, actual card width, reading style,
    /// and opened/unwrapped code blocks).
    pub(super) fn for_window(
        mut self,
        preview_px: f32,
        line_height: f32,
        col_w: f32,
        viewport_h: f32,
        code_open: Option<&HashSet<TextPath>>,
        code_unwrapped: Option<&HashSet<TextPath>>,
    ) -> Self {
        let reading_style = crate::settings::with_current(|s| s.reading_style);
        let size_changed = self.bundle.preview_px != preview_px;
        let lh_changed = (self.bundle.line_height - line_height).abs() > 1e-4;
        let width_changed = (self.bundle.col_w - col_w).abs() > 0.5;
        let style_changed = self.bundle.reading_style != reading_style;
        if size_changed || style_changed {
            let blocks: Vec<&Block> = self.bundle.doc.blocks.iter().map(|e| &e.block).collect();
            self.bundle.places = Arc::new(sections::places(&blocks, preview_px));
            self.bundle.preview_px = preview_px;
            self.initial_offset = initial_target_offset(&self.bundle.places, self.target_path.as_ref());
        }
        let last_visible = preview_last_visible(
            &self.bundle.doc,
            &self.bundle.places,
            &self.bundle.footnotes,
            None,
            false,
        );
        if size_changed || lh_changed || width_changed || style_changed {
            self.hints = preview_height_hints_for_rows(
                &self.bundle.doc,
                &self.bundle.places,
                &self.bundle.footnotes,
                None,
                Some(&self.details_folds),
                code_open,
                code_unwrapped,
                preview_px,
                line_height,
                col_w,
                viewport_h,
                false,
                last_visible,
                0..self.bundle.doc.blocks.len(),
            );
            self.bundle.line_height = line_height;
            self.bundle.col_w = col_w;
            self.bundle.viewport_h = viewport_h;
            self.bundle.reading_style = reading_style;
        } else {
            let mut touched = Vec::new();
            for (ix, entry) in self.bundle.doc.blocks.iter().enumerate() {
                if sections::block_has_diagram(&entry.block) {
                    touched.push(ix);
                }
            }
            for p in self.details_folds.keys() {
                touched.push(p.block);
            }
            if let Some(s) = code_open {
                for p in s {
                    touched.push(p.block);
                }
            }
            if let Some(s) = code_unwrapped {
                for p in s {
                    touched.push(p.block);
                }
            }
            let len = self.hints.len().min(self.bundle.doc.blocks.len());
            touched.retain(|&ix| ix < len);
            touched.sort_unstable();
            touched.dedup();
            if !touched.is_empty() {
                let heights = preview_height_hints_for_rows(
                    &self.bundle.doc,
                    &self.bundle.places,
                    &self.bundle.footnotes,
                    None,
                    Some(&self.details_folds),
                    code_open,
                    code_unwrapped,
                    preview_px,
                    line_height,
                    col_w,
                    viewport_h,
                    false,
                    last_visible,
                    touched.iter().copied(),
                );
                for (ix, h) in touched.into_iter().zip(heights) {
                    self.hints[ix] = h;
                }
            }
            self.bundle.viewport_h = viewport_h;
        }
        self
    }
}

pub(super) struct DiskPrepResult {
    pub prepared: PreparedPreview,
    pub pending_upgrade: Option<(String, Option<FileStamp>)>,
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug, Default)]
pub(crate) struct PreviewTiming {
    pub read_ms: f64,
    pub parse_ms: f64,
    pub resolve_ms: f64,
    pub hints_ms: f64,
    pub ui_apply_ms: f64,
    pub cache_hit: bool,
    pub off_ui_thread: bool,
}

pub(super) fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

pub(crate) fn preview_path_label(path: &Path, library_root: Option<&Path>) -> String {
    if path.as_os_str().is_empty() {
        return marklore_core::i18n::t("未保存的笔记").to_string();
    }
    let shown = marklore_core::paths::strip_verbatim_prefix(&path.to_string_lossy());
    if let Some(root) = library_root {
        let norm_path = shown.replace('\\', "/");
        let norm_root = marklore_core::paths::strip_verbatim_prefix(&root.to_string_lossy())
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if !norm_root.is_empty()
            && let Some(rest) = norm_path.strip_prefix(&norm_root)
            && let Some(rel) = rest.strip_prefix('/')
            && !rel.is_empty()
        {
            return rel.to_string();
        }
    }
    shown
}

/// The header names the note by its file name (`link-preview.js`: `doc.name`),
/// or an index page by its heading, else its folder's name.
pub(super) fn preview_name_with_heading(path: &Path, heading: Option<&str>) -> String {
    marklore_core::library::index_page_name(path, heading)
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| marklore_core::i18n::t(crate::appshell::UNTITLED).to_string())
}

/// The name while the note's heading is not known.
pub(super) fn preview_name(path: &Path) -> String {
    preview_name_with_heading(path, None)
}

pub(super) fn advance_past_anchor_only_path(
    doc: &Document,
    places: &[Place],
    path: TextPath,
) -> TextPath {
    if path.steps.is_empty() {
        let ix = path.block;
        if !places.get(ix).is_some_and(|p| p.anchor) {
            return path;
        }
        let next_ix = (ix + 1..doc.blocks.len())
            .find(|&j| !places.get(j).is_some_and(|p| p.anchor))
            .unwrap_or(ix);
        return TextPath::top(next_ix);
    }
    if !doc
        .node(&path)
        .is_some_and(marklore_core::outline::is_anchor_only)
    {
        return path;
    }
    let mut probe = path.clone();
    loop {
        match probe.steps.last_mut() {
            Some(Step::Details(i) | Step::Quote(i) | Step::List(_, i) | Step::Column(_, i)) => *i += 1,
            None => break,
        }
        let Some(node) = doc.node(&probe) else {
            break;
        };
        if !marklore_core::outline::is_anchor_only(node) {
            return probe;
        }
    }
    path
}

pub(super) fn preview_cache_key(
    note_key: &str,
    text: &str,
    cjk_on: bool,
    preview_px: f32,
    reading_style: crate::settings::ReadingStyle,
) -> String {
    let hash = text
        .bytes()
        .fold(0u64, |a, b| a.wrapping_mul(131).wrapping_add(u64::from(b)));
    format!(
        "{}|{}|{}|{}|{}|{}",
        note_key,
        text.len(),
        hash,
        u8::from(cjk_on),
        (preview_px * 10.0).round() as u32,
        reading_style as u8
    )
}

pub(super) fn live_cache_key(
    note_key: &str,
    doc_rev: u64,
    cjk_on: bool,
    preview_px: f32,
    reading_style: crate::settings::ReadingStyle,
) -> String {
    format!(
        "live|{note_key}|{doc_rev}|{}|{}|{}",
        u8::from(cjk_on),
        (preview_px * 10.0).round() as u32,
        reading_style as u8
    )
}

pub(super) fn stamp_cache_key(
    note_key: &str,
    stamp: FileStamp,
    cjk_on: bool,
    preview_px: f32,
    reading_style: crate::settings::ReadingStyle,
) -> String {
    let mtime_ns = stamp
        .0
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());
    format!(
        "stamp|{note_key}|{mtime_ns}|{}|{}|{}|{}",
        stamp.1,
        u8::from(cjk_on),
        (preview_px * 10.0).round() as u32,
        reading_style as u8
    )
}

impl PreviewBundle {
    pub(super) fn matches_stamp(
        &self,
        stamp: Option<FileStamp>,
        cjk_on: bool,
        preview_px: f32,
        reading_style: crate::settings::ReadingStyle,
    ) -> bool {
        let Some(st) = stamp else {
            return false;
        };
        if self.is_partial || self.file_stamp != Some(st) {
            return false;
        }
        let expected_stamp = stamp_cache_key(&self.note_key, st, cjk_on, preview_px, reading_style);
        if self.key == expected_stamp {
            return true;
        }
        let tail = format!(
            "|{}|{}|{}",
            u8::from(cjk_on),
            (preview_px * 10.0).round() as u32,
            reading_style as u8
        );
        self.key.ends_with(&tail)
    }
}

pub(super) fn preview_last_visible(
    doc: &Document,
    places: &[Place],
    footnotes: &FootnoteIndex,
    folded: Option<(&crate::sectionfold::Sections, &HashSet<String>)>,
    is_footnote_preview: bool,
) -> Option<usize> {
    sections::last_visible_row(doc.blocks.len(), |ix| {
        let anchor = places.get(ix).is_some_and(|p| p.anchor);
        let is_folded = folded.is_some_and(|(sec, set)| sec.hidden(ix, set));
        let drawn_at_end = !is_footnote_preview && footnotes.is_def_block(ix);
        sections::undrawn_row_height(anchor, is_folded, drawn_at_end, false).is_some()
    })
}

pub(super) fn preview_height_hints_for_rows(
    doc: &Document,
    places: &[Place],
    footnotes: &FootnoteIndex,
    folded: Option<(&crate::sectionfold::Sections, &HashSet<String>)>,
    details_folds: Option<&HashMap<TextPath, bool>>,
    code_open: Option<&HashSet<TextPath>>,
    code_unwrapped: Option<&HashSet<TextPath>>,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    viewport_h: f32,
    is_footnote_preview: bool,
    last_visible: Option<usize>,
    rows: impl IntoIterator<Item = usize>,
) -> Vec<Pixels> {
    let est = sections::EstimateStyle::current(preview_px, line_height);
    let is_undrawn = |ix: usize, anchor: bool| {
        let is_folded = folded.is_some_and(|(sec, set)| sec.hidden(ix, set));
        let drawn_at_end = !is_footnote_preview && footnotes.is_def_block(ix);
        sections::undrawn_row_height(anchor, is_folded, drawn_at_end, false)
    };
    let code_look = |path: &TextPath, block: &marklore_core::codeblock::CodeBlock, _: Option<marklore_core::BlockId>| {
        crate::rawdraw::codetoolbar::CodeLook::for_preview(
            block,
            code_open.is_some_and(|s| s.contains(path)),
            !code_unwrapped.is_some_and(|s| s.contains(path)),
            preview_px,
            viewport_h,
            1.0,
        )
    };
    let folded_fn = |path: &TextPath, default_folded: bool| {
        details_folds.and_then(|f| f.get(path)).copied().unwrap_or(default_folded)
    };
    let view = sections::EstimateView {
        code_look: &code_look,
        details_folded: &folded_fn,
        hidden_footnotes: (!is_footnote_preview).then_some(footnotes),
    };
    sections::estimate_block_heights_by_index(
        |ix| &doc.blocks[ix].block,
        places,
        rows,
        &est,
        |_, indent| (col_w - indent).max(crate::shell_style::layout::NOTE_MIN_COL_W),
        space::S4,
        |ix| if Some(ix) == last_visible { space::S4 } else { 0.0 },
        is_undrawn,
        &view,
    )
}

pub(super) fn initial_target_offset(
    places: &[Place],
    target_path: Option<&TextPath>,
) -> Option<ListOffset> {
    let tp = target_path?;
    let item_ix = tp.block;
    let offset_in_item = if tp.steps.is_empty() {
        let top_pad = if item_ix == 0 {
            space::S4
        } else {
            places.get(item_ix).map_or(0.0, |pl| pl.space_above)
        };
        (top_pad - space::S4).max(0.0)
    } else {
        0.0
    };
    Some(ListOffset {
        item_ix,
        offset_in_item: px(offset_in_item),
    })
}

fn append_status(base: &mut String, extra: &str) {
    if base.is_empty() {
        base.push_str(extra);
    } else {
        base.push_str(" · ");
        base.push_str(extra);
    }
}

fn resolve_named_anchor(
    doc: &Document,
    places: &[Place],
    anchor: &str,
    anchor_cache: Option<&Mutex<HashMap<String, Option<TextPath>>>>,
) -> Option<TextPath> {
    if let Some(cache) = anchor_cache
        && let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(anchor)
    {
        return cached.clone();
    }
    let resolved = crate::links::find_anchor_path(doc, anchor)
        .map(|(path, _)| advance_past_anchor_only_path(doc, places, path));
    if let Some(cache) = anchor_cache
        && let Ok(mut guard) = cache.lock()
    {
        guard.insert(anchor.to_string(), resolved.clone());
    }
    resolved
}

#[cfg(test)]
pub(super) fn resolve_preview_target(
    doc: &Document,
    source: &str,
    places: &[Place],
    anchor: Option<&str>,
    draft: bool,
) -> (Option<TextPath>, String) {
    resolve_preview_target_inner(doc, Some(source), places, anchor, draft, None)
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

fn push_flat_matches(flat: &Flat, needle: &str, out: &mut Vec<Range<usize>>) {
    if needle.is_empty() {
        return;
    }
    let mut offset = 0usize;
    let atom_len = ATOM.len_utf8();
    for seg in flat.text.split(ATOM) {
        for r in find_in_str(seg, needle, false, usize::MAX) {
            out.push(offset + r.start..offset + r.end);
        }
        offset += seg.len() + atom_len;
    }
}

pub(crate) fn find_inline_hit_ranges(flat: &Flat, highlight: &PeekHitHighlight) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    match highlight {
        PeekHitHighlight::Terms(terms) => {
            for term in terms {
                push_flat_matches(flat, term, &mut out);
            }
        }
        PeekHitHighlight::Backlink { link_text, link_ordinal, .. } => {
            let links = flat.link_ranges();
            let lt = link_text.as_deref().filter(|s| !s.is_empty());
            if let Some(ord) = *link_ordinal
                && let Some((r, _)) = links.get(ord)
                && lt.is_none_or(|t| !find_in_str(flat.text.get(r.clone()).unwrap_or(""), t, false, 1).is_empty())
            {
                return vec![r.clone()];
            }
            if let Some(t) = lt {
                for (r, _) in &links {
                    if !find_in_str(flat.text.get(r.clone()).unwrap_or(""), t, false, 1).is_empty() {
                        out.push(r.clone());
                    }
                }
                if out.is_empty() {
                    push_flat_matches(flat, t, &mut out);
                }
            } else if let Some(ord) = *link_ordinal
                && let Some((r, _)) = links.get(ord)
            {
                out.push(r.clone());
            }
        }
    }
    merge_ranges(out)
}

/// What a card opened for the block at `target` marks in its texts: the words
/// or the link of `highlight`, or without them all of the text of that place.
pub(super) fn hits_in(doc: &Document, target: &TextPath, highlight: Option<&PeekHitHighlight>) -> Vec<PeekHit> {
    #[cfg(test)]
    super::arrival::worked::HITS.with(|n| n.set(n.get() + 1));
    let Some(highlight) = highlight else {
        let text = doc.flat(target).filter(|_| doc.code_at(target).is_none()).map(|flat| flat.text);
        return text
            .filter(|text| text.chars().any(|c| c != ATOM && !c.is_whitespace()))
            .map(|text| PeekHit { path: target.clone(), range: 0..text.len() })
            .into_iter()
            .collect();
    };
    let in_cell = match highlight {
        PeekHitHighlight::Backlink { cell, .. } => *cell,
        PeekHitHighlight::Terms(_) => None,
    };
    let mut out = Vec::new();
    for (path, flat) in doc.texts_in(target.block) {
        if path_matches_hit(&path, target) && (in_cell.is_none() || path.cell == in_cell) {
            let ranges = find_inline_hit_ranges(&flat, highlight);
            out.extend(ranges.into_iter().map(|range| PeekHit { path: path.clone(), range }));
        }
    }
    out
}

fn location_cache_key(location: &PeekLocation, draft: bool) -> String {
    match location {
        PeekLocation::Top => format!("{draft}|top"),
        PeekLocation::Anchor(a) => format!("{draft}|A:{a}"),
        PeekLocation::LineCol { line, col, terms, link_text, fallback_heading } => format!(
            "{draft}|L:{line}:{col}:{}:{}:{fallback_heading:?}",
            terms.join("\x1f"),
            link_text.as_deref().unwrap_or("")
        ),
    }
}

fn flat_contains_all(text: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .all(|n| n.is_empty() || !find_in_str(text, n, false, 1).is_empty())
}

fn flat_contains_any(text: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|n| !n.is_empty() && !find_in_str(text, n, false, 1).is_empty())
}

fn strip_cell(tp: TextPath) -> TextPath {
    TextPath { cell: None, ..tp }
}

/// The text of block `block_ix` its link `ord` is in (a table's is the cell),
/// and the link's number there.
fn ordinal_in_block(doc: &Document, block_ix: usize, ord: usize) -> Option<(TextPath, usize)> {
    let mut seen = 0usize;
    for tp in doc.places_in(block_ix) {
        let Some(flat) = doc.flat(&tp) else { continue };
        let count = flat.link_ranges().len();
        if ord < seen + count {
            return Some((tp, ord - seen));
        }
        seen += count;
    }
    None
}

/// A link found by its number `ord` comes with its cell in a table, as
/// [`ordinal_in_block`] has it; words are looked for in the whole table.
fn block_path_for_needles(
    doc: &Document,
    block_ix: usize,
    needles: &[&str],
    ord: Option<usize>,
) -> Option<(TextPath, Option<usize>)> {
    let paths = doc.places_in(block_ix);
    if needles.is_empty() {
        if let Some(o) = ord
            && let Some((tp, local_ord)) = ordinal_in_block(doc, block_ix, o)
        {
            return Some((tp, Some(local_ord)));
        }
        return paths.into_iter().next().map(strip_cell).map(|tp| (tp, ord));
    }
    if let Some(o) = ord
        && let Some((tp, local_ord)) = ordinal_in_block(doc, block_ix, o)
        && doc.flat(&tp).is_some_and(|f| flat_contains_any(&f.text, needles))
    {
        return Some((tp, Some(local_ord)));
    }
    for tp in &paths {
        if doc.flat(tp).is_some_and(|f| flat_contains_all(&f.text, needles)) {
            return Some((strip_cell(tp.clone()), None));
        }
    }
    for tp in paths {
        if doc.flat(&tp).is_some_and(|f| flat_contains_any(&f.text, needles)) {
            return Some((strip_cell(tp), None));
        }
    }
    None
}

fn search_doc_for_needles(doc: &Document, needles: &[&str]) -> Option<TextPath> {
    if needles.is_empty() {
        return None;
    }
    let paths: Vec<TextPath> = (0..doc.blocks.len()).flat_map(|b| doc.places_in(b)).collect();
    for tp in &paths {
        if doc.flat(tp).is_some_and(|f| flat_contains_all(&f.text, needles)) {
            return Some(strip_cell(tp.clone()));
        }
    }
    for tp in paths {
        if doc.flat(&tp).is_some_and(|f| flat_contains_any(&f.text, needles)) {
            return Some(strip_cell(tp));
        }
    }
    None
}

fn find_fallback_heading(doc: &Document, heading: &str) -> Option<TextPath> {
    let raw = heading.trim();
    if raw.is_empty() {
        return None;
    }
    let leaf = raw.rsplit(" › ").next().unwrap_or(raw).trim();
    let items = marklore_core::outline::extract_outline(doc);
    for needle in [leaf, raw] {
        if let Some(hit) = items.iter().find(|i| i.label.trim().eq_ignore_ascii_case(needle)) {
            return Some(hit.path.clone());
        }
    }
    for needle in [leaf, raw] {
        if let Some(hit) = items.iter().find(|i| !find_in_str(&i.label, needle, false, 1).is_empty()) {
            return Some(hit.path.clone());
        }
    }
    crate::links::find_anchor_path(doc, leaf).map(|(p, _)| p)
}

/// The words a card is opened for: the terms searched, or else the link's text.
fn needles_of<'a>(terms: &'a [String], link_text: Option<&'a str>) -> Vec<&'a str> {
    if terms.is_empty() {
        link_text.filter(|s| !s.is_empty()).into_iter().collect()
    } else {
        terms.iter().map(String::as_str).filter(|s| !s.is_empty()).collect()
    }
}

fn highlight_of(
    terms: &[String],
    link_text: Option<&str>,
    link_ordinal: Option<usize>,
    cell: Option<(usize, usize)>,
) -> Option<Arc<PeekHitHighlight>> {
    if !terms.is_empty() {
        return Some(Arc::new(PeekHitHighlight::Terms(terms.to_vec())));
    }
    (link_text.is_some() || link_ordinal.is_some()).then(|| {
        Arc::new(PeekHitHighlight::Backlink { link_text: link_text.map(str::to_string), link_ordinal, cell })
    })
}

/// The source of the footnote definition that block `block_ix` is.
fn footnote_def_at(doc: &Document, block_ix: usize) -> Option<&str> {
    match &doc.blocks.get(block_ix)?.block {
        Block::Raw { source, .. } if marklore_core::footnotes::parse_footnote_def(source).is_some() => {
            Some(source.as_str())
        }
        _ => None,
    }
}

/// Where a card goes for `line` and `col` of `src`, the source of `doc`, with
/// the hit that is there; `None` when the words are not in that block.
fn resolve_line_col(
    doc: &Document,
    src: &str,
    line: usize,
    col: usize,
    terms: &[String],
    link_text: Option<&str>,
) -> Option<ResolvedLoc> {
    let place = line_col_place(doc, src, line, col)?;
    let needles = needles_of(terms, link_text);
    let status = String::new();
    // Shown at the end of the note, and marked there as one.
    if let Some(def) = footnote_def_at(doc, place.block) {
        return (needles.is_empty() || flat_contains_any(def, &needles)).then(|| ResolvedLoc {
            path: Some(TextPath::top(place.block)),
            hit_highlight: highlight_of(terms, link_text, None, None),
            hit: None,
            status,
        });
    }
    if !terms.is_empty()
        && let Some((path, at)) = &place.at
        && let Some(flat) = doc.flat(path)
        && let Some(hit_highlight) = highlight_of(terms, None, None, None)
        && let Some(range) = find_inline_hit_ranges(&flat, &hit_highlight).into_iter().find(|r| r.end > *at)
    {
        return Some(ResolvedLoc {
            path: Some(strip_cell(path.clone())),
            hit_highlight: Some(hit_highlight),
            hit: Some(PeekHit { path: path.clone(), range }),
            status,
        });
    }
    let (path, link_ordinal) = match block_path_for_needles(doc, place.block, &needles, Some(place.links)) {
        Some(found) => found,
        None if needles.is_empty() => (TextPath::top(place.block), Some(place.links)),
        None => return None,
    };
    let hit_highlight = highlight_of(terms, link_text, link_ordinal, path.cell);
    let path = strip_cell(path);
    let hit = hits_in(doc, &path, hit_highlight.as_deref()).into_iter().next();
    Some(ResolvedLoc { path: Some(path), hit_highlight, hit, status })
}

pub(super) fn resolve_preview_location(
    doc: &Document,
    source: Option<&str>,
    places: &[Place],
    location: &PeekLocation,
    draft: bool,
    anchor_cache: Option<&Mutex<HashMap<String, Option<TextPath>>>>,
    loc_cache: Option<&Mutex<HashMap<String, ResolvedLoc>>>,
) -> ResolvedLoc {
    let cache_key = location_cache_key(location, draft);
    if let Some(cache) = loc_cache
        && let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(&cache_key)
    {
        return cached.clone();
    }
    let mut status = if draft {
        marklore_core::i18n::t("当前编辑草稿 · 未保存").to_string()
    } else {
        String::new()
    };
    let resolved = match location {
        PeekLocation::Top => ResolvedLoc { path: None, hit_highlight: None, hit: None, status },
        PeekLocation::Anchor(anchor) => {
            let (path, st) = resolve_preview_target_inner(
                doc,
                source,
                places,
                (!anchor.is_empty()).then_some(anchor.as_str()),
                draft,
                anchor_cache,
            );
            ResolvedLoc { path, hit_highlight: None, hit: None, status: st }
        }
        PeekLocation::LineCol {
            line,
            col,
            terms,
            link_text,
            fallback_heading,
        } => {
            let link_text = link_text.as_deref();
            let needles = needles_of(terms, link_text);
            let src = source.unwrap_or("");
            let there = (*line > 0 && LineStarts::new(src).line_col_in_range(src, *line, *col))
                .then(|| resolve_line_col(doc, src, *line, *col, terms, link_text))
                .flatten();
            if let Some(there) = there {
                ResolvedLoc { status, ..there }
            } else if let Some(path) = search_doc_for_needles(doc, &needles) {
                append_status(&mut status, marklore_core::i18n::t("文件已变动，已定位到匹配内容"));
                let hit_highlight = highlight_of(terms, link_text, None, None);
                let hit = hits_in(doc, &path, hit_highlight.as_deref()).into_iter().next();
                ResolvedLoc { path: Some(path), hit_highlight, hit, status }
            } else if let Some(path) = fallback_heading.as_deref().and_then(|h| find_fallback_heading(doc, h)) {
                append_status(&mut status, marklore_core::i18n::t("原位置已变动，已定位到最近小节"));
                ResolvedLoc { path: Some(path), hit_highlight: None, hit: None, status }
            } else {
                let msg = if needles.is_empty() && fallback_heading.is_none() {
                    marklore_core::i18n::t("行列锚点超出文档范围，显示开头")
                } else {
                    marklore_core::i18n::t("原位置已不存在，显示开头")
                };
                append_status(&mut status, msg);
                ResolvedLoc { path: None, hit_highlight: None, hit: None, status }
            }
        }
    };
    if let Some(cache) = loc_cache
        && let Ok(mut guard) = cache.lock()
    {
        guard.insert(cache_key, resolved.clone());
    }
    resolved
}

fn resolve_preview_target_inner(
    doc: &Document,
    source: Option<&str>,
    places: &[Place],
    anchor: Option<&str>,
    draft: bool,
    anchor_cache: Option<&Mutex<HashMap<String, Option<TextPath>>>>,
) -> (Option<TextPath>, String) {
    let mut status = if draft {
        marklore_core::i18n::t("当前编辑草稿 · 未保存").to_string()
    } else {
        String::new()
    };
    let Some(anchor) = anchor.filter(|a| !a.is_empty()) else {
        return (None, status);
    };
    if let Some((line, col)) = parse_line_col_anchor(anchor) {
        if let Some(cache) = anchor_cache
            && let Ok(guard) = cache.lock()
            && let Some(cached) = guard.get(anchor)
        {
            if cached.is_none() {
                append_status(&mut status, marklore_core::i18n::t("行列锚点超出文档范围，显示开头"));
            }
            return (cached.clone(), status);
        }
        let src = source.unwrap_or("");
        let starts = LineStarts::new(src);
        let target = if !starts.line_col_in_range(src, line, col) {
            append_status(&mut status, marklore_core::i18n::t("行列锚点超出文档范围，显示开头"));
            None
        } else {
            block_for_line_col(doc, src, line, col).map(TextPath::top)
        };
        if let Some(cache) = anchor_cache
            && let Ok(mut guard) = cache.lock()
        {
            guard.insert(anchor.to_string(), target.clone());
        }
        return (target, status);
    }
    if let Some(path) = resolve_named_anchor(doc, places, anchor, anchor_cache) {
        return (Some(path), status);
    }
    append_status(&mut status, &marklore_core::i18n::tf!("未找到锚点：{anchor}", anchor => anchor));
    (None, status)
}

fn finish_prepared_from_bundle(
    path: PathBuf,
    library_root: Option<&Path>,
    bundle: PreviewBundle,
    resolved: ResolvedLoc,
    hints: Vec<Pixels>,
    timing: (f64, f64, f64, f64, bool, bool),
) -> PreparedPreview {
    let ResolvedLoc { path: target_path, hit_highlight, hit, status } = resolved;
    let target_block = target_path.as_ref().map(|p| p.block);
    let mut hits = Hits::new();
    for hit in target_path.iter().flat_map(|tp| hits_in(&bundle.doc, tp, hit_highlight.as_deref())) {
        hits.entry(hit.path).or_default().push(hit.range);
    }
    let mut details_folds = HashMap::new();
    if let Some(tp) = &target_path {
        for fp in crate::links::enclosing_details_paths(tp) {
            details_folds.insert(fp, false);
        }
    }
    let initial_offset = initial_target_offset(&bundle.places, target_path.as_ref());
    let name = if bundle.is_partial {
        marklore_core::library::index_page_label(&path).unwrap_or_else(|| preview_name(&path))
    } else {
        let heading = marklore_core::breadcrumb::leading_h1_title(&bundle.doc);
        preview_name_with_heading(&path, heading.as_deref())
    };
    let path_label = preview_path_label(&path, library_root);
    #[cfg(not(feature = "shot"))]
    let _ = timing;
    PreparedPreview {
        path,
        name,
        path_label,
        bundle,
        target_path,
        target_block,
        hit_highlight,
        hit,
        hits,
        status,
        details_folds,
        hints,
        initial_offset,
        #[cfg(feature = "shot")]
        timing: PreviewTiming {
            read_ms: timing.0,
            parse_ms: timing.1,
            resolve_ms: timing.2,
            hints_ms: timing.3,
            ui_apply_ms: 0.0,
            cache_hit: timing.4,
            off_ui_thread: timing.5,
        },
    }
}

fn build_bundle_from_doc(
    key: String,
    note_key: String,
    file_stamp: Option<FileStamp>,
    doc: Arc<Document>,
    places: Arc<Vec<Place>>,
    footnotes: Arc<FootnoteIndex>,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    is_partial: bool,
) -> (PreviewBundle, f64) {
    let _mem = crate::memprof::scope(crate::memprof::TAG_PREVIEW);
    let mut sections = crate::sectionfold::build_sections(&doc);
    sections.join_breaks(&doc, &footnotes, is_partial);
    let sections = Arc::new(sections);
    let hints_t = Instant::now();
    let last_visible = preview_last_visible(&doc, &places, &footnotes, None, false);
    let hints = Arc::new(preview_height_hints_for_rows(
        &doc,
        &places,
        &footnotes,
        None,
        None,
        None,
        None,
        preview_px,
        line_height,
        col_w,
        0.0,
        false,
        last_visible,
        0..doc.blocks.len(),
    ));
    let hints_ms = hints_t.elapsed().as_secs_f64() * 1000.0;
    let bundle = PreviewBundle {
        key,
        note_key,
        file_stamp,
        doc,
        places,
        footnotes,
        sections,
        hints,
        preview_px,
        line_height,
        col_w,
        viewport_h: 0.0,
        reading_style: crate::settings::with_current(|s| s.reading_style),
        anchor_cache: Arc::new(Mutex::new(HashMap::new())),
        loc_cache: Arc::new(Mutex::new(HashMap::new())),
        is_partial,
    };
    (bundle, hints_ms)
}

pub(super) fn prepare_preview_payload(
    path: PathBuf,
    library_root: Option<&Path>,
    text: String,
    draft: bool,
    location: &PeekLocation,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    cjk_on: bool,
    reading_style: crate::settings::ReadingStyle,
    cached_for_note: Option<PreviewBundle>,
    read_ms: f64,
    off_ui_thread: bool,
    file_stamp: Option<FileStamp>,
) -> PreparedPreview {
    let note_key = marklore_core::backlinks::path_key(&path);
    let key = file_stamp.map_or_else(
        || preview_cache_key(&note_key, &text, cjk_on, preview_px, reading_style),
        |st| stamp_cache_key(&note_key, st, cjk_on, preview_px, reading_style),
    );
    let parse_t = Instant::now();
    let cached_hit = cached_for_note.filter(|c| {
        !c.is_partial
            && (c.key == key
                || c.key
                    == preview_cache_key(&note_key, &text, cjk_on, preview_px, reading_style)
                || c.matches_stamp(file_stamp, cjk_on, preview_px, reading_style))
    });
    let (bundle, cache_hit, built_hints_ms) = match cached_hit {
        Some(b) => (b, true, 0.0),
        None => {
            let (b, hms) = marklore_core::read::with_cjk_emphasis(cjk_on, || {
                let doc = Arc::new(Document::open(&text));
                let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
                let places = Arc::new(sections::places(&blocks, preview_px));
                let footnotes = Arc::new(FootnoteIndex::build(&doc));
                build_bundle_from_doc(
                    key,
                    note_key,
                    file_stamp,
                    doc,
                    places,
                    footnotes,
                    preview_px,
                    line_height,
                    col_w,
                    false,
                )
            });
            (b, false, hms)
        }
    };
    let parse_ms = if cache_hit {
        0.0
    } else {
        parse_t.elapsed().as_secs_f64() * 1000.0 - built_hints_ms
    };
    let resolve_t = Instant::now();
    let resolved = resolve_preview_location(
        &bundle.doc,
        Some(&text),
        &bundle.places,
        location,
        draft,
        Some(&bundle.anchor_cache),
        Some(&bundle.loc_cache),
    );
    let resolve_ms = resolve_t.elapsed().as_secs_f64() * 1000.0;
    let hints = bundle.hints.as_ref().clone();
    finish_prepared_from_bundle(
        path,
        library_root,
        bundle,
        resolved,
        hints,
        (
            read_ms,
            parse_ms.max(0.0),
            resolve_ms,
            built_hints_ms,
            cache_hit,
            off_ui_thread,
        ),
    )
}

pub(super) fn prepare_live_preview_payload(
    path: PathBuf,
    library_root: Option<&Path>,
    live: LivePreviewDoc,
    location: &PeekLocation,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    cjk_on: bool,
    reading_style: crate::settings::ReadingStyle,
    cached_for_note: Option<PreviewBundle>,
    off_ui_thread: bool,
) -> PreparedPreview {
    let note_key = marklore_core::backlinks::path_key(&path);
    let key = live_cache_key(&note_key, live.doc_rev, cjk_on, preview_px, reading_style);
    let cached_hit = cached_for_note.filter(|c| !c.is_partial && c.key == key);
    let parse_t = Instant::now();
    let (bundle, cache_hit, built_hints_ms) = match cached_hit {
        Some(b) => (b, true, 0.0),
        None => {
            let doc = Arc::new(live.doc);
            let places = match live.places {
                Some((at_px, places)) if at_px == preview_px => places,
                _ => sections::places(&doc.blocks.iter().map(|e| &e.block).collect::<Vec<_>>(), preview_px),
            };
            let places = Arc::new(places);
            let footnotes = live.footnotes;
            let (b, hms) = build_bundle_from_doc(
                key,
                note_key,
                None,
                doc,
                places,
                footnotes,
                preview_px,
                line_height,
                col_w,
                false,
            );
            (b, false, hms)
        }
    };
    let parse_ms = if cache_hit {
        0.0
    } else {
        parse_t.elapsed().as_secs_f64() * 1000.0 - built_hints_ms
    };
    let resolve_t = Instant::now();
    let resolved = resolve_preview_location(
        &bundle.doc,
        live.source.as_deref(),
        &bundle.places,
        location,
        live.draft,
        Some(&bundle.anchor_cache),
        Some(&bundle.loc_cache),
    );
    let resolve_ms = resolve_t.elapsed().as_secs_f64() * 1000.0;
    let hints = bundle.hints.as_ref().clone();
    finish_prepared_from_bundle(
        path,
        library_root,
        bundle,
        resolved,
        hints,
        (0.0, parse_ms.max(0.0), resolve_ms, built_hints_ms, cache_hit, off_ui_thread),
    )
}

pub(super) fn try_cached_disk_preview(
    path: &Path,
    library_root: Option<&Path>,
    location: &PeekLocation,
    preview_px: f32,
    reading_style: crate::settings::ReadingStyle,
    cjk_on: bool,
    cached_for_note: Option<&PreviewBundle>,
) -> Option<PreparedPreview> {
    let cached = cached_for_note?;
    let stamp = read_file_stamp(path)?;
    if !cached.matches_stamp(Some(stamp), cjk_on, preview_px, reading_style) {
        return None;
    }
    let key = location_cache_key(location, false);
    match location {
        PeekLocation::Top => {}
        PeekLocation::Anchor(a) => {
            if !a.is_empty() && parse_line_col_anchor(a).is_some() {
                let guard = cached.anchor_cache.lock().ok()?;
                guard.get(a)?;
            }
        }
        PeekLocation::LineCol { .. } => {
            let guard = cached.loc_cache.lock().ok()?;
            guard.get(&key)?;
        }
    }
    let resolve_t = Instant::now();
    let resolved = resolve_preview_location(
        &cached.doc,
        None,
        &cached.places,
        location,
        false,
        Some(&cached.anchor_cache),
        Some(&cached.loc_cache),
    );
    let resolve_ms = resolve_t.elapsed().as_secs_f64() * 1000.0;
    let hints = cached.hints.as_ref().clone();
    Some(finish_prepared_from_bundle(
        path.to_path_buf(),
        library_root,
        cached.clone(),
        resolved,
        hints,
        (0.0, 0.0, resolve_ms, 0.0, true, false),
    ))
}

fn block_matches_duplicate_heading(block: &Block, anchor: &str) -> bool {
    let Block::Heading { content, .. } = block else { return false };
    marklore_core::slug::is_duplicate_heading_anchor(content, anchor)
}

fn build_partial_slice_preview(
    path: PathBuf,
    library_root: Option<&Path>,
    slice: &PreviewSlice<'_>,
    out_of_range: bool,
    location: &PeekLocation,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    cjk_on: bool,
    read_ms: f64,
    off_ui_thread: bool,
) -> Option<PreparedPreview> {
    let parse_t = Instant::now();
    let note_key = marklore_core::backlinks::path_key(&path);
    let (bundle, built_hints_ms) = marklore_core::read::with_cjk_emphasis(cjk_on, || {
        let doc = Arc::new(Document::open(slice.text));
        let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
        let places = Arc::new(sections::places(&blocks, preview_px));
        let footnotes = Arc::new(FootnoteIndex::build(&doc));
        build_bundle_from_doc(
            format!("partial|{note_key}|{}", slice.start_byte),
            note_key,
            None,
            doc,
            places,
            footnotes,
            preview_px,
            line_height,
            col_w,
            true,
        )
    });
    let parse_ms = (parse_t.elapsed().as_secs_f64() * 1000.0 - built_hints_ms).max(0.0);

    let resolve_t = Instant::now();
    let resolved = if out_of_range {
        match location {
            PeekLocation::LineCol { terms, link_text, fallback_heading, .. }
                if !terms.is_empty() || link_text.is_some() || fallback_heading.is_some() =>
            {
                return None;
            }
            _ => ResolvedLoc {
                path: None,
                hit_highlight: None,
                hit: None,
                status: marklore_core::i18n::t("行列锚点超出文档范围，显示开头").to_string(),
            },
        }
    } else {
        match location {
            PeekLocation::Top => ResolvedLoc { path: None, hit_highlight: None, hit: None, status: String::new() },
            PeekLocation::LineCol { line, col, terms, link_text, .. } => {
                let rel_line = line.saturating_sub(slice.start_line) + 1;
                let found =
                    resolve_line_col(&bundle.doc, slice.text, rel_line, *col, terms, link_text.as_deref())?;
                // A footnote is shown at the end of the whole note.
                if found.path.as_ref().is_some_and(|p| footnote_def_at(&bundle.doc, p.block).is_some()) {
                    return None;
                }
                found
            }
            PeekLocation::Anchor(anchor_str) if anchor_str.is_empty() => {
                ResolvedLoc { path: None, hit_highlight: None, hit: None, status: String::new() }
            }
            PeekLocation::Anchor(anchor_str) => {
                if let Some((line, col)) = parse_line_col_anchor(anchor_str) {
                    let rel_line = line.saturating_sub(slice.start_line) + 1;
                    let tp = block_for_line_col(&bundle.doc, slice.text, rel_line, col).map(TextPath::top)?;
                    ResolvedLoc { path: Some(tp), hit_highlight: None, hit: None, status: String::new() }
                } else if let Some(tline) = slice.target_line {
                    let rel_line = tline.saturating_sub(slice.start_line) + 1;
                    let tblock = block_for_line_col(&bundle.doc, slice.text, rel_line, 1)?;
                    let exact = crate::links::find_anchor_path_exact(&bundle.doc, anchor_str)
                        .map(|(p, _)| p);
                    let tp = match exact {
                        Some(p) if p.block == tblock => p,
                        None if slice.duplicate_heading_hit
                            && block_matches_duplicate_heading(&bundle.doc.blocks[tblock].block, anchor_str) =>
                        {
                            TextPath::top(tblock)
                        }
                        // Unvalidated scanner hit (e.g. `<span id="topic">` inside inline code)
                        // or conflict with a parsed anchor in the slice: let full parse decide.
                        _ => return None,
                    };
                    ResolvedLoc {
                        path: Some(advance_past_anchor_only_path(&bundle.doc, &bundle.places, tp)),
                        hit_highlight: None,
                        hit: None,
                        status: String::new(),
                    }
                } else if let Some((p, _)) = crate::links::find_anchor_path(&bundle.doc, anchor_str) {
                    ResolvedLoc {
                        path: Some(advance_past_anchor_only_path(&bundle.doc, &bundle.places, p)),
                        hit_highlight: None,
                        hit: None,
                        status: String::new(),
                    }
                } else {
                    return None;
                }
            }
        }
    };
    let resolve_ms = resolve_t.elapsed().as_secs_f64() * 1000.0;
    let hints = bundle.hints.as_ref().clone();
    Some(finish_prepared_from_bundle(
        path,
        library_root,
        bundle,
        resolved,
        hints,
        (read_ms, parse_ms, resolve_ms, built_hints_ms, false, off_ui_thread),
    ))
}

pub(super) fn prepare_disk_preview_fast(
    path: PathBuf,
    library_root: Option<&Path>,
    location: &PeekLocation,
    preview_px: f32,
    line_height: f32,
    col_w: f32,
    cjk_on: bool,
    reading_style: crate::settings::ReadingStyle,
    cached_for_note: Option<PreviewBundle>,
    off_ui_thread: bool,
    allow_partial: bool,
) -> std::io::Result<DiskPrepResult> {
    if let Some(hit) = try_cached_disk_preview(
        &path,
        library_root,
        location,
        preview_px,
        reading_style,
        cjk_on,
        cached_for_note.as_ref(),
    ) {
        return Ok(DiskPrepResult {
            prepared: PreparedPreview {
                #[cfg(feature = "shot")]
                timing: PreviewTiming {
                    off_ui_thread,
                    ..hit.timing
                },
                ..hit
            },
            pending_upgrade: None,
        });
    }

    let read_t = Instant::now();
    let text = marklore_core::library::read_text_capped(&path)?;
    let read_ms = read_t.elapsed().as_secs_f64() * 1000.0;
    let stamp = read_file_stamp(&path);

    let slice_anchor = match location {
        PeekLocation::Anchor(a) if !a.is_empty() => Some(a.clone()),
        PeekLocation::LineCol { line, col, .. } => Some(format!("L{line}C{col}")),
        _ => None,
    };
    if allow_partial && text.len() >= preview_scan::PARTIAL_THRESHOLD_BYTES {
        let (slice_opt, out_of_range) = match preview_scan::slice_for_preview(&text, slice_anchor.as_deref()) {
            ScanResult::Slice(s) => (Some(s), false),
            ScanResult::OutOfRange(s) => (Some(s), true),
            ScanResult::FallbackFull => (None, false),
        };
        if let Some(slice) = slice_opt
            && let Some(prepared) = build_partial_slice_preview(
                path.clone(),
                library_root,
                &slice,
                out_of_range,
                location,
                preview_px,
                line_height,
                col_w,
                cjk_on,
                read_ms,
                off_ui_thread,
            )
        {
            return Ok(DiskPrepResult {
                prepared,
                pending_upgrade: Some((text, stamp)),
            });
        }
    }

    let prepared = prepare_preview_payload(
        path,
        library_root,
        text,
        false,
        location,
        preview_px,
        line_height,
        col_w,
        cjk_on,
        reading_style,
        cached_for_note,
        read_ms,
        off_ui_thread,
        stamp,
    );
    Ok(DiskPrepResult {
        prepared,
        pending_upgrade: None,
    })
}
