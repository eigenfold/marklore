//! The layouts of text blocks kept between frames: one cache for the editors and every read-only
//! drawing (`cached_layout`), which drops the least recently used past its entry and byte limits.

use super::{BlockLayout, CodeSpan, Draw, Line, Piece, ShownNotes, TextStyle};
use crate::backlinks::BrokenMarks;
use gpui::{Font, FontWeight, Hsla, Pixels};
use marklore_core::Inline;
use marklore_core::edit::Flat;
use marklore_core::i18n::Lang;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

const LAYOUT_CACHE_MAX_ENTRIES: usize = 256;
const LAYOUT_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct CachedBlockLayout {
    pub(super) marked: Option<Range<usize>>,
    pub(super) width: Pixels,
    pub(super) size_bits: u32,
    pub(super) lh_bits: u32,
    pub(super) dpr_bits: u32,
    pub(super) font: Font,
    pub(super) strong: FontWeight,
    pub(super) mono: Font,
    pub(super) color: Hsla,
    pub(super) dark: bool,
    /// Raw inline HTML is drawn as Read shows it.
    pub(super) read: bool,
    pub(super) img_rev: u64,
    pub(super) img_scope: Option<ImageLayoutScope>,
    /// Of a text with pictures: the interface size and language.
    pub(super) img_ui: Option<(u16, Lang)>,
    pub(super) vh_px: u32,
    pub(super) broken: BrokenMarks,
    pub(super) notes: ShownNotes,
    pub(super) align: u8,
    pub(super) code_highlights: Option<Rc<Vec<CodeSpan>>>,
    pub(super) lay: Rc<BlockLayout>,
    pub(super) approx_bytes: usize,
    pub(super) last_used: u64,
}

#[derive(PartialEq, Eq, Hash)]
pub(super) struct ImageLayoutScope {
    pub(super) store: gpui::EntityId,
    pub(super) note: std::path::PathBuf,
    pub(super) library: Option<std::path::PathBuf>,
    pub(super) row: usize,
    pub(super) page_scale: u32,
    pub(super) preview: Option<(usize, [u32; 2])>,
}

pub(super) fn block_layout_bytes(lay: &BlockLayout) -> usize {
    let mut bytes = std::mem::size_of::<CachedBlockLayout>()
        + std::mem::size_of::<BlockLayout>()
        + lay.flat.text.len()
        + lay.flat.marks.len() * 24
        + lay.flat.links.len() * 32
        + lay.flat.atoms.len() * 32
        + lay.links.len() * 48
        + lay.broken_ranges.len() * 16
        + lay.footnote_offsets.len() * 16;
    for line in &lay.lines {
        bytes += std::mem::size_of::<Line>() + std::mem::size_of_val(line.highlights.as_slice());
        for piece in &line.pieces {
            bytes += std::mem::size_of::<Piece>();
            if let Draw::Text(shaped) = &piece.draw {
                bytes += shaped.text.len() + shaped.runs.len() * 32;
                for run in &shaped.runs {
                    bytes += run.glyphs.len() * 32;
                }
            } else if let Draw::Image(im) = &piece.draw
                && let Some(cap) = &im.caption
            {
                bytes += cap.approx_bytes();
            }
        }
    }
    bytes
}

pub(super) struct LayoutCache {
    pub(super) map: HashMap<u64, CachedBlockLayout>,
    clock: u64,
    pub(super) bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl LayoutCache {
    pub(super) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            clock: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }

    pub(super) fn get_matching(
        &mut self,
        key: u64,
        pred: impl FnOnce(&CachedBlockLayout) -> bool,
    ) -> Option<Rc<BlockLayout>> {
        let entry = self.map.get_mut(&key)?;
        if !pred(entry) {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(Rc::clone(&entry.lay))
    }

    pub(super) fn insert(&mut self, key: u64, mut entry: CachedBlockLayout) {
        if let Some(old) = self.map.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.approx_bytes);
        }
        while !self.map.is_empty()
            && (self.map.len() >= self.max_entries
                || self.bytes.saturating_add(entry.approx_bytes) > self.max_bytes)
        {
            let Some(&victim_key) = self
                .map
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k)
            else {
                break;
            };
            if let Some(victim) = self.map.remove(&victim_key) {
                self.bytes = self.bytes.saturating_sub(victim.approx_bytes);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        self.bytes = self.bytes.saturating_add(entry.approx_bytes);
        self.map.insert(key, entry);
    }
}

thread_local! {
    pub(super) static LAYOUT_CACHE: RefCell<LayoutCache> = RefCell::new(LayoutCache::new(
        LAYOUT_CACHE_MAX_ENTRIES,
        LAYOUT_CACHE_MAX_BYTES,
    ));
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_cache_key(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    marked: &Option<Range<usize>>,
    dark: bool,
    img_rev: u64,
    img_scope: Option<&ImageLayoutScope>,
    img_ui: Option<(u16, Lang)>,
    vh_px: u32,
    broken_key: u64,
    notes: &ShownNotes,
    code_highlights: Option<&[CodeSpan]>,
    strong: FontWeight,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    flat.text.hash(&mut h);
    flat.marks.hash(&mut h);
    flat.links.hash(&mut h);
    flat.html_marks.hash(&mut h);
    for (at, atom) in flat.objects() {
        at.hash(&mut h);
        if let Inline::Math { tex: shown, .. } | Inline::Raw { source: shown } = atom {
            shown.hash(&mut h);
        }
    }
    marked.hash(&mut h);
    dark.hash(&mut h);
    f32::from(width).to_bits().hash(&mut h);
    f32::from(style.size).to_bits().hash(&mut h);
    style.line_height.to_bits().hash(&mut h);
    style.dpr.to_bits().hash(&mut h);
    style.font.hash(&mut h);
    strong.hash(&mut h);
    style.mono.hash(&mut h);
    style.color.hash(&mut h);
    img_rev.hash(&mut h);
    if let Some(scope) = img_scope {
        scope.hash(&mut h);
    }
    img_ui.map(|(size, lang)| (size, lang as u8)).hash(&mut h);
    vh_px.hash(&mut h);
    broken_key.hash(&mut h);
    notes.hash(&mut h);
    code_highlights.is_some().hash(&mut h);
    if let Some(spans) = code_highlights {
        spans.hash(&mut h);
    }
    h.finish()
}
