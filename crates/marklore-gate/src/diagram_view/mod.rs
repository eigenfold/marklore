//! Mermaid diagrams on screen (DESIGN.md §2): compiled once per source,
//! theme, font size and column width; rasterised off the UI thread at the
//! device scale and cached, so scrolling draws a cached bitmap; drawn as a
//! figure in the note's code card (scaled down, or clipped with a fade), with
//! `code` and `expand` buttons; and a full-window viewer (fit, wheel and
//! pinch zoom 25–400 %, drag to pan, `0` resets, `Esc` closes).

mod viewer;
mod zoom;

pub use viewer::{Viewer, bind_keys};
#[cfg(feature = "shot")]
pub(crate) use viewer::viewer_shot_bounds;
#[cfg(feature = "shot")]
pub(crate) use zoom::diagram_ctrl_wheel_step;
pub(crate) use zoom::{diagram_takes_scroll, error_height, inline_zoom, with_error};
#[cfg(all(test, feature = "shot"))]
pub(crate) use zoom::{inline_scroll_x, set_inline_zoom};

use std::cell::RefCell;
#[cfg(any(feature = "shot", test))]
use std::collections::BTreeSet;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Corners, DevicePixels, Entity, EntityId, MouseButton,
    Pixels, RenderImage, SharedString, SvgSize, WeakEntity, Window, px, size,
};
#[cfg(feature = "shot")]
use gpui::Point;
use marklore_core::codeblock::CodeBlock;
use marklore_core::edit::{Caret, TextPath};
use marklore_core::{Block, BlockId, RawKind};

use crate::diagram::{self, CompileKey, Fit, RasterKey};
use crate::editor::Editor;
use crate::images::raster_cache::{RasterCache, RasterQueue};
use crate::icons::Icon;

use zoom::{
    diagram_card, figure_frame, host_card, hover_card, icon_button, pending_frame,
};

/// Maximum diagram raster longest side, in device pixels.
pub(super) const MAX_DIAGRAM_PX: f32 = crate::images::raster_cache::MAX_GPU_TEXTURE_DIM as f32;
/// Off-screen decoded diagram bitmaps kept, in bytes.
const RASTER_BUDGET: usize = 12 * 1024 * 1024;
const COMPILE_ENTRIES: usize = 32;
/// The code card body's padding (`.diagram-host { padding: 12px }`) and
/// border.
pub(crate) const HOST_PAD: f32 = 12.0;
pub(crate) const CARD_BORDER: f32 = 1.0;

// ---------------------------------------------------------------------------
// Compiling and rasterising, cached
// ---------------------------------------------------------------------------

/// A compiled diagram: Ondine's SVG with the theme written in.
pub struct Compiled {
    pub id: u64,
    compile_key: CompileKey,
    picture: DiagramPicture,
    pub svg: Arc<str>,
    pub width: f32,
    pub height: f32,
    pub view_box: [f32; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiagramPicture {
    source: Arc<str>,
    fingerprint: u64,
    dark: bool,
}

impl Hash for DiagramPicture {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.fingerprint.hash(state);
        self.dark.hash(state);
    }
}

// Different column and font sizes can recompile the same diagram. The
// compiled ID still distinguishes exact rasters, but can change underneath
// the last bitmap painted for this source and crop.
type RasterPicture = (DiagramPicture, Option<[i32; 4]>);

#[derive(Clone)]
pub enum Outcome {
    Drawn(Rc<Compiled>),
    Failed(String),
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub compiles: u64,
    pub compile_us: u64,
    pub rasters_started: u64,
    pub rasters_done: u64,
    pub raster_us: u64,
    pub raster_hits: u64,
    #[cfg(feature = "shot")]
    pub thrash: u64,
}

struct BoundedSizes {
    entries: HashMap<(u64, usize), ((f32, f32), u64)>,
    clock: u64,
    limit: usize,
}

impl BoundedSizes {
    fn new(limit: usize) -> Self {
        Self { entries: HashMap::new(), clock: 0, limit }
    }

    fn peek(&self, key: &(u64, usize)) -> Option<(f32, f32)> {
        self.entries.get(key).map(|(size, _)| *size)
    }

    fn insert(&mut self, key: (u64, usize), size: (f32, f32)) {
        if self.limit == 0 {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let tick = self.clock;
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = (size, tick);
            return;
        }
        while self.entries.len() >= self.limit {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k) else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (size, tick));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn snapshot_sorted(&self) -> Vec<(u64, usize, f32, f32)> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .map(|(&(source, len), &((w, h), _))| (source, len, w, h))
            .collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        out
    }

    fn seed_missing(&mut self, entries: &[(u64, usize, f32, f32)]) {
        for &(source, len, w, h) in entries {
            if w.is_finite()
                && h.is_finite()
                && w > 0.0
                && h > 0.0
                && !self.entries.contains_key(&(source, len))
            {
                self.insert((source, len), (w, h));
            }
        }
    }
}

#[derive(Default)]
struct FadeTracker {
    entries: HashMap<DiagramPicture, Instant>,
}

impl FadeTracker {
    fn prune(&mut self, now: Instant, dur: std::time::Duration) {
        self.entries
            .retain(|_, started| now.saturating_duration_since(*started) < dur);
    }

    fn start(&mut self, picture: DiagramPicture, now: Instant, dur: std::time::Duration) {
        self.prune(now, dur);
        self.entries.insert(picture, now);
    }

    fn cover_alpha(
        &mut self,
        picture: &DiagramPicture,
        now: Instant,
        dur: std::time::Duration,
        motion_enabled: bool,
    ) -> Option<f32> {
        let started = self.entries.get(picture).copied()?;
        if !motion_enabled {
            self.entries.remove(picture);
            return None;
        }
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= dur {
            self.entries.remove(picture);
            return None;
        }
        let t = (elapsed.as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
        let alpha = crate::motion::EASE_OUT(t);
        Some((1.0 - alpha).clamp(0.0, 1.0))
    }

    #[cfg(test)]
    fn has_active(&mut self, now: Instant, dur: std::time::Duration) -> bool {
        self.prune(now, dur);
        !self.entries.is_empty()
    }

    #[cfg(feature = "shot")]
    fn has_active_for(&mut self, pictures: &[DiagramPicture], now: Instant, dur: std::time::Duration) -> bool {
        self.prune(now, dur);
        pictures.iter().any(|pic| self.entries.contains_key(pic))
    }
}

fn should_register_fade(had_prior: bool, any_inline_waiter: bool, motion_enabled: bool) -> bool {
    !had_prior && any_inline_waiter && motion_enabled
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FitInputs {
    pub(super) inner_w: f32,
    pub(super) viewport_h: f32,
    pub(super) font_px: f32,
}

impl FitInputs {
    fn fit(&self, width: f32, height: f32) -> Fit {
        diagram::fit(width, height, self.inner_w, self.viewport_h, self.font_px)
    }
}

fn clamp_diagram_raster_w(drawn_w: f32, drawn_h: f32, sf: f32, max_px: f32) -> f32 {
    let s = sf.max(1.0);
    let max_dim = drawn_w.max(drawn_h).max(1.0) * s;
    let cap = (max_px / max_dim).min(1.0);
    drawn_w * cap
}

pub(super) fn inline_crop(view_box: [f32; 4], fit: Fit) -> Option<[f32; 4]> {
    (fit.clip_x || fit.clip_y).then(|| [view_box[0], view_box[1], fit.frame_w / fit.scale, fit.frame_h / fit.scale])
}

struct CompileWaiter {
    waiter: Waiter,
    reserved: Option<(f32, f32)>,
    fit: FitInputs,
    owner: Option<DiagramOwner>,
    page_scale: f32,
}

struct CompiledEntry {
    raw: Arc<str>,
    outcome: Outcome,
    last_used: u64,
    painted_frame: u64,
}

pub(super) struct Store {
    compiled: HashMap<CompileKey, CompiledEntry>,
    compiling: HashMap<CompileKey, Vec<CompileWaiter>>,
    last_sizes: BoundedSizes,
    fades: FadeTracker,
    failed_rasters: HashSet<RasterKey>,
    raster_queue: RasterQueue<DiagramPicture, RasterKey, Arc<str>, Vec<Waiter>>,
    bitmaps: RasterCache<RasterPicture, RasterKey, Arc<RenderImage>>,
    next_id: u64,
    stats: Stats,
    paint_frame: u64,
    screen_epoch: u64,
    last_screen_sig: u64,
    compile_clock: u64,
    #[cfg(feature = "shot")]
    compile_over_logged: bool,
    row_doc_rev: HashMap<EntityId, u64>,
    row_diagrams: HashMap<(EntityId, bool, usize), Vec<(CompileKey, RasterPicture, RasterKey)>>,
    host_widths: HashMap<(EntityId, BlockId), f32>,
    defer_raster: bool,
    pub(super) inline_zooms: HashMap<(EntityId, BlockId), f32>,
    pub(super) inline_zoom_gen: u64,
    pub(super) inline_scrolls: HashMap<(EntityId, BlockId), gpui::ScrollHandle>,
    #[cfg(any(feature = "shot", test))]
    evicted_compiles: HashMap<CompileKey, (u64, u64)>,
    #[cfg(any(feature = "shot", test))]
    compile_thrash: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            compiled: HashMap::new(),
            compiling: HashMap::new(),
            last_sizes: BoundedSizes::new(COMPILE_ENTRIES),
            fades: FadeTracker::default(),
            failed_rasters: HashSet::new(),
            raster_queue: RasterQueue::default(),
            bitmaps: RasterCache::new(RASTER_BUDGET),
            next_id: 0,
            stats: Stats::default(),
            paint_frame: 1,
            screen_epoch: 0,
            last_screen_sig: 0,
            compile_clock: 0,
            #[cfg(feature = "shot")]
            compile_over_logged: false,
            row_doc_rev: HashMap::new(),
            row_diagrams: HashMap::new(),
            host_widths: HashMap::new(),
            defer_raster: false,
            inline_zooms: HashMap::new(),
            inline_zoom_gen: 0,
            inline_scrolls: HashMap::new(),
            #[cfg(any(feature = "shot", test))]
            evicted_compiles: HashMap::new(),
            #[cfg(any(feature = "shot", test))]
            compile_thrash: 0,
        }
    }
}

impl Store {
    fn is_pinned_frame(&self, frame: u64) -> bool {
        frame > 0 && self.paint_frame.saturating_sub(frame) <= 1
    }

    fn begin_paint_frame(&mut self, screen_sig: u64) {
        if self.last_screen_sig != 0 && self.last_screen_sig != screen_sig {
            self.screen_epoch = self.screen_epoch.saturating_add(1);
        }
        self.last_screen_sig = screen_sig;
        self.paint_frame = self.paint_frame.saturating_add(1);
        self.bitmaps.begin_frame(self.screen_epoch);
        #[cfg(any(feature = "shot", test))]
        {
            let frame = self.paint_frame;
            let epoch = self.screen_epoch;
            self.evicted_compiles
                .retain(|_, &mut (ef, ep)| ef == frame || ep == epoch);
        }
    }

    #[cfg(any(feature = "shot", test))]
    fn note_compile_miss(&mut self, key: &CompileKey) {
        if let Some((evict_frame, evict_epoch)) = self.evicted_compiles.remove(key)
            && (evict_frame == self.paint_frame || evict_epoch == self.screen_epoch)
        {
            self.compile_thrash += 1;
            #[cfg(all(feature = "shot", not(test)))]
            {
                let msg = format!(
                    "cache thrash in compiled_diagrams: evicted on-screen diagram recompiled (frame={}, evict_frame={evict_frame}, epoch={evict_epoch})",
                    self.paint_frame
                );
                crate::log(&msg);
                assert!(false, "{msg}");
            }
        }
    }

    #[cfg(not(any(feature = "shot", test)))]
    fn note_compile_miss(&mut self, _key: &CompileKey) {}

    fn mark_compiled_painted(&mut self, key: &CompileKey) {
        let frame = self.paint_frame;
        if let Some(ce) = self.compiled.get_mut(key) {
            self.compile_clock += 1;
            ce.last_used = self.compile_clock;
            ce.painted_frame = frame;
        }
    }

    /// The same as `hit`, for a diagram that is not being drawn.
    fn outcome(&self, key: &CompileKey, raw: &str) -> Option<&Outcome> {
        self.compiled.get(key).filter(|entry| entry.raw.as_ref() == raw).map(|entry| &entry.outcome)
    }

    /// The outcome kept for `key`, if it was compiled from `raw`.
    pub(super) fn hit(&mut self, key: &CompileKey, raw: &str) -> Option<Outcome> {
        let tick = {
            self.compile_clock += 1;
            self.compile_clock
        };
        let frame = self.paint_frame;
        let entry = self.compiled.get_mut(key)?;
        if entry.raw.as_ref() != raw {
            return None;
        }
        entry.last_used = tick;
        entry.painted_frame = frame;
        Some(entry.outcome.clone())
    }

    fn trim_compiled(&mut self) {
        while self.compiled.len() > COMPILE_ENTRIES {
            let victim = self
                .compiled
                .iter()
                .filter(|(_, entry)| !self.is_pinned_frame(entry.painted_frame))
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| *k);
            let Some(k) = victim else { break };
            self.compiled.remove(&k);
            #[cfg(any(feature = "shot", test))]
            self.evicted_compiles.insert(k, (self.paint_frame, self.screen_epoch));
        }
        #[cfg(feature = "shot")]
        if self.compiled.len() > COMPILE_ENTRIES && !self.compile_over_logged {
            self.compile_over_logged = true;
            crate::log(&format!(
                "cache budget exceeded by on-screen entries: compiled_diagrams used={} cap={COMPILE_ENTRIES}",
                self.compiled.len()
            ));
        }
    }

    /// Keeps `outcome` for `key`, evicting only entries not painted in the last two frames.
    fn keep(&mut self, key: CompileKey, raw: Arc<str>, outcome: Outcome, pinned: bool) {
        #[cfg(any(feature = "shot", test))]
        self.evicted_compiles.remove(&key);
        self.compile_clock += 1;
        let last_used = self.compile_clock;
        let painted_frame = if pinned { self.paint_frame } else { 0 };
        self.compiled.insert(
            key,
            CompiledEntry {
                raw,
                outcome,
                last_used,
                painted_frame,
            },
        );
        self.trim_compiled();
    }

    /// Counts and keeps a finished compile of `raw`, with its size; the drawing
    /// gets `id`, or a new one.
    fn record_compile(
        &mut self,
        key: CompileKey,
        raw: Arc<str>,
        id: Option<u64>,
        job: CompileJobResult,
        pinned: bool,
    ) -> Outcome {
        self.stats.compiles += 1;
        self.stats.compile_us += job.compile_us;
        let outcome = match job.outcome {
            Ok(data) => {
                let id = id.unwrap_or_else(|| {
                    self.next_id += 1;
                    self.next_id
                });
                self.last_sizes.insert((key.source, key.len), (data.width, data.height));
                let picture = DiagramPicture { source: raw.clone(), fingerprint: key.source, dark: key.dark };
                let (svg, width, height, view_box) = (data.svg, data.width, data.height, data.view_box);
                Outcome::Drawn(Rc::new(Compiled { id, compile_key: key, picture, svg, width, height, view_box }))
            }
            Err(msg) => Outcome::Failed(msg),
        };
        self.keep(key, raw, outcome.clone(), pinned);
        outcome
    }

    /// Counts and keeps a finished bitmap of `picture` at `key` (fading it in
    /// when it is the picture's first and a row waits for it), or marks the
    /// key failed, then trims the bitmaps to the budget. Returns whether the
    /// picture had a bitmap before, and the images dropped.
    fn record_raster(
        &mut self,
        picture: &DiagramPicture,
        key: RasterKey,
        result: Result<Arc<RenderImage>, String>,
        raster_us: u64,
        any_inline: bool,
        pin_pending: bool,
        motion_enabled: bool,
    ) -> (bool, Vec<Arc<RenderImage>>) {
        let raster = (picture.clone(), key.crop);
        self.stats.rasters_done += 1;
        self.stats.raster_us += raster_us;
        let had_prior = self.bitmaps.has_picture(&raster);
        let keep = match result {
            Ok(image) => {
                let sz = image.size(0);
                let bytes = (sz.width.0.max(0) as usize) * (sz.height.0.max(0) as usize) * 4;
                self.bitmaps.insert(raster.clone(), key, image, bytes);
                if pin_pending {
                    self.bitmaps.mark_painted(&raster, &key);
                }
                if should_register_fade(had_prior, any_inline, motion_enabled) {
                    self.fades.start(picture.clone(), Instant::now(), crate::shell_style::motion::BASE);
                }
                Some((&raster, &key))
            }
            Err(e) => {
                log::warn!("diagram raster failed: {e}");
                self.failed_rasters.insert(key);
                None
            }
        };
        let mut evicted = Vec::new();
        let Store { bitmaps, raster_queue, .. } = self;
        bitmaps.trim("diagram_bitmaps", keep, |(pic, _)| raster_queue.contains(pic), |image| evicted.push(image));
        (had_prior, evicted)
    }
}

/// The outcome of `raw` under `key` when it is already known (a source over
/// the length limit fails at once), or the diagram text to compile; `None`
/// when `raw` is no diagram.
#[cfg(any(feature = "shot", test))]
fn known_or_text(key: CompileKey, raw: &str) -> Option<Result<Outcome, String>> {
    if let Some(hit) = STORE.with(|s| s.borrow_mut().hit(&key, raw)) {
        return Some(Ok(match hit {
            Outcome::Failed(msg) if msg == diagram::TOO_LONG => {
                Outcome::Failed(marklore_core::i18n::t(diagram::TOO_LONG).to_string())
            }
            other => other,
        }));
    }
    let text = diagram::mermaid_source(raw)?;
    if !diagram::too_long(&text) {
        return Some(Err(text));
    }
    STORE.with(|s| {
        s.borrow_mut()
            .keep(key, raw.into(), Outcome::Failed(diagram::TOO_LONG.to_string()), true)
    });
    Some(Ok(Outcome::Failed(marklore_core::i18n::t(diagram::TOO_LONG).to_string())))
}

/// Draws `svg`, or its `key.crop`, `key.px_w` device px wide; with the time
/// it took.
fn rasterize(renderer: &gpui::SvgRenderer, svg: &str, key: RasterKey) -> (Result<Arc<RenderImage>, String>, u64) {
    let t0 = Instant::now();
    let cropped = key.crop.map(|c| diagram::crop(svg, c.map(|v| v as f32 / 100.0)));
    let source = cropped.as_deref().unwrap_or(svg);
    let res = renderer.parse_svg(source.as_bytes()).map_err(|e| e.to_string()).and_then(|parsed| {
        renderer
            .render_parsed(&parsed, SvgSize::Size(size(DevicePixels(key.px_w as i32), DevicePixels(1))))
            .map_err(|e| e.to_string())
    });
    (res, t0.elapsed().as_micros() as u64)
}

#[cfg(any(feature = "shot", test))]
pub(crate) fn bounds_intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    !a.is_empty() && !b.is_empty() && a.intersects(&b)
}

#[cfg(any(feature = "shot", test))]
#[derive(Clone, Debug)]
struct DiagramPaint {
    bounds: Bounds<Pixels>,
    row_top: Option<Pixels>,
    visible: bool,
    painted: bool,
    exact: bool,
    displayed_dev: (i32, i32),
    bitmap_px: Option<(i32, i32)>,
    picture: Option<DiagramPicture>,
}

#[cfg(any(feature = "shot", test))]
#[derive(Default)]
struct EditorPaintState {
    doc_rev: u64,
    viewport: Bounds<Pixels>,
    scroll_top: Option<gpui::ListOffset>,
    entries: HashMap<TextPath, DiagramPaint>,
}

#[cfg(any(feature = "shot", test))]
#[derive(Default)]
struct PaintTracker {
    editors: HashMap<EntityId, EditorPaintState>,
}

#[cfg(any(feature = "shot", test))]
impl PaintTracker {
    fn ensure_rev(&mut self, editor_id: EntityId, doc_rev: u64) -> &mut EditorPaintState {
        let state = self.editors.entry(editor_id).or_default();
        if state.doc_rev != doc_rev {
            state.entries.clear();
            state.viewport = Bounds::default();
            state.scroll_top = None;
            state.doc_rev = doc_rev;
        }
        state
    }

    fn record(&mut self, editor_id: EntityId, doc_rev: u64, path: TextPath, entry: DiagramPaint) {
        self.ensure_rev(editor_id, doc_rev).entries.insert(path, entry);
    }

    fn begin_row_render(&mut self, editor_id: EntityId, doc_rev: u64, block: usize) {
        self.ensure_rev(editor_id, doc_rev).entries.retain(|p, _| p.block != block);
    }

    fn invalidate_path(&mut self, editor_id: EntityId, doc_rev: u64, path: &TextPath) {
        if let Some(state) = self.editors.get_mut(&editor_id)
            && state.doc_rev == doc_rev
        {
            state.entries.remove(path);
        }
    }

    fn clear_editor(&mut self, editor_id: EntityId) {
        self.editors.remove(&editor_id);
    }

    fn editor_count(&self) -> usize {
        self.editors.len()
    }

    #[cfg(feature = "shot")]
    fn prune_invisible(&mut self, editor_id: EntityId, doc_rev: u64) {
        if let Some(state) = self.editors.get_mut(&editor_id) {
            if state.doc_rev != doc_rev {
                state.entries.clear();
                state.doc_rev = doc_rev;
            } else {
                state.entries.retain(|_, e| e.visible);
            }
        }
    }

    fn sync_scene(
        &mut self,
        editor_id: EntityId,
        doc_rev: u64,
        viewport: Bounds<Pixels>,
        scroll_top: gpui::ListOffset,
        mut row_span: impl FnMut(usize) -> Option<(Pixels, Pixels)>,
    ) {
        let state = self.ensure_rev(editor_id, doc_rev);
        state.viewport = viewport;
        state.scroll_top = Some(scroll_top);
        state.entries.retain(|path, entry| {
            let Some((cur_top, _)) = row_span(path.block) else {
                return false;
            };
            if let Some(prev_top) = entry.row_top {
                entry.bounds.origin.y += cur_top - prev_top;
            }
            entry.row_top = Some(cur_top);
            entry.visible = bounds_intersect(entry.bounds, viewport);
            true
        });
    }

    /// The records of `editor_id`, if they are of `doc_rev`.
    fn state(&self, editor_id: EntityId, doc_rev: u64) -> Option<&EditorPaintState> {
        self.editors.get(&editor_id).filter(|s| s.doc_rev == doc_rev)
    }

    fn frame_snapshot(
        &self,
        editor_id: EntityId,
        doc_rev: u64,
    ) -> (Bounds<Pixels>, Option<gpui::ListOffset>, Vec<(TextPath, bool, bool, Bounds<Pixels>)>) {
        let Some(state) = self.state(editor_id, doc_rev) else {
            return (Bounds::default(), None, Vec::new());
        };
        (state.viewport, state.scroll_top, self.snapshot(editor_id, doc_rev))
    }

    fn bounds(&self, editor_id: EntityId, doc_rev: u64, path: &TextPath) -> Option<Bounds<Pixels>> {
        self.state(editor_id, doc_rev)?.entries.get(path).filter(|e| e.visible).map(|e| e.bounds)
    }

    fn snapshot(&self, editor_id: EntityId, doc_rev: u64) -> Vec<(TextPath, bool, bool, Bounds<Pixels>)> {
        let Some(state) = self.state(editor_id, doc_rev) else {
            return Vec::new();
        };
        let mut out: Vec<(TextPath, bool, bool, Bounds<Pixels>)> = state
            .entries
            .iter()
            .filter(|(_, entry)| entry.visible)
            .map(|(path, entry)| (path.clone(), entry.painted, entry.exact, entry.bounds))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn resolution_snapshot(
        &self,
        editor_id: EntityId,
        doc_rev: u64,
    ) -> Vec<(TextPath, bool, bool, (i32, i32), Option<(i32, i32)>)> {
        let Some(state) = self.state(editor_id, doc_rev) else {
            return Vec::new();
        };
        let mut out: Vec<(TextPath, bool, bool, (i32, i32), Option<(i32, i32)>)> = state
            .entries
            .iter()
            .filter(|(_, entry)| entry.visible)
            .map(|(path, entry)| {
                (path.clone(), entry.painted, entry.exact, entry.displayed_dev, entry.bitmap_px)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn pictures_for(&self, editor_id: EntityId, doc_rev: u64, paths: &BTreeSet<TextPath>) -> Vec<DiagramPicture> {
        let Some(state) = self.state(editor_id, doc_rev) else {
            return Vec::new();
        };
        paths
            .iter()
            .filter_map(|p| state.entries.get(p).filter(|e| e.visible).and_then(|e| e.picture.clone()))
            .collect()
    }

    #[cfg(feature = "shot")]
    fn clear_all(&mut self) {
        self.editors.clear();
    }
}

thread_local! {
    pub(super) static STORE: RefCell<Store> = RefCell::new(Store::default());
    /// Diagram paint records, scoped by editor entity and document revision (script/test only).
    #[cfg(any(feature = "shot", test))]
    static PAINT_STATE: RefCell<PaintTracker> = RefCell::new(PaintTracker::default());
}

#[cfg(feature = "shot")]
pub(crate) fn begin_row_render(editor_id: EntityId, doc_rev: u64, block: usize) {
    PAINT_STATE.with(|s| s.borrow_mut().begin_row_render(editor_id, doc_rev, block));
}

#[cfg(feature = "shot")]
pub(crate) fn prune_invisible_paint_state(editor_id: EntityId, doc_rev: u64) {
    PAINT_STATE.with(|s| s.borrow_mut().prune_invisible(editor_id, doc_rev));
}

#[cfg(any(feature = "shot", test))]
pub(crate) fn invalidate_paint_path(editor_id: EntityId, doc_rev: u64, path: &TextPath) {
    PAINT_STATE.with(|s| s.borrow_mut().invalidate_path(editor_id, doc_rev, path));
}

#[cfg(feature = "shot")]
pub(crate) fn clear_editor_paint_state(editor_id: EntityId) {
    PAINT_STATE.with(|s| s.borrow_mut().clear_editor(editor_id));
}

#[cfg(feature = "shot")]
pub(crate) fn tracked_editor_count() -> usize {
    PAINT_STATE.with(|s| s.borrow().editor_count())
}

#[cfg(feature = "shot")]
pub(crate) fn sync_paint_state(editor_id: EntityId, doc_rev: u64, list: &gpui::ListState) {
    let viewport = list.viewport_bounds();
    let scroll_top = list.logical_scroll_top();
    PAINT_STATE.with(|s| {
        s.borrow_mut()
            .sync_scene(editor_id, doc_rev, viewport, scroll_top, |ix| list.item_span(ix))
    });
}

#[cfg(feature = "shot")]
pub(crate) fn frame_bounds(editor_id: EntityId, doc_rev: u64, path: &TextPath) -> Option<Bounds<Pixels>> {
    PAINT_STATE.with(|s| s.borrow().bounds(editor_id, doc_rev, path))
}

pub fn stats() -> Stats {
    STORE.with(|s| {
        let s = s.borrow();
        Stats {
            #[cfg(feature = "shot")]
            thrash: s.compile_thrash + s.bitmaps.thrash_count(),
            ..s.stats
        }
    })
}

pub(crate) fn begin_paint_frame(screen_sig: u64) {
    STORE.with(|s| s.borrow_mut().begin_paint_frame(screen_sig));
}

pub(crate) fn set_defer_raster(defer: bool) {
    STORE.with(|s| s.borrow_mut().defer_raster = defer);
}

pub(crate) fn finish_paint_frame(
    editor_id: EntityId,
    doc_rev: u64,
    visible_rows: std::ops::Range<usize>,
    preview_visible_rows: Option<std::ops::Range<usize>>,
    cx: &mut App,
) {
    let evicted = STORE.with(|s| {
        let mut s = s.borrow_mut();
        if s.row_doc_rev.get(&editor_id).copied() != Some(doc_rev) {
            s.row_diagrams.retain(|&(ed, preview, _), _| ed != editor_id || preview);
            s.row_doc_rev.insert(editor_id, doc_rev);
        }
        let mut mark_range = |preview: bool, range: std::ops::Range<usize>| {
            for block in range {
                let Some(entries) = s.row_diagrams.get(&(editor_id, preview, block)).cloned() else {
                    continue;
                };
                for (ck, pic, rkey) in entries {
                    s.mark_compiled_painted(&ck);
                    s.bitmaps.mark_painted(&pic, &rkey);
                }
            }
        };
        mark_range(false, visible_rows);
        if let Some(pv_rows) = preview_visible_rows {
            mark_range(true, pv_rows);
        } else {
            s.row_diagrams.retain(|&(ed, preview, _), _| ed != editor_id || !preview);
        }
        s.trim_compiled();
        let mut evicted = Vec::new();
        let Store { bitmaps, raster_queue, .. } = &mut *s;
        bitmaps.trim("diagram_bitmaps", None, |(pic, _)| raster_queue.contains(pic), |img| evicted.push(img));
        evicted
    });
    if !evicted.is_empty() {
        cx.defer(move |cx| {
            for image in evicted {
                cx.drop_image(image, None);
            }
        });
    }
}

pub(crate) fn finish_peek_paint_frame(
    peek_id: EntityId,
    preview_visible_rows: Option<std::ops::Range<usize>>,
    cx: &mut App,
) {
    let evicted = STORE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(pv_rows) = preview_visible_rows {
            for block in pv_rows {
                let Some(entries) = s.row_diagrams.get(&(peek_id, true, block)).cloned() else {
                    continue;
                };
                for (ck, pic, rkey) in entries {
                    s.mark_compiled_painted(&ck);
                    s.bitmaps.mark_painted(&pic, &rkey);
                }
            }
        } else {
            s.row_diagrams.retain(|&(ed, preview, _), _| ed != peek_id || !preview);
        }
        s.trim_compiled();
        let mut evicted = Vec::new();
        let Store { bitmaps, raster_queue, .. } = &mut *s;
        bitmaps.trim("diagram_bitmaps", None, |(pic, _)| raster_queue.contains(pic), |img| evicted.push(img));
        evicted
    });
    if !evicted.is_empty() {
        cx.defer(move |cx| {
            for image in evicted {
                cx.drop_image(image, None);
            }
        });
    }
}

pub(crate) fn clear_editor_diagrams(editor_id: EntityId) {
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        s.row_doc_rev.remove(&editor_id);
        s.row_diagrams.retain(|&(ed, _, _), _| ed != editor_id);
        s.host_widths.retain(|&(ed, _), _| ed != editor_id);
        s.inline_zooms.retain(|(ed, _), _| *ed != editor_id);
        s.inline_zoom_gen = s.inline_zoom_gen.wrapping_add(1);
        s.inline_scrolls.retain(|(ed, _), _| *ed != editor_id);
    });
}

pub(crate) fn snapshot_known_sizes() -> Vec<(u64, usize, f32, f32)> {
    STORE.with(|s| s.borrow().last_sizes.snapshot_sorted())
}

pub(crate) fn seed_known_sizes(entries: &[(u64, usize, f32, f32)]) {
    STORE.with(|s| s.borrow_mut().last_sizes.seed_missing(entries));
}

pub(crate) fn pending_count() -> usize {
    STORE.with(|s| s.borrow().compiling.len() + s.borrow().raster_queue.len())
}

/// Forgets every drawing, so that the next frame starts compiling again.
#[cfg(all(test, feature = "shot"))]
pub(crate) fn forget_all_for_test() {
    STORE.with(|s| *s.borrow_mut() = Store::default());
}

#[cfg(all(test, feature = "shot"))]
pub(crate) fn is_compiling_for_test() -> bool {
    STORE.with(|s| !s.borrow().compiling.is_empty())
}

#[cfg(all(test, feature = "shot"))]
pub(crate) fn inline_zoom_gen_for_test() -> u64 {
    STORE.with(|s| s.borrow().inline_zoom_gen)
}

/// Drops any in-flight diagram fade-in overlays so a diagram that finished
/// during startup settle paints at full opacity on the first presented frame.
pub(crate) fn clear_active_fades() {
    STORE.with(|s| s.borrow_mut().fades.entries.clear());
}

#[cfg(feature = "shot")]
pub(crate) fn is_fading_paths(editor_id: EntityId, doc_rev: u64, paths: &BTreeSet<TextPath>) -> bool {
    let pics = PAINT_STATE.with(|s| s.borrow().pictures_for(editor_id, doc_rev, paths));
    if pics.is_empty() {
        return false;
    }
    STORE.with(|s| {
        s.borrow_mut()
            .fades
            .has_active_for(&pics, Instant::now(), crate::shell_style::motion::BASE)
    })
}

#[cfg(feature = "shot")]
pub(crate) fn clear_paint_state() {
    PAINT_STATE.with(|s| s.borrow_mut().clear_all());
}

#[cfg(feature = "shot")]
pub(crate) fn paint_frame_snapshot(
    editor_id: EntityId,
    doc_rev: u64,
) -> (Bounds<Pixels>, Option<gpui::ListOffset>, Vec<(TextPath, bool, bool, Bounds<Pixels>)>) {
    PAINT_STATE.with(|s| s.borrow().frame_snapshot(editor_id, doc_rev))
}

#[cfg(feature = "shot")]
pub(crate) fn paint_resolution_snapshot(
    editor_id: EntityId,
    doc_rev: u64,
) -> Vec<(TextPath, bool, bool, (i32, i32), Option<(i32, i32)>)> {
    PAINT_STATE.with(|s| s.borrow().resolution_snapshot(editor_id, doc_rev))
}

#[cfg(any(feature = "shot", test))]
pub(super) fn record_paint_state(
    target: Option<(EntityId, u64, &TextPath)>,
    bounds: Bounds<Pixels>,
    painted: bool,
    exact: bool,
    displayed_dev: (i32, i32),
    bitmap_px: Option<(i32, i32)>,
    picture: Option<DiagramPicture>,
) {
    if let Some((editor_id, doc_rev, path)) = target {
        PAINT_STATE.with(|s| {
            s.borrow_mut().record(
                editor_id,
                doc_rev,
                path.clone(),
                DiagramPaint {
                    bounds,
                    row_top: None,
                    visible: true,
                    painted,
                    exact,
                    displayed_dev,
                    bitmap_px,
                    picture,
                },
            );
        });
    }
}

#[cfg(not(any(feature = "shot", test)))]
pub(super) fn record_paint_state(
    _target: Option<(EntityId, u64, &TextPath)>,
    _bounds: Bounds<Pixels>,
    _painted: bool,
    _exact: bool,
    _displayed_dev: (i32, i32),
    _bitmap_px: Option<(i32, i32)>,
    _picture: Option<DiagramPicture>,
) {}

#[cfg(test)]
enum Lookup {
    NotDiagram,
    Ready(Outcome),
    Pending {
        text: String,
        known_size: Option<(f32, f32)>,
    },
}

struct CompiledData {
    svg: Arc<str>,
    width: f32,
    height: f32,
    view_box: [f32; 4],
}

struct CompileJobResult {
    outcome: Result<CompiledData, String>,
    compile_us: u64,
    raster: Option<(RasterKey, Result<Arc<RenderImage>, String>, u64)>,
}

/// Puts a compiled diagram of this natural size into the store, as if a compile had ended.
#[cfg(test)]
pub(crate) fn seed_compiled_for_test(key: CompileKey, raw: &str, width: f32, height: f32) {
    STORE.with(|s| {
        s.borrow_mut().record_compile(
            key,
            raw.into(),
            None,
            CompileJobResult {
                outcome: Ok(CompiledData {
                    svg: format!("<svg viewBox=\"0 0 {width} {height}\"></svg>").into(),
                    width,
                    height,
                    view_box: [0.0, 0.0, width, height],
                }),
                compile_us: 0,
                raster: None,
            },
            false,
        );
    });
}

#[cfg(test)]
fn lookup_compiled(raw: &str, font_px: f32, max_width: f32) -> Lookup {
    let key = CompileKey::new(raw, crate::theme::current(), font_px, max_width);
    let text = match known_or_text(key, raw) {
        None => return Lookup::NotDiagram,
        Some(Ok(outcome)) => return Lookup::Ready(outcome),
        Some(Err(text)) => text,
    };
    let known_size = STORE.with(|s| s.borrow().last_sizes.peek(&(key.source, key.len)));
    Lookup::Pending { text, known_size }
}

/// Non-blocking in-memory lookup for the full-window viewer. Prefers an exact
/// key match, then reuses any already-compiled drawing of the same source,
/// theme, and font size (for example a list-nested diagram compiled at a
/// narrower column width).
pub(super) fn lookup_any_compiled(raw: &str, font_px: f32, max_width: f32) -> Option<Rc<Compiled>> {
    let theme = crate::theme::current();
    let exact = CompileKey::new(raw, theme, font_px, max_width);
    STORE.with(|s| {
        let s = s.borrow();
        if let Some(Outcome::Drawn(c)) = s.outcome(&exact, raw) {
            return Some(c.clone());
        }
        s.compiled.iter().find_map(|(k, entry)| {
            if k.dark == exact.dark && k.font_centi == exact.font_centi && entry.raw.as_ref() == raw {
                if let Outcome::Drawn(c) = &entry.outcome {
                    return Some(c.clone());
                }
            }
            None
        })
    })
}

fn reserved_size_differs(
    reserved: (f32, f32),
    loaded: (f32, f32),
    fit_inputs: FitInputs,
    explicit_zoom: Option<f32>,
    page_scale: f32,
) -> bool {
    let (box_w, box_h) = final_diagram_box(loaded.0, loaded.1, fit_inputs, explicit_zoom, page_scale);
    (reserved.0 - box_w).abs() > 0.5 || (reserved.1 - box_h).abs() > 0.5
}

fn compile_on_bg(
    key: CompileKey,
    text: &str,
    theme: crate::theme::Theme,
    font_px: f32,
    inner_w: f32,
) -> CompileJobResult {
    let job = |outcome, compile_us| CompileJobResult { outcome, compile_us, raster: None };
    let t0 = Instant::now();
    let options = diagram::options_json(
        font_px,
        inner_w,
        &format!("folio-diagram-{:x}-", key.source),
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64);
    match ondine_compiler::render(text, &options, now) {
        Ok(r) => {
            let svg_str = diagram::resolve_svg(
                &r.svg,
                &diagram::ThemeVars::for_theme(theme),
                font_px,
            );
            let (w, h) = (r.width as f32, r.height as f32);
            let view_box = diagram::view_box(&svg_str).unwrap_or([0.0, 0.0, w, h]);
            let compile_us = t0.elapsed().as_micros() as u64;
            job(Ok(CompiledData { svg: svg_str.into(), width: w, height: h, view_box }), compile_us)
        }
        Err(e) => job(Err(diagram::error_message(&e.message)), t0.elapsed().as_micros() as u64),
    }
}

/// Starts compiling `raw` and pre-rasterising it at the target display size
/// off the UI thread, deduplicated by `key`.
pub(super) fn request_compile(
    key: CompileKey,
    raw: Arc<str>,
    text: String,
    theme: crate::theme::Theme,
    fit_inputs: FitInputs,
    reserved: Option<(f32, f32)>,
    owner: Option<DiagramOwner>,
    page_scale: f32,
    waiter: Waiter,
    window: &Window,
    cx: &mut App,
) {
    let compile_waiter = CompileWaiter { waiter, reserved, fit: fit_inputs, owner, page_scale };
    let start = STORE.with(|s| {
        let mut s = s.borrow_mut();
        if s.hit(&key, &raw).is_some() {
            return None;
        }
        if let Some(waiters) = s.compiling.get_mut(&key) {
            if let Some(existing) = waiters.iter_mut().find(|w| w.waiter.same(&compile_waiter.waiter)) {
                existing.reserved = compile_waiter.reserved;
                existing.fit = compile_waiter.fit;
                existing.owner = compile_waiter.owner;
                existing.page_scale = compile_waiter.page_scale;
            } else {
                waiters.push(compile_waiter);
            }
            return None;
        }
        s.note_compile_miss(&key);
        s.compiling.insert(key, vec![compile_waiter]);
        s.next_id += 1;
        Some(s.next_id)
    });
    let Some(id) = start else { return };

    let renderer = cx.svg_renderer();
    let sf = window.scale_factor();
    let job = cx.background_executor().spawn(async move {
        let mut job = compile_on_bg(key, &text, theme, fit_inputs.font_px, fit_inputs.inner_w);
        if let Ok(data) = &job.outcome {
            let fit = fit_inputs.fit(data.width, data.height);
            let max_logical = clamp_diagram_raster_w(fit.frame_w, fit.frame_h, sf, MAX_DIAGRAM_PX);
            let rkey = RasterKey::new(id, inline_crop(data.view_box, fit), max_logical, sf);
            let (r_res, raster_us) = rasterize(&renderer, &data.svg, rkey);
            job.raster = Some((rkey, r_res, raster_us));
        }
        job
    });
    cx.spawn(async move |cx| {
        let result = job.await;
        cx.update(|cx| finish_compile(key, raw, id, result, cx));
    })
    .detach();
}

fn finish_compile(key: CompileKey, raw: Arc<str>, id: u64, mut job: CompileJobResult, cx: &mut App) {
    let picture = DiagramPicture { source: raw.clone(), fingerprint: key.source, dark: key.dark };
    let motion_enabled = crate::motion::enabled(cx);
    let (raster, compile_us) = (job.raster.take(), job.compile_us);
    let (waiters, fit_dims, evicted) = STORE.with(|s| {
        let mut s = s.borrow_mut();
        let waiters = s.compiling.remove(&key).unwrap_or_default();
        let pinned = !waiters.is_empty();
        let fit_dims = match s.record_compile(key, raw, Some(id), job, pinned) {
            Outcome::Drawn(c) => Some((c.width, c.height)),
            Outcome::Failed(_) => None,
        };
        let any_inline = waiters.iter().any(|w| w.waiter.is_inline());
        let mut evicted = Vec::new();
        if let Some((rkey, r_res, raster_us)) = raster {
            s.stats.rasters_started += 1;
            evicted = s.record_raster(&picture, rkey, r_res, raster_us, any_inline, pinned, motion_enabled).1;
            if crate::trace::enabled() {
                crate::log(&format!(
                    "TRACE diagram_compile key={:016x} compile_us={} raster_us={} px_w={}",
                    key.source, compile_us, raster_us, rkey.px_w
                ));
            }
        } else if crate::trace::enabled() {
            crate::log(&format!(
                "TRACE diagram_compile key={:016x} compile_us={} failed",
                key.source, compile_us
            ));
        }
        let waiters: Vec<(CompileWaiter, Option<f32>)> = waiters
            .into_iter()
            .map(|cw| {
                let live_zoom = cw
                    .owner
                    .and_then(|o| s.inline_zooms.get(&(o.editor_id, o.block_id)).copied());
                (cw, live_zoom)
            })
            .collect();
        (waiters, fit_dims, evicted)
    });
    if !evicted.is_empty() {
        cx.defer(move |cx| {
            for image in evicted {
                cx.drop_image(image, None);
            }
        });
    }
    for (cw, live_zoom) in waiters {
        let same_size = fit_dims.is_some_and(|dims| {
            cw.reserved
                .is_some_and(|r| !reserved_size_differs(r, dims, cw.fit, live_zoom, cw.page_scale))
        });
        if same_size {
            cw.waiter.wake_paint(cx);
        } else {
            cw.waiter.wake_remeasure(cx);
        }
    }
}

#[cfg(any(feature = "shot", test))]
pub(crate) fn format_diagram_info(outcome: &Outcome, font_px: f32, inner_w: f32, vh: f32) -> String {
    match outcome {
        Outcome::Drawn(c) => {
            let f = diagram::fit(c.width, c.height, inner_w, vh, font_px);
            let s = stats();
            format!(
                "natural {:.0}x{:.0} drawn {:.0}x{:.0} scale {:.3} clipped {} font {:.1}px text>= {:.1}px cap {:.0} compiles {} rasters {}/{}",
                c.width,
                c.height,
                f.frame_w,
                f.frame_h,
                f.scale,
                if f.clip_y || f.clip_x {
                    format!("yes{}{}", if f.clip_y { " bottom" } else { "" }, if f.clip_x { " right" } else { "" })
                } else {
                    "no".into()
                },
                font_px,
                font_px * f.scale,
                diagram::cap_height(vh),
                s.compiles,
                s.rasters_done,
                s.rasters_started,
            )
        }
        Outcome::Failed(m) => format!("error {m:?}"),
    }
}

/// Inspects diagram `n` asynchronously so compilation stays off the UI thread (`diagram-info`).
#[cfg(feature = "shot")]
pub(crate) async fn diagram_info_async(
    source: Arc<str>,
    font_px: f32,
    inner_w: f32,
    vh: f32,
    theme: crate::theme::Theme,
    cx: &mut gpui::AsyncApp,
) -> Result<String, String> {
    let (key, text) = match cx.update(|_| {
        let key = CompileKey::new(&source, theme, font_px, inner_w);
        match known_or_text(key, &source) {
            None => Err("not a diagram".to_string()),
            Some(Ok(outcome)) => Ok(Err(format_diagram_info(&outcome, font_px, inner_w, vh))),
            Some(Err(text)) => Ok(Ok((key, text))),
        }
    })? {
        Ok(pair) => pair,
        Err(ready_str) => return Ok(ready_str),
    };

    let job = cx
        .background_executor()
        .spawn(async move { compile_on_bg(key, &text, theme, font_px, inner_w) })
        .await;

    Ok(cx.update(|_| {
        let outcome = STORE.with(|s| {
            let mut s = s.borrow_mut();
            match s.hit(&key, &source) {
                Some(hit) => hit,
                None => s.record_compile(key, source, None, job, false),
            }
        });
        format_diagram_info(&outcome, font_px, inner_w, vh)
    }))
}

/// The bitmap for `key`, or `None` while it is drawn off the UI thread
/// (`waiter` is notified when it is ready). Returns `(image, exact)` where
/// `exact` is true only when the exact requested bitmap is ready.
fn raster(compiled: &Compiled, key: RasterKey, waiter: Waiter, cx: &mut App) -> (Option<Arc<RenderImage>>, bool) {
    let picture = (compiled.picture.clone(), key.crop);
    let (image, exact, job) = STORE.with(|s| {
        let mut s = s.borrow_mut();
        s.mark_compiled_painted(&compiled.compile_key);
        if let Some((_, block)) = waiter.row {
            let entry = s.row_diagrams.entry((waiter.view, waiter.preview, block)).or_default();
            entry.retain(|(_, p, _)| p != &picture);
            entry.push((compiled.compile_key, picture.clone(), key));
        }
        if let Some(image) = s.bitmaps.exact(&picture, &key) {
            s.stats.raster_hits += 1;
            return (Some(image), true, None);
        }
        let stand_in = s.bitmaps.stand_in(&picture);
        if s.defer_raster && stand_in.is_some() {
            return (stand_in, false, None);
        }
        let job = if s.failed_rasters.contains(&key) {
            None
        } else {
            #[cfg(any(feature = "shot", test))]
            if !s.raster_queue.contains(&picture.0) {
                s.bitmaps.note_miss(&picture, &key, "diagram_bitmaps");
            }
            s.raster_queue.request(picture.0.clone(), key, || compiled.svg.clone(), |waiters| {
                if !waiters.iter().any(|w| w.same(&waiter)) {
                    waiters.push(waiter);
                }
            })
        };
        (stand_in, false, job)
    });
    if let Some(svg) = job {
        start_raster(picture.0, key, svg, cx);
    }
    (image, exact)
}

fn start_raster(picture: DiagramPicture, key: RasterKey, svg: Arc<str>, cx: &mut App) {
    STORE.with(|s| s.borrow_mut().stats.rasters_started += 1);
    let renderer = cx.svg_renderer();
    let job = cx.background_executor().spawn(async move { rasterize(&renderer, &svg, key) });
    cx.spawn(async move |cx| {
        let (result, raster_us) = job.await;
        cx.update(|cx| finish(picture, key, result, raster_us, cx));
    })
    .detach();
}

fn finish(
    picture: DiagramPicture,
    key: RasterKey,
    result: Result<Arc<RenderImage>, String>,
    raster_us: u64,
    cx: &mut App,
) {
    let motion_enabled = crate::motion::enabled(cx);
    let (waiters, next, evicted) = STORE.with(|s| {
        let mut s = s.borrow_mut();
        let (waiters, next) = s.raster_queue.finish(&picture);
        let any_inline = waiters.iter().any(Waiter::is_inline);
        let pin_pending = !waiters.is_empty();
        let (had_prior, evicted) = s.record_raster(&picture, key, result, raster_us, any_inline, pin_pending, motion_enabled);
        if crate::trace::enabled() {
            crate::log(&format!(
                "TRACE diagram_raster id={} raster_us={} px_w={} hit_prior={}",
                key.id, raster_us, key.px_w, had_prior
            ));
        }
        (waiters, next, evicted)
    });
    if !evicted.is_empty() {
        cx.defer(move |cx| {
            for image in evicted {
                cx.drop_image(image, None);
            }
        });
    }
    if let Some((key, svg)) = next {
        start_raster(picture, key, svg, cx);
    }
    for w in waiters {
        w.wake_paint(cx);
    }
}

/// Who draws again once a bitmap is ready: a row of the note's list (its
/// painted row is kept by the scroll layer until it is measured again), or
/// a view.
#[derive(Clone)]
pub(crate) struct Waiter {
    view: EntityId,
    row: Option<(WeakEntity<Editor>, usize)>,
    peek_row: Option<(WeakEntity<crate::linkpreview::NotePeek>, usize)>,
    preview: bool,
}

impl Waiter {
    fn view(window: &Window) -> Waiter {
        Waiter { view: window.current_view(), row: None, peek_row: None, preview: false }
    }

    pub(super) fn entity(view: EntityId) -> Waiter {
        Waiter { view, row: None, peek_row: None, preview: false }
    }

    pub(super) fn row(editor: &WeakEntity<Editor>, block: usize) -> Waiter {
        Waiter { view: editor.entity_id(), row: Some((editor.clone(), block)), peek_row: None, preview: false }
    }

    fn preview_row(editor: &WeakEntity<Editor>, block: usize) -> Waiter {
        Waiter { view: editor.entity_id(), row: Some((editor.clone(), block)), peek_row: None, preview: true }
    }

    fn peek_row(peek: &WeakEntity<crate::linkpreview::NotePeek>, block: usize) -> Waiter {
        Waiter { view: peek.entity_id(), row: None, peek_row: Some((peek.clone(), block)), preview: true }
    }

    fn is_inline(&self) -> bool {
        self.row.is_some() || self.peek_row.is_some()
    }

    fn same(&self, other: &Waiter) -> bool {
        self.view == other.view
            && self.preview == other.preview
            && self.row.as_ref().map(|r| r.1) == other.row.as_ref().map(|r| r.1)
            && self.peek_row.as_ref().map(|r| r.1) == other.peek_row.as_ref().map(|r| r.1)
    }

    fn wake_paint(self, cx: &mut App) {
        if let Some((peek, _)) = self.peek_row {
            let _ = peek.update(cx, |_, cx| cx.notify());
            return;
        }
        match self.row {
            Some((editor, _)) => {
                let _ = editor.update(cx, |_, cx| cx.notify());
            }
            None => cx.notify(self.view),
        }
    }

    pub(super) fn wake_remeasure(self, cx: &mut App) {
        if let Some((peek, block)) = self.peek_row {
            let _ = peek.update(cx, |pk, cx| pk.remeasure_block(block, cx));
            return;
        }
        match self.row {
            Some((editor, block)) => {
                let _ = editor.update(cx, |e, cx| {
                    e.note_height_row(block, true);
                    cx.notify();
                });
            }
            None => cx.notify(self.view),
        }
    }
}

/// Paints `compiled` (or its `crop`) into `image_bounds`, rasterised at the
/// device scale (`raster_w`: the bitmap's width in logical px times scale).
/// When `paint_placeholder` is true, paints a quiet theme paper surface while
/// waiting on rasterisation; when false (e.g. a viewer detail crop), leaves
/// what is underneath visible.
pub(super) fn paint_diagram(
    compiled: &Compiled,
    crop: Option<[f32; 4]>,
    image_bounds: Bounds<Pixels>,
    raster_w: f32,
    waiter: Waiter,
    fade: bool,
    paint_placeholder: bool,
    target: Option<(EntityId, u64, &TextPath)>,
    window: &mut Window,
    cx: &mut App,
) {
    let sf = window.scale_factor();
    let max_logical = if paint_placeholder {
        clamp_diagram_raster_w(raster_w, f32::from(image_bounds.size.height), sf, MAX_DIAGRAM_PX)
    } else {
        raster_w
    };
    let key = RasterKey::new(compiled.id, crop, max_logical, sf);
    let b = crate::images::snap_image_bounds(image_bounds, sf);
    let displayed_dev = (
        (f32::from(b.size.width) * sf).round() as i32,
        (f32::from(b.size.height) * sf).round() as i32,
    );
    let paper = crate::theme::palette().reading_paper;

    let (image, exact) = raster(compiled, key, waiter.clone(), cx);
    let Some(image) = image else {
        record_paint_state(target, b, false, false, displayed_dev, None, Some(compiled.picture.clone()));
        if paint_placeholder {
            window.paint_quad(gpui::fill(b, paper));
        }
        return;
    };
    let bmp_sz = image.size(0);
    record_paint_state(
        target,
        b,
        true,
        exact,
        displayed_dev,
        Some((bmp_sz.width.0, bmp_sz.height.0)),
        Some(compiled.picture.clone()),
    );
    let _ = window.paint_image(b, b, Corners::default(), image, 0, false);

    if fade {
        let motion_enabled = crate::motion::enabled(cx);
        let cover = STORE.with(|s| {
            s.borrow_mut().fades.cover_alpha(
                &compiled.picture,
                Instant::now(),
                crate::shell_style::motion::BASE,
                motion_enabled,
            )
        });
        if let Some(cover) = cover {
            window.paint_quad(gpui::fill(b, paper.opacity(cover)));
            window.request_animation_frame();
            window.on_next_frame(move |_, cx| {
                waiter.wake_paint(cx);
            });
        }
    }
}

// ---------------------------------------------------------------------------
// In the note
// ---------------------------------------------------------------------------

fn resolve_viewport_height(live_list_h: f32, prev_viewport_h: f32, window_h: Option<f32>) -> f32 {
    if live_list_h > 0.0 {
        live_list_h
    } else if prev_viewport_h > 0.0 {
        prev_viewport_h
    } else if let Some(wh) = window_h {
        (wh - crate::shell_style::ui_scale().topbar_h).max(0.0)
    } else {
        0.0
    }
}

/// The diagram's font size in a text of `size`, and its room in a card
/// `max_width` wide.
pub(super) fn diagram_metrics(size: Pixels, max_width: Pixels) -> (f32, f32) {
    let font_px = f32::from(size) * diagram::FONT_SHARE;
    let inner = f32::from(max_width) - 2.0 * (CARD_BORDER + HOST_PAD);
    (font_px, inner.max(40.0))
}

/// The editor and block that own a diagram's measured card width and inline zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DiagramOwner {
    pub editor_id: EntityId,
    pub block_id: BlockId,
}

/// Shared size of a rendered diagram frame, including horizontal scrollbar lane when zoomed wide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DiagramFrameSize {
    pub drawn_w: f32,
    pub drawn_h: f32,
    pub height: f32,
    pub hscroll: bool,
}

/// Shared decision for how a code block candidate is shown and sized as a diagram.
pub(crate) enum DiagramChoice {
    Source,
    SourceWithError(String),
    Pending {
        key: CompileKey,
        text: String,
        fit_inputs: FitInputs,
        frame: (f32, f32),
        page_scale: f32,
        owner: Option<DiagramOwner>,
    },
    Drawn {
        compiled: Rc<Compiled>,
        fit: diagram::Fit,
        explicit_zoom: Option<f32>,
        frame: DiagramFrameSize,
    },
}

pub(super) fn diagram_frame_size(
    compiled_w: f32,
    compiled_h: f32,
    fit: diagram::Fit,
    inner_w: f32,
    explicit_zoom: Option<f32>,
    page_scale: f32,
) -> DiagramFrameSize {
    let Some(scale) = explicit_zoom else {
        return DiagramFrameSize {
            drawn_w: fit.frame_w,
            drawn_h: fit.frame_h,
            height: fit.frame_h,
            hscroll: false,
        };
    };
    let drawn_w = (compiled_w * scale).max(1.0);
    let drawn_h = (compiled_h * scale).max(1.0);
    let hscroll = drawn_w > inner_w + 0.5;
    let lane = if hscroll {
        crate::rawdraw::hscroll::bar_sizes(page_scale).lane
    } else {
        0.0
    };
    DiagramFrameSize {
        drawn_w,
        drawn_h,
        height: drawn_h + lane,
        hscroll,
    }
}

pub(super) fn diagram_frame_size_for(
    compiled_w: f32,
    compiled_h: f32,
    fit_inputs: FitInputs,
    explicit_zoom: Option<f32>,
    page_scale: f32,
) -> (diagram::Fit, DiagramFrameSize) {
    let fit = fit_inputs.fit(compiled_w, compiled_h);
    let frame = diagram_frame_size(
        compiled_w,
        compiled_h,
        fit,
        fit_inputs.inner_w,
        explicit_zoom,
        page_scale,
    );
    (fit, frame)
}

/// Final frame `(box_w, total_h)` of a diagram, including inline zoom and
/// horizontal scrollbar lane when zoomed wider than `fit_inputs.inner_w`.
pub(super) fn final_diagram_box(
    compiled_w: f32,
    compiled_h: f32,
    fit_inputs: FitInputs,
    explicit_zoom: Option<f32>,
    page_scale: f32,
) -> (f32, f32) {
    let (_, frame) = diagram_frame_size_for(compiled_w, compiled_h, fit_inputs, explicit_zoom, page_scale);
    let box_w = if frame.hscroll { fit_inputs.inner_w.max(1.0) } else { frame.drawn_w };
    (box_w, frame.height)
}

/// Reserved placeholder `(width, height)` while compiling: uses `final_diagram_box`
/// when a prior natural size is known, otherwise `diagram::placeholder_size`.
pub(super) fn pending_diagram_frame_size(
    known: Option<(f32, f32)>,
    source: &str,
    fit_inputs: FitInputs,
    explicit_zoom: Option<f32>,
    page_scale: f32,
) -> (f32, f32) {
    match known {
        Some((w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => {
            final_diagram_box(w, h, fit_inputs, explicit_zoom, page_scale)
        }
        _ => diagram::placeholder_size(source, fit_inputs.inner_w, fit_inputs.viewport_h),
    }
}

/// One decision shared by drawing and height estimation for whether a code block
/// shows its source, source with error message, compiling placeholder, or drawn figure.
pub(crate) fn decide_diagram(
    raw: &str,
    parsed: Option<&CodeBlock>,
    source_open: bool,
    size: Pixels,
    max_width: Pixels,
    viewport_h: f32,
    page_scale: f32,
    owner: Option<DiagramOwner>,
    record_hit: bool,
) -> DiagramChoice {
    if source_open || !diagram::may_be_mermaid(raw) {
        return DiagramChoice::Source;
    }
    let card_w = owner.map_or(max_width, |o| {
        effective_card_width(max_width, measured_card_width(o.editor_id, o.block_id))
    });
    let (font_px, inner_w) = diagram_metrics(size, card_w);
    let fit_inputs = FitInputs { inner_w, viewport_h, font_px };
    let explicit_zoom = owner.and_then(|o| inline_zoom(o.editor_id, o.block_id));
    let key = CompileKey::new(raw, crate::theme::current(), font_px, inner_w);
    let cached = STORE.with(|s| {
        if record_hit {
            s.borrow_mut().hit(&key, raw)
        } else {
            s.borrow().outcome(&key, raw).cloned()
        }
    });
    if let Some(outcome) = cached {
        return match outcome {
            Outcome::Failed(msg) => {
                let msg = if msg == diagram::TOO_LONG {
                    marklore_core::i18n::t(diagram::TOO_LONG).to_string()
                } else {
                    msg
                };
                DiagramChoice::SourceWithError(msg)
            }
            Outcome::Drawn(compiled) => {
                let (fit, frame) = diagram_frame_size_for(
                    compiled.width,
                    compiled.height,
                    fit_inputs,
                    explicit_zoom,
                    page_scale,
                );
                DiagramChoice::Drawn {
                    compiled,
                    fit,
                    explicit_zoom,
                    frame,
                }
            }
        };
    }
    let owned_text;
    let text_str: &str = match parsed {
        Some(block) => {
            if !diagram::is_diagram(block) {
                return DiagramChoice::Source;
            }
            &block.text
        }
        None => match diagram::mermaid_source(raw) {
            Some(text) => {
                owned_text = text;
                &owned_text
            }
            None => return DiagramChoice::Source,
        },
    };
    if diagram::too_long(text_str) {
        if record_hit {
            STORE.with(|s| {
                s.borrow_mut()
                    .keep(key, raw.into(), Outcome::Failed(diagram::TOO_LONG.to_string()), true)
            });
        }
        return DiagramChoice::SourceWithError(marklore_core::i18n::t(diagram::TOO_LONG).to_string());
    }
    let known_size = STORE.with(|s| s.borrow().last_sizes.peek(&(key.source, key.len)));
    let frame = pending_diagram_frame_size(known_size, text_str, fit_inputs, explicit_zoom, page_scale);
    DiagramChoice::Pending {
        key,
        text: if record_hit { text_str.to_string() } else { String::new() },
        fit_inputs,
        frame,
        page_scale,
        owner,
    }
}

/// Drops cached measured card widths for `editor_id` after pane width or layout changes.
pub(crate) fn clear_editor_host_widths(editor_id: EntityId) {
    STORE.with(|s| {
        s.borrow_mut().host_widths.retain(|&(ed, _), _| ed != editor_id);
    });
}

fn clamp_column_width(max_width: Pixels, viewport_w: Pixels, read_gutter: bool) -> Pixels {
    if viewport_w <= px(0.0) {
        return max_width;
    }
    let gutter = if read_gutter {
        px(2.0 * crate::shell_style::layout::NOTE_PAD_X)
    } else {
        px(0.0)
    };
    let avail = (viewport_w - gutter).max(px(40.0));
    max_width.min(avail)
}

pub(super) fn effective_card_width(max_width: Pixels, measured: Option<Pixels>) -> Pixels {
    match measured {
        Some(w) if w > px(40.0) => max_width.min(w),
        _ => max_width,
    }
}

pub(super) fn measured_card_width(editor_id: EntityId, id: BlockId) -> Option<Pixels> {
    STORE.with(|s| s.borrow().host_widths.get(&(editor_id, id)).copied().map(px))
}

pub(super) fn record_host_width(editor_id: EntityId, id: BlockId, body_w: f32) -> bool {
    let card_w = (body_w + 2.0 * CARD_BORDER).round();
    if card_w <= 40.0 {
        return false;
    }
    STORE.with(|s| {
        let mut st = s.borrow_mut();
        let prev = st.host_widths.insert((editor_id, id), card_w);
        prev.is_none_or(|p| (p - card_w).abs() >= 1.0)
    })
}

impl Editor {
    pub(super) fn live_column_width(&self, max_width: Pixels) -> Pixels {
        clamp_column_width(max_width, px(self.live_list_width(None)), self.modes.is_read())
    }

    pub(crate) fn diagram_viewer_sig(&self, window: &Window) -> u64 {
        viewer::diagram_viewer_sig(self, window)
    }

    pub(crate) fn viewport_height(&self, window: Option<&Window>) -> f32 {
        // Prefer the current frame's laid-out list height (excluding topbar
        // and any debug/status banners), then the previous frame's list height,
        // and only then the window height minus the topbar.
        resolve_viewport_height(
            self.list_layout_h.get(),
            self.viewport_h,
            window.map(|w| f32::from(w.viewport_size().height)),
        )
    }

    /// A raw block drawn as a diagram: `Ok` with the drawing (or quiet
    /// reserved placeholder while compiling off-thread), or `Err` to draw it
    /// as source as before, with `Some` error line under it.
    pub(crate) fn render_diagram(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        kind: RawKind,
        source: &str,
        max_width: Pixels,
        window: &Window,
    ) -> Result<AnyElement, Option<String>> {
        if kind != RawKind::Code || !diagram::may_be_mermaid(source) {
            return Err(None);
        }
        let Some(block_id) = self.doc.node(path).and_then(Block::id) else {
            return Err(None);
        };
        let owner = DiagramOwner { editor_id: this.entity_id(), block_id };
        match decide_diagram(
            source,
            None,
            self.is_diagram_open(path),
            self.style.size,
            max_width,
            self.viewport_height(Some(window)),
            self.style.page_scale,
            Some(owner),
            true,
        ) {
            DiagramChoice::Source => Err(None),
            DiagramChoice::SourceWithError(message) => Err(Some(message)),
            DiagramChoice::Drawn { compiled, fit, explicit_zoom, frame } => {
                Ok(diagram_card(this, self.doc_rev(), path.clone(), block_id, compiled, fit, explicit_zoom, frame, &self.style, self.editable))
            }
            DiagramChoice::Pending { key, text, fit_inputs, frame, page_scale, owner } => {
                let (editor, block) = (this.downgrade(), path.block);
                let target = Some((this.entity_id(), self.doc_rev(), path.clone()));
                let copy_source = Some(text.clone());
                let waiter = move |_: &Window| Waiter::row(&editor, block);
                let frame = pending_frame(key, source.into(), text, frame, fit_inputs, owner, page_scale, waiter, target);
                let id = SharedString::from(format!("diagram-{}", zoom::path_key(path)));
                let card_id: gpui::ElementId = SharedString::from(format!("diagram-host-pending-{}", zoom::path_key(path))).into();
                Ok(host_card(card_id, Some(this.clone()), Some(path.clone()), Some(block_id), Some(self.doc_rev()), copy_source, None, None, frame.id(id), None, &self.style))
            }
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn diagram_info_inputs(&self, n: usize) -> Result<(Arc<str>, f32, f32, f32, crate::theme::Theme), String> {
        let path = self.diagram_paths().get(n.wrapping_sub(1)).cloned().ok_or_else(|| format!("no diagram {n}"))?;
        let Some(Block::Raw { source, .. }) = self.doc.node(&path) else { return Err("not a raw block".into()) };
        let col = self.column_width_for_list(self.live_list_width(None));
        let (font_px, inner_w) = diagram_metrics(self.style.size, self.live_column_width(px(col)));
        let vh = self.viewport_height(None);
        Ok((source.as_str().into(), font_px, inner_w, vh, crate::theme::current()))
    }

    /// Diagram blocks in document order, including blocks nested in lists,
    /// quotes, and unfolded details (`diagram-info 1` is the first).
    #[cfg(feature = "shot")]
    pub(crate) fn diagram_paths(&self) -> Vec<TextPath> {
        collect_diagram_paths(&self.doc.blocks)
    }

    /// The source, open for editing: the caret at its end.
    pub(crate) fn open_diagram_source(&mut self, path: &TextPath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || !self.is_diagram_block(path) {
            return;
        }
        #[cfg(any(feature = "shot", test))]
        invalidate_paint_path(cx.entity_id(), self.doc_rev(), path);
        let at = self.doc.flat(path).map_or(0, |f| f.text.len());
        window.focus(&self.focus, cx);
        self.set_diagram_open(Some(path.clone()));
        self.place(Caret { path: path.clone(), at }, false, cx);
    }

    pub(crate) fn diagram_should_open_viewer(&self, path: &TextPath, window: &Window) -> bool {
        if !self.editable {
            return true;
        }
        let Some(Block::Raw { source, .. }) = self.doc.node(path) else {
            return false;
        };
        let col = self.column_width_for_list(self.live_list_width(Some(window)));
        let (font_px, inner_w) = diagram_metrics(self.style.size, self.live_column_width(px(col)));
        lookup_any_compiled(source, font_px, inner_w)
            .is_some_and(|c| diagram::fit(c.width, c.height, inner_w, self.viewport_height(Some(window)), font_px).reduced())
    }

    pub(crate) fn open_diagram_viewer_compiled(&mut self, compiled: Rc<Compiled>, window: &mut Window, cx: &mut Context<Self>) {
        viewer::open_diagram_viewer_compiled(self, compiled, window, cx);
    }

    pub(crate) fn open_diagram_viewer(&mut self, path: &TextPath, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        viewer::open_diagram_viewer(self, path, window, cx)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn viewer_is_loading(&self) -> bool {
        self.diagram_viewer.as_ref().is_some_and(|v| v.state.borrow().compiled().is_none())
    }

    pub(crate) fn close_diagram_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        viewer::close_diagram_viewer(self, window, cx);
    }

    pub(crate) fn diagram_viewer_focus_handle(&self) -> Option<gpui::FocusHandle> {
        viewer::viewer_focus_handle(self)
    }

    /// The viewer's zoom (natural size = 1), its fit, and the bitmap width.
    #[cfg(feature = "shot")]
    pub(crate) fn viewer_state(&self, window: &Window) -> Option<String> {
        viewer::viewer_state(self, window)
    }

    /// Zoom to `z` (natural = 1), keeping the diagram point under `around`
    /// (window coordinates; `None`: the view's centre) where it is.
    #[cfg(feature = "shot")]
    pub(crate) fn viewer_zoom_to(&mut self, z: f32, around: Option<Point<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        viewer::viewer_zoom_to(self, z, around, window, cx);
    }

    #[cfg(feature = "shot")]
    pub(crate) fn viewer_reset(&mut self, window: &Window, cx: &mut Context<Self>) {
        viewer::viewer_reset(self, window, cx);
    }

    /// The full-window viewer (an `L3` layer over a scrim).
    pub(crate) fn render_diagram_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        viewer::render_diagram_viewer(self, window, cx)
    }
}

/// Who opens a diagram drawn where nothing is edited in the viewer.
#[derive(Clone)]
pub(crate) enum PreviewTarget {
    Editor(WeakEntity<Editor>),
    Peek(WeakEntity<crate::linkpreview::NotePeek>),
}

struct PreviewDiagramIds {
    pending_host: SharedString,
    frame: SharedString,
    host: SharedString,
    expand: SharedString,
    card: SharedString,
}

fn preview_diagram_ids(path: &TextPath) -> PreviewDiagramIds {
    let key = zoom::path_key(path);
    PreviewDiagramIds {
        pending_host: SharedString::from(format!("preview-diagram-host-pending-{key}")),
        frame: SharedString::from(format!("preview-diagram-{key}")),
        host: SharedString::from(format!("preview-diagram-host-{key}")),
        expand: SharedString::from(format!("preview-diagram-expand-{key}")),
        card: SharedString::from(format!("preview-diagram-card-{key}")),
    }
}

/// A diagram where nothing is edited: the same figure, without buttons.
/// `preview` opens it; `Err` has the message of one that cannot be drawn, and
/// none for a block that is no diagram.
pub(crate) fn render_static(
    kind: RawKind,
    source: &str,
    style: &crate::textblock::TextStyle,
    max_width: Pixels,
    viewport_h: f32,
    path: &TextPath,
    preview: Option<PreviewTarget>,
) -> Result<AnyElement, Option<String>> {
    if kind != RawKind::Code || !diagram::may_be_mermaid(source) {
        return Err(None);
    }
    let block_ix = path.block;
    let ids = preview_diagram_ids(path);
    let waiter_for = move |preview: &Option<PreviewTarget>, window: &Window| match preview {
        Some(PreviewTarget::Editor(ed)) => Waiter::preview_row(ed, block_ix),
        Some(PreviewTarget::Peek(pk)) => Waiter::peek_row(pk, block_ix),
        None => Waiter::view(window),
    };
    match decide_diagram(source, None, false, style.size, max_width, viewport_h, style.page_scale, None, true) {
        DiagramChoice::Source => Err(None),
        DiagramChoice::SourceWithError(message) => Err(Some(message)),
        DiagramChoice::Pending { key, text, fit_inputs, frame, page_scale, owner } => {
            let copy_source = Some(text.clone());
            let waiter = move |window: &Window| waiter_for(&preview, window);
            let frame = pending_frame(key, source.into(), text, frame, fit_inputs, owner, page_scale, waiter, None);
            let card_id: gpui::ElementId = ids.pending_host.into();
            Ok(host_card(card_id, None, None, None, None, copy_source, None, None, frame, None, style))
        }
        DiagramChoice::Drawn { compiled, fit, .. } => {
            let crop = inline_crop(compiled.view_box, fit);
            let compiled_paint = compiled.clone();
            let preview_paint = preview.clone();
            let copy_source = diagram::mermaid_source(source);
            let frame = figure_frame(fit, move |bounds, window, cx| {
                let waiter = waiter_for(&preview_paint, window);
                paint_diagram(&compiled_paint, crop, bounds, f32::from(bounds.size.width), waiter, false, true, None, window, cx);
            })
            .id(ids.frame);
            let Some(target) = preview.filter(|_| fit.reduced()) else {
                let card_id: gpui::ElementId = ids.host.into();
                return Ok(host_card(card_id, None, None, None, None, copy_source, None, None, frame, None, style));
            };
            let target_click = target.clone();
            let compiled_click = compiled.clone();
            let frame = frame
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| open_viewer_from_preview(&target_click, &compiled_click, window, cx));
            let expand = icon_button(ids.expand, Icon::FullScreen, move |window, cx| {
                open_viewer_from_preview(&target, &compiled, window, cx);
            });
            Ok(hover_card(ids.card, "preview-diagram-card", None, None, None, None, copy_source, None, None, frame, None, Some(expand.into_any_element()), style))
        }
    }
}

/// Closes the link preview and opens `compiled` in the viewer of the note
/// it was shown over.
fn open_viewer_from_preview(target: &PreviewTarget, compiled: &Rc<Compiled>, window: &mut Window, cx: &mut App) {
    let c = compiled.clone();
    match target {
        PreviewTarget::Editor(editor) => {
            if let Some(ed) = editor.upgrade() {
                ed.update(cx, |e, cx| {
                    e.dismiss_link_preview(true, cx);
                    e.open_diagram_viewer_compiled(c, window, cx);
                });
            }
        }
        PreviewTarget::Peek(peek) => {
            if let Some(pk) = peek.upgrade() {
                pk.update(cx, |p, cx| {
                    p.open_diagram_viewer(c, window, cx);
                });
            }
        }
    }
}

#[cfg(any(feature = "shot", test))]
fn collect_diagram_paths(entries: &[marklore_core::doc::Entry]) -> Vec<TextPath> {
    let mut out = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        collect_block_diagrams(&entry.block, &TextPath::top(i), &mut out);
    }
    out
}

#[cfg(any(feature = "shot", test))]
fn collect_block_diagrams(block: &Block, path: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::Raw { kind: RawKind::Code, source, .. }
            if diagram::may_be_mermaid(source) && diagram::mermaid_source(source).is_some() =>
        {
            out.push(path.clone());
        }
        Block::List { items, .. } => {
            for (item_ix, item) in items.iter().enumerate() {
                for (child_ix, child) in item.blocks.iter().enumerate() {
                    let mut next = path.clone();
                    next.steps.push(marklore_core::edit::Step::List(item_ix, child_ix));
                    collect_block_diagrams(child, &next, out);
                }
            }
        }
        Block::Quote(children) => {
            for (child_ix, child) in children.iter().enumerate() {
                let mut next = path.clone();
                next.steps.push(marklore_core::edit::Step::Quote(child_ix));
                collect_block_diagrams(child, &next, out);
            }
        }
        Block::Details { fold, children } if !fold.folded => {
            for (child_ix, child) in children.iter().enumerate().skip(1) {
                let mut next = path.clone();
                next.steps.push(marklore_core::edit::Step::Details(child_ix));
                collect_block_diagrams(child, &next, out);
            }
        }
        _ => {}
    }
}

/// Ondine's own SVG for a raw block at `font_px`, with Electron's options
/// (no size options, as `src/diagrams.js` passes them), and the same SVG
/// with the theme written in: for comparing with Electron's output.
#[cfg(feature = "shot")]
pub(crate) fn electron_svgs(raw: &str, font_px: f32) -> Result<(String, String), String> {
    let text = diagram::mermaid_source(raw).ok_or("not a diagram")?;
    let options = format!("{{\"autoDirection\":false,\"idPrefix\":\"p-\",\"limit\":50000,\"fontSize\":{font_px},\"padding\":8}}");
    let r = ondine_compiler::render(&text, &options, 0.0).map_err(|e| e.message)?;
    let resolved = diagram::resolve_svg(&r.svg, &diagram::ThemeVars::for_theme(crate::theme::current()), font_px);
    Ok((r.svg, resolved))
}

#[cfg(test)]
mod tests {
    use super::viewer::{ZoomAnim, sample_zoom_anim, step_zoom_state};
    use super::zoom::{
        ZOOM_MAX, ZOOM_MIN, can_zoom_in, can_zoom_out, diagram_takes_scroll, format_zoom_pct,
        step_zoom_in, step_zoom_out,
    };
    use super::*;
    use gpui::point;

    #[test]
    fn bounded_sizes_never_exceeds_compile_entries_and_evicts_oldest() {
        let mut sizes = BoundedSizes::new(COMPILE_ENTRIES);
        for i in 0..(COMPILE_ENTRIES + 40) {
            sizes.insert((i as u64, i), (100.0 + i as f32, 80.0));
        }
        assert_eq!(sizes.len(), COMPILE_ENTRIES);
        assert_eq!(sizes.peek(&(0, 0)), None);
        assert_eq!(sizes.peek(&(39, 39)), None);
        assert_eq!(sizes.peek(&(40, 40)), Some((140.0, 80.0)));
        assert_eq!(sizes.peek(&(COMPILE_ENTRIES as u64 + 39, COMPILE_ENTRIES + 39)), Some((100.0 + (COMPILE_ENTRIES + 39) as f32, 80.0)));
    }

    #[test]
    fn fade_tracker_registers_and_expires_without_repaint() {
        let mut tracker = FadeTracker::default();
        let dur = crate::shell_style::motion::BASE;
        let t0 = Instant::now();
        let pic = DiagramPicture { source: "graph TD\nA-->B".into(), fingerprint: 1, dark: false };

        tracker.start(pic.clone(), t0, dur);
        assert!(tracker.has_active(t0, dur));
        let mid = t0 + std::time::Duration::new(0, (dur.as_nanos() / 2) as u32);
        let alpha = tracker.cover_alpha(&pic, mid, dur, true).unwrap();
        assert!(alpha > 0.0 && alpha < 1.0);
        assert!(tracker.has_active(mid, dur));

        // Even if the row never paints again, checking at/after expiry prunes it.
        let end = t0 + dur;
        assert!(!tracker.has_active(end, dur));
        assert!(tracker.entries.is_empty());
    }

    #[test]
    fn fade_tracker_skips_when_motion_disabled() {
        let mut tracker = FadeTracker::default();
        let dur = crate::shell_style::motion::BASE;
        let t0 = Instant::now();
        let pic = DiagramPicture { source: "graph TD\nA-->C".into(), fingerprint: 2, dark: true };

        tracker.start(pic.clone(), t0, dur);
        assert_eq!(tracker.cover_alpha(&pic, t0, dur, false), None);
        assert!(!tracker.has_active(t0, dur));
    }

    #[test]
    fn should_register_fade_requires_inline_first_paint_and_motion() {
        assert!(should_register_fade(false, true, true));
        assert!(!should_register_fade(true, true, true));
        assert!(!should_register_fade(false, false, true));
        assert!(!should_register_fade(false, true, false));
    }

    #[test]
    fn paint_tracker_isolates_editors_revisions_and_nested_paths() {
        let mut tracker = PaintTracker::default();
        let e1 = EntityId::from(1u64);
        let e2 = EntityId::from(2u64);
        let b_a = Bounds { origin: point(px(0.0), px(100.0)), size: size(px(300.0), px(200.0)) };
        let b_b = Bounds { origin: point(px(0.0), px(900.0)), size: size(px(300.0), px(200.0)) };
        let p_top = TextPath::top(12);
        let p_nested = TextPath { block: 12, steps: vec![marklore_core::edit::Step::List(0, 1)], cell: None };

        tracker.record(
            e1,
            1,
            p_top.clone(),
            DiagramPaint { bounds: b_a, row_top: None, visible: true, painted: true, exact: true, displayed_dev: (0, 0), bitmap_px: None, picture: None },
        );
        tracker.record(
            e1,
            1,
            p_nested.clone(),
            DiagramPaint { bounds: b_b, row_top: None, visible: true, painted: false, exact: false, displayed_dev: (0, 0), bitmap_px: None, picture: None },
        );

        // Another editor or a newer doc_rev must not see stale paint records.
        assert_eq!(tracker.snapshot(e2, 1).len(), 0);
        assert_eq!(tracker.bounds(e2, 1, &p_top), None);
        assert_eq!(tracker.snapshot(e1, 2).len(), 0);
        assert_eq!(tracker.snapshot(e1, 1).len(), 2);

        // Recording at a newer doc_rev drops prior revision records for that editor.
        tracker.record(
            e1,
            2,
            p_top.clone(),
            DiagramPaint { bounds: b_b, row_top: None, visible: true, painted: true, exact: false, displayed_dev: (0, 0), bitmap_px: None, picture: None },
        );
        assert_eq!(tracker.snapshot(e1, 1).len(), 0);
        assert_eq!(tracker.resolution_snapshot(e1, 2), vec![(p_top.clone(), true, false, (0, 0), None)]);
        assert_eq!(tracker.snapshot(e1, 2), vec![(p_top, true, false, b_b)]);
    }

    #[test]
    fn waiter_entity_and_row_do_not_require_window() {
        let id = EntityId::from(42u64);
        let w = Waiter::entity(id);
        assert_eq!(w.view, id);
        assert!(!w.is_inline());
        assert!(w.same(&Waiter::entity(id)));
    }

    #[test]
    fn paint_tracker_invalidates_replaced_canvas_and_tracks_retained_row_scrolling() {
        let mut tracker = PaintTracker::default();
        let ed = EntityId::from(10u64);
        let p = TextPath::top(3);
        let vp = Bounds { origin: point(px(0.0), px(40.0)), size: size(px(800.0), px(400.0)) };
        let b = Bounds { origin: point(px(20.0), px(100.0)), size: size(px(300.0), px(150.0)) };
        let scroll = gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) };

        tracker.record(ed, 1, p.clone(), DiagramPaint { bounds: b, row_top: None, visible: true, painted: true, exact: true, displayed_dev: (0, 0), bitmap_px: None, picture: None });
        // Initial scene sync anchors row_top without shifting bounds.
        tracker.sync_scene(ed, 1, vp, scroll, |ix| (ix == 3).then_some((px(80.0), px(200.0))));
        assert_eq!(tracker.snapshot(ed, 1), vec![(p.clone(), true, true, b)]);

        // Retained row scrolls off-screen below viewport: hidden from snapshot/bounds, but retained across scroll.
        tracker.sync_scene(ed, 1, vp, scroll, |ix| (ix == 3).then_some((px(460.0), px(200.0))));
        assert!(tracker.snapshot(ed, 1).is_empty());
        assert_eq!(tracker.bounds(ed, 1, &p), None);

        // Scrolling back into viewport restores live shifted bounds.
        tracker.sync_scene(ed, 1, vp, scroll, |ix| (ix == 3).then_some((px(120.0), px(200.0))));
        let shifted = Bounds { origin: point(px(20.0), px(140.0)), size: size(px(300.0), px(150.0)) };
        assert_eq!(tracker.snapshot(ed, 1), vec![(p.clone(), true, true, shifted)]);
        assert_eq!(tracker.bounds(ed, 1, &p), Some(shifted));

        // Re-rendering the row (e.g. caret entered diagram -> source) clears stale paint record even at same doc_rev.
        tracker.begin_row_render(ed, 1, 3);
        assert!(tracker.snapshot(ed, 1).is_empty());
        assert_eq!(tracker.bounds(ed, 1, &p), None);
    }

    #[test]
    fn reserved_size_differs_triggers_remeasure_when_compiled_size_differs_from_estimate() {
        let fit_inputs = FitInputs { inner_w: 600.0, viewport_h: 700.0, font_px: 12.8 };
        let estimate = pending_diagram_frame_size(None, "flowchart TD\nA-->B", fit_inputs, None, 1.0);
        let tall_loaded = (420.0, 540.0);
        let expected_fit = diagram::fit(tall_loaded.0, tall_loaded.1, fit_inputs.inner_w, fit_inputs.viewport_h, fit_inputs.font_px);

        // Estimate differs significantly from the compiled tall dimensions -> must remeasure.
        assert!(reserved_size_differs(estimate, tall_loaded, fit_inputs, None, 1.0));
        // Once reserved matches the fitted compiled size within 0.5 px -> no remeasure needed.
        assert!(!reserved_size_differs((expected_fit.frame_w, expected_fit.frame_h), tall_loaded, fit_inputs, None, 1.0));

        // Explicit 2x zoom with horizontal scrollbar lane: placeholder and completion
        // check both use final_diagram_box, not auto-fit dimensions.
        let zoom_box = pending_diagram_frame_size(Some(tall_loaded), "flowchart TD\nA-->B", fit_inputs, Some(2.0), 1.0);
        let expected_lane = crate::rawdraw::hscroll::bar_sizes(1.0).lane;
        assert!((zoom_box.0 - fit_inputs.inner_w).abs() < 0.01);
        assert!((zoom_box.1 - (540.0 * 2.0 + expected_lane)).abs() < 0.01);
        assert!(!reserved_size_differs(zoom_box, tall_loaded, fit_inputs, Some(2.0), 1.0));
        assert!(reserved_size_differs((expected_fit.frame_w, expected_fit.frame_h), tall_loaded, fit_inputs, Some(2.0), 1.0));
    }

    #[test]
    fn paint_tracker_preserves_painted_frame_viewport_and_scroll_offset() {
        let mut tracker = PaintTracker::default();
        let ed = EntityId::from(11u64);
        let p = TextPath::top(2);
        let vp_painted = Bounds { origin: point(px(0.0), px(40.0)), size: size(px(800.0), px(420.0)) };
        let scroll_painted = gpui::ListOffset { item_ix: 1, offset_in_item: px(12.0) };
        let b = Bounds { origin: point(px(20.0), px(380.0)), size: size(px(300.0), px(120.0)) };

        tracker.record(ed, 5, p.clone(), DiagramPaint { bounds: b, row_top: None, visible: true, painted: true, exact: true, displayed_dev: (0, 0), bitmap_px: None, picture: None });
        tracker.sync_scene(ed, 5, vp_painted, scroll_painted, |ix| (ix == 2).then_some((px(360.0), px(140.0))));

        let (vp, off, snap) = tracker.frame_snapshot(ed, 5);
        assert_eq!(vp, vp_painted);
        assert_eq!(off, Some(scroll_painted));
        assert_eq!(snap, vec![(p, true, true, b)]);
    }

    #[test]
    fn paint_tracker_clear_editor_releases_editor_and_diagram_sources() {
        let mut tracker = PaintTracker::default();
        let e1 = EntityId::from(100u64);
        let e2 = EntityId::from(101u64);
        let src: Arc<str> = "```mermaid\n%% secret-in-closed-editor\ngraph TD\nA-->B\n```".into();
        let pic = DiagramPicture { source: src.clone(), fingerprint: 77, dark: false };
        let b = Bounds { origin: point(px(0.0), px(80.0)), size: size(px(300.0), px(150.0)) };

        tracker.record(
            e1,
            1,
            TextPath::top(0),
            DiagramPaint { bounds: b, row_top: None, visible: true, painted: true, exact: true, displayed_dev: (0, 0), bitmap_px: None, picture: Some(pic.clone()) },
        );
        tracker.record(
            e2,
            1,
            TextPath::top(0),
            DiagramPaint { bounds: b, row_top: None, visible: true, painted: true, exact: true, displayed_dev: (0, 0), bitmap_px: None, picture: Some(pic) },
        );
        assert_eq!(tracker.editor_count(), 2);
        assert_eq!(Arc::strong_count(&src), 3);

        tracker.clear_editor(e1);
        assert_eq!(tracker.editor_count(), 1);
        assert_eq!(Arc::strong_count(&src), 2);
        assert!(tracker.snapshot(e1, 1).is_empty());
        assert_eq!(tracker.snapshot(e2, 1).len(), 1);
        let shown = BTreeSet::from([TextPath::top(0)]);
        assert!(tracker.pictures_for(e1, 1, &shown).is_empty());
        assert_eq!(tracker.pictures_for(e2, 1, &shown).len(), 1);
    }

    #[test]
    fn collect_diagram_paths_includes_list_quote_and_open_details_but_skips_folded() {
        use marklore_core::doc::Entry;
        use marklore_core::details::Fold;
        use marklore_core::edit::Step;
        use marklore_core::model::ListItem;

        let mer = "```mermaid\ngraph TD\nA-->B\n```".to_string();
        let code = "```rust\nfn x() {}\n```".to_string();
        let entries = vec![
            Entry::new(
                Block::List {
                    start: None,
                    marker: '-',
                    tight: true,
                    items: vec![ListItem::new(
                        None,
                        vec![
                            Block::raw(code, RawKind::Code),
                            Block::raw(mer.clone(), RawKind::Code),
                        ],
                    )],
                },
                None,
            ),
            Entry::new(
                Block::Quote(vec![Block::raw(mer.clone(), RawKind::Code)]),
                None,
            ),
            Entry::new(
                Block::Details {
                    fold: Fold {
                        id: BlockId::new(),
                        head: String::new(),
                        tail: String::new(),
                        close: String::new(),
                        open: true,
                        folded: false,
                    },
                    children: vec![Block::empty_paragraph(), Block::raw(mer.clone(), RawKind::Code)],
                },
                None,
            ),
            Entry::new(
                Block::Details {
                    fold: Fold {
                        id: BlockId::new(),
                        head: String::new(),
                        tail: String::new(),
                        close: String::new(),
                        open: false,
                        folded: true,
                    },
                    children: vec![Block::empty_paragraph(), Block::raw(mer, RawKind::Code)],
                },
                None,
            ),
        ];
        assert_eq!(
            collect_diagram_paths(&entries),
            vec![
                TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None },
                TextPath { block: 1, steps: vec![Step::Quote(0)], cell: None },
                TextPath { block: 2, steps: vec![Step::Details(1)], cell: None },
            ]
        );
    }

    #[test]
    fn resolve_viewport_height_prefers_live_list_height_over_window_fallback() {
        // Window 500 - TOPBAR_H (40) = 460, but debug banner reduces live list to 432.
        assert_eq!(resolve_viewport_height(432.0, 0.0, Some(500.0)), 432.0);
        assert_eq!(resolve_viewport_height(0.0, 440.0, Some(500.0)), 440.0);
        assert_eq!(resolve_viewport_height(0.0, 0.0, Some(500.0)), 460.0);
        assert_eq!(resolve_viewport_height(0.0, 0.0, None), 0.0);
    }

    #[test]
    fn preview_fit_inputs_match_across_pending_raster_and_paint_in_short_window() {
        let preview_inputs = FitInputs { inner_w: 500.0, viewport_h: 0.0, font_px: 12.8 };
        // Tall diagram (400x700): at viewport_h=0.0, cap is CAP_PX (480.0), NOT 60% of a 500px window (300.0).
        let pending_fit = diagram::fit(400.0, 700.0, preview_inputs.inner_w, preview_inputs.viewport_h, preview_inputs.font_px);
        let paint_fit = diagram::fit(400.0, 700.0, preview_inputs.inner_w, preview_inputs.viewport_h, preview_inputs.font_px);
        assert_eq!(pending_fit.frame_h, diagram::CAP_PX);
        assert_eq!(inline_crop([0.0, 0.0, 400.0, 700.0], pending_fit), inline_crop([0.0, 0.0, 400.0, 700.0], paint_fit));
    }

    #[test]
    fn lookup_any_compiled_reuses_narrower_inline_compilation() {
        let raw = "```mermaid\n%% lookup-any-unique\ngraph TD\nA-->B\n```";
        let theme = crate::theme::current();
        let font_px = 12.8;
        let narrow_key = CompileKey::new(raw, theme, font_px, 580.0);
        let source: Arc<str> = raw.into();
        let picture = DiagramPicture {
            source: source.clone(),
            fingerprint: narrow_key.source,
            dark: narrow_key.dark,
        };
        let compiled = Rc::new(Compiled {
            id: 99_999,
            compile_key: narrow_key,
            picture,
            svg: "<svg viewBox=\"0 0 120 80\"></svg>".into(),
            width: 120.0,
            height: 80.0,
            view_box: [0.0, 0.0, 120.0, 80.0],
        });

        let before_stats = stats();
        STORE.with(|s| {
            s.borrow_mut().compiled.insert(
                narrow_key,
                CompiledEntry {
                    raw: source,
                    outcome: Outcome::Drawn(compiled.clone()),
                    last_used: 1,
                    painted_frame: 0,
                },
            );
        });

        let reused = lookup_any_compiled(raw, font_px, 654.0).expect("should reuse narrower inline diagram");
        assert_eq!(reused.id, compiled.id);
        assert!(matches!(lookup_compiled(raw, font_px, 580.0), Lookup::Ready(Outcome::Drawn(_))));
        let after_stats = stats();
        assert_eq!(after_stats.compiles, before_stats.compiles);

        STORE.with(|s| {
            s.borrow_mut().compiled.remove(&narrow_key);
        });
    }

    #[test]
    fn format_diagram_info_matches_expected_fields_for_drawn_and_failed() {
        let raw = "```mermaid\ngraph TD\nA-->B\n```";
        let pic = DiagramPicture { source: raw.into(), fingerprint: 7, dark: false };
        let compiled = Rc::new(Compiled {
            id: 1,
            compile_key: CompileKey::new(raw, crate::theme::current(), 12.8, 600.0),
            picture: pic,
            svg: "<svg viewBox=\"0 0 200 100\"></svg>".into(),
            width: 200.0,
            height: 100.0,
            view_box: [0.0, 0.0, 200.0, 100.0],
        });
        let ok_str = format_diagram_info(&Outcome::Drawn(compiled), 12.8, 600.0, 700.0);
        assert!(ok_str.starts_with("natural 200x100 drawn 200x100 scale 1.000 clipped no font 12.8px"));
        assert_eq!(format_diagram_info(&Outcome::Failed("bad".into()), 12.8, 600.0, 700.0), "error \"bad\"");
    }

    #[test]
    fn preview_tall_diagram_is_reduced_and_small_diagram_is_not() {
        let tall = diagram::fit(300.0, 550.0, 500.0, 360.0, 12.8);
        assert!(tall.reduced());
        assert!(tall.clip_y);

        let small = diagram::fit(120.0, 80.0, 500.0, 360.0, 12.8);
        assert!(!small.reduced());
        assert!(!small.clip_y);
        assert!(!small.clip_x);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_diagram_that_cannot_be_drawn_in_a_preview_says_why() {
        let style = crate::editor::state_tests::test_style();
        let drawn = |source: &str| render_static(RawKind::Code, source, &style, px(600.0), 0.0, &TextPath::top(0), None);
        let long = format!("```mermaid\ngraph LR\n%% {}\n```", "a".repeat(50_001));
        assert_eq!(drawn(&long).err(), Some(Some(marklore_core::i18n::t(diagram::TOO_LONG).to_string())));
        assert_eq!(drawn("```rust\nfn main() {}\n```").err(), Some(None), "no diagram");
    }

    #[test]
    fn warm_reopen_seeded_size_matches_compiled_dimensions() {
        let raw = "```mermaid\ngraph LR\nA-->B\n```";
        let font_px = 12.8;
        let inner_w = 600.0;
        let viewport_h = 700.0;
        let key = CompileKey::new(raw, crate::theme::current(), font_px, inner_w);
        let fit_inputs = FitInputs { inner_w, viewport_h, font_px };
        let compiled_dims = (220.0, 64.0);

        STORE.with(|s| {
            let mut st = s.borrow_mut();
            *st = Store::default();
            st.last_sizes.insert((key.source, key.len), compiled_dims);
        });
        let snap = snapshot_known_sizes();

        // Simulate restart with a cold in-memory store: unseeded lookup falls back to estimate.
        STORE.with(|s| *s.borrow_mut() = Store::default());
        let cold = match lookup_compiled(raw, font_px, inner_w) {
            Lookup::Pending { known_size, text } => {
                assert_eq!(known_size, None);
                let est = pending_diagram_frame_size(known_size, &text, fit_inputs, None, 1.0);
                assert!(reserved_size_differs(est, compiled_dims, fit_inputs, None, 1.0));
                est
            }
            _ => panic!("expected pending lookup on cold store"),
        };
        assert_ne!(cold.1, compiled_dims.1);

        // Seeding from session snapshot restores the exact placeholder size before first frame.
        seed_known_sizes(&snap);
        match lookup_compiled(raw, font_px, inner_w) {
            Lookup::Pending { known_size, text } => {
                assert_eq!(known_size, Some(compiled_dims));
                let warm = pending_diagram_frame_size(known_size, &text, fit_inputs, None, 1.0);
                assert!(!reserved_size_differs(warm, compiled_dims, fit_inputs, None, 1.0));
            }
            _ => panic!("expected pending lookup on warm store"),
        }

        STORE.with(|s| *s.borrow_mut() = Store::default());
    }

    #[test]
    fn zoom_anim_interpolates_log_space_and_pins_anchor() {
        let center = point(px(500.0), px(360.0));
        let (ax, ay) = (620.0, 290.0);
        let (ux, uy) = ((ax - 500.0 - 10.0) / 0.5, (ay - 360.0 + 20.0) / 0.5);
        let anim = ZoomAnim {
            start_time: None,
            duration: crate::shell_style::motion::BASE,
            from_zoom: 0.5,
            to_zoom: 2.0,
            from_pan: (10.0, -20.0),
            to_pan: (ax - ux * 2.0 - 500.0, ay - uy * 2.0 - 360.0),
            anchor: Some(((ax, ay), (ux, uy))),
            reset_on_finish: false,
        };
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let (z, pan) = sample_zoom_anim(&anim, t, center);
            if (t - 0.5).abs() < 1e-6 {
                assert!((z - 1.0).abs() < 1e-5);
            }
            let mapped_x = f32::from(center.x) + pan.0 + ux * z;
            let mapped_y = f32::from(center.y) + pan.1 + uy * z;
            assert!((mapped_x - ax).abs() < 1e-4, "t={t} mapped_x={mapped_x} ax={ax}");
            assert!((mapped_y - ay).abs() < 1e-4, "t={t} mapped_y={mapped_y} ay={ay}");
        }
    }

    #[test]
    fn zoom_anim_step_target_reset_and_drag_interrupt() {
        let dur = crate::shell_style::motion::BASE;
        let t0 = Instant::now();
        let area = Bounds::new(point(px(24.0), px(24.0)), size(px(800.0), px(600.0)));
        let mut zoom = Some(1.0);
        let mut pan = (40.0, -30.0);
        let mut anim = Some(ZoomAnim {
            start_time: Some(t0),
            duration: dur,
            from_zoom: 1.0,
            to_zoom: 1.5,
            from_pan: pan,
            to_pan: (0.0, 0.0),
            anchor: None,
            reset_on_finish: true,
        });
        assert_eq!(anim.as_ref().map(|a| a.to_zoom), Some(1.5));
        let running0 = step_zoom_state(&mut anim, &mut zoom, &mut pan, t0 + dur / 4, area);
        assert!(running0);
        let mid_z = zoom.unwrap();
        assert!(mid_z > 1.0 && mid_z < 1.5);
        // Drag interruption drops animation while keeping mid-flight zoom & pan.
        drop(anim.take());
        assert_eq!(zoom, Some(mid_z));
        // Reset completion clears zoom back to None (fit) and pan to (0, 0).
        anim = Some(ZoomAnim {
            start_time: Some(t0),
            duration: dur,
            from_zoom: mid_z,
            to_zoom: 1.25,
            from_pan: pan,
            to_pan: (0.0, 0.0),
            anchor: None,
            reset_on_finish: true,
        });
        let done = !step_zoom_state(&mut anim, &mut zoom, &mut pan, t0 + dur + dur / 4, area);
        assert!(done);
        assert_eq!(zoom, None);
        assert_eq!(pan, (0.0, 0.0));
    }

    #[test]
    fn compiled_diagrams_never_evict_pinned_and_evict_after_two_frames() {
        let mut st = Store::default();
        let theme = crate::theme::current();
        st.begin_paint_frame(1);
        for i in 0..=(COMPILE_ENTRIES + 4) {
            let raw: Arc<str> = format!("```mermaid\ngraph TD\nA{i}-->B{i}\n```").into();
            let k = CompileKey::new(&raw, theme, 12.8, 600.0 + i as f32);
            // First 2 are pinned on frame 2; the rest are unpinned.
            st.keep(k, raw.clone(), Outcome::Failed("err".into()), i < 2);
        }
        // Only the 2 pinned entries + up to COMPILE_ENTRIES total remain (unpinned evicted, pinned never cleared).
        assert_eq!(st.compiled.len(), COMPILE_ENTRIES);
        let k0 = CompileKey::new(&format!("```mermaid\ngraph TD\nA0-->B0\n```"), theme, 12.8, 600.0);
        let k1 = CompileKey::new(&format!("```mermaid\ngraph TD\nA1-->B1\n```"), theme, 12.8, 601.0);
        assert!(st.compiled.contains_key(&k0));
        assert!(st.compiled.contains_key(&k1));

        // Advance 2 frames without painting k0/k1: they become evictable and can now be evicted.
        st.begin_paint_frame(1);
        st.begin_paint_frame(1);
        let extra: Arc<str> = "```mermaid\ngraph TD\nZ-->Y\n```".into();
        let kz = CompileKey::new(&extra, theme, 12.8, 900.0);
        st.keep(kz, extra, Outcome::Failed("err".into()), true);
        assert_eq!(st.compiled.len(), COMPILE_ENTRIES);
        assert!(!st.compiled.contains_key(&k0));
        assert_eq!(st.compile_thrash, 0);
    }

    #[test]
    fn clamp_diagram_raster_w_preserves_displayed_width_up_to_gpu_limit() {
        // Wide diagram below GPU cap stays full displayed width (2000 device px > 1024 px).
        let w = clamp_diagram_raster_w(1000.0, 300.0, 2.0, MAX_DIAGRAM_PX);
        assert!((w - 1000.0).abs() < 1e-3);

        // Tall diagram hitting GPU height cap scales width proportionally so longest side == 4096.
        let w_tall = clamp_diagram_raster_w(500.0, 2000.0, 3.5, MAX_DIAGRAM_PX);
        let expected_tall = 500.0 * (4096.0 / (2000.0 * 3.5));
        assert!((w_tall - expected_tall).abs() < 1e-3);

        // Wide diagram hitting GPU width cap caps width at 4096 / 3.0.
        let w_wide = clamp_diagram_raster_w(2000.0, 400.0, 3.0, MAX_DIAGRAM_PX);
        assert!((w_wide * 3.0 - 4096.0).abs() < 1e-2);
    }

    #[test]
    fn clamp_column_width_respects_live_viewport_and_read_gutter() {
        assert_eq!(clamp_column_width(px(680.0), px(0.0), true), px(680.0));
        assert_eq!(clamp_column_width(px(680.0), px(900.0), true), px(680.0));
        assert_eq!(clamp_column_width(px(680.0), px(600.0), true), px(600.0 - 2.0 * crate::shell_style::layout::NOTE_PAD_X));
        assert_eq!(clamp_column_width(px(680.0), px(600.0), false), px(600.0));
    }

    #[test]
    fn host_width_measurement_tracks_changes_and_clears_per_editor() {
        let ed1 = EntityId::from(901u64);
        let ed2 = EntityId::from(902u64);
        let id = BlockId::new();
        clear_editor_diagrams(ed1);
        clear_editor_diagrams(ed2);

        assert_eq!(effective_card_width(px(680.0), measured_card_width(ed1, id)), px(680.0));
        assert!(!record_host_width(ed1, id, 30.0));
        assert!(record_host_width(ed1, id, 520.0));
        assert_eq!(measured_card_width(ed1, id), Some(px(522.0)));
        assert_eq!(effective_card_width(px(680.0), measured_card_width(ed1, id)), px(522.0));
        // Sub-pixel jitter below 1 px is suppressed.
        assert!(!record_host_width(ed1, id, 520.3));
        // Real width change retriggers remeasure.
        assert!(record_host_width(ed1, id, 480.0));
        assert_eq!(effective_card_width(px(680.0), measured_card_width(ed1, id)), px(482.0));

        assert!(record_host_width(ed2, id, 500.0));
        clear_editor_diagrams(ed1);
        assert_eq!(measured_card_width(ed1, id), None);
        assert_eq!(measured_card_width(ed2, id), Some(px(502.0)));
        clear_editor_diagrams(ed2);
    }

    #[test]
    fn zoom_steps_and_per_diagram_store_isolate_editors_and_diagrams() {
        assert_eq!(step_zoom_in(0.8), 1.0);
        assert_eq!(step_zoom_in(1.0), 1.25);
        assert_eq!(step_zoom_in(4.0), ZOOM_MAX);
        assert_eq!(step_zoom_out(1.25), 1.0);
        assert_eq!(step_zoom_out(0.25), ZOOM_MIN);
        assert_eq!(step_zoom_out(0.15), 0.15);
        assert_eq!(step_zoom_in(0.15), 0.25);
        assert!(can_zoom_in(1.0) && !can_zoom_in(4.0));
        assert!(can_zoom_out(1.0) && !can_zoom_out(0.25));
        assert_eq!(format_zoom_pct(0.8), "80%");
        assert_eq!(format_zoom_pct(1.25), "125%");

        let ed1 = EntityId::from(911u64);
        let ed2 = EntityId::from(912u64);
        let p1 = TextPath::top(1);
        let (id1, id2) = (BlockId::new(), BlockId::new());
        clear_editor_diagrams(ed1);
        clear_editor_diagrams(ed2);

        let b1 = Bounds::new(point(px(40.0), px(100.0)), size(px(300.0), px(200.0)));
        let bodies = [(p1, b1)];
        STORE.with(|s| {
            let mut st = s.borrow_mut();
            st.inline_zooms.insert((ed1, id1), 1.5);
            st.inline_zooms.insert((ed2, id1), 0.75);
        });
        assert_eq!(inline_zoom(ed1, id1), Some(1.5));
        assert_eq!(inline_zoom(ed1, id2), None);
        assert_eq!(inline_zoom(ed2, id1), Some(0.75));
        assert!(diagram_takes_scroll(&bodies, point(px(100.0), px(150.0)), true));
        assert!(!diagram_takes_scroll(&bodies, point(px(100.0), px(150.0)), false));
        assert!(!diagram_takes_scroll(&bodies, point(px(10.0), px(150.0)), true));
        assert!(!diagram_takes_scroll(&[], point(px(100.0), px(150.0)), true));

        clear_editor_diagrams(ed1);
        assert_eq!(inline_zoom(ed1, id1), None);
        assert_eq!(inline_zoom(ed2, id1), Some(0.75));
        clear_editor_diagrams(ed2);
    }

    /// The wheel is turned at the same place all along; what is drawn there changes.
    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_wheel_zooms_the_note_where_no_diagram_is_drawn_now() {
        use gpui::{ListOffset, Modifiers, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, VisualTestContext};
        let text = format!("```mermaid\ngraph TD\nA-->B\n```\n\n{}", "a paragraph\n\n".repeat(80));
        let style = crate::editor::state_tests::test_style();
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text("Diagram.md".into(), text.into(), None, style, "test", crate::settings::BODY_SIZE_DEFAULT, std::path::PathBuf::new(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        let body = |vcx: &mut VisualTestContext| {
            ed.read_with(vcx, |e, _| e.drag_state().diagram_bodies.borrow().first().map(|(_, b)| *b))
        };
        // The note's zoom after one notch up with Ctrl held at `at`.
        let wheel = |at: Point<Pixels>, vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| {
                w.dispatch_event(PlatformInput::Scroll(ScrollEvent {
                    position: at,
                    delta: ScrollDelta::Lines(point(0.0, 1.0)),
                    modifiers: Modifiers { control: true, ..Default::default() },
                    touch_phase: TouchPhase::Moved,
                    source: Default::default(),
                }), cx);
            });
            vcx.run_until_parked();
            ed.read_with(vcx, |e, _| e.body_size)
        };

        let drawn = body(vcx).expect("the diagram is drawn");
        // Scrolled a little, it is still there, higher up.
        ed.update(vcx, |e, cx| {
            e.list.scroll_by(px(30.0));
            cx.notify();
        });
        vcx.run_until_parked();
        let moved = body(vcx).expect("the diagram is still drawn");
        assert!((moved.top() - drawn.top() + px(30.0)).abs() < px(1.5), "{drawn:?} to {moved:?}");
        let spot = moved.center();
        assert_eq!(wheel(spot, vcx), 18, "over the diagram");

        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_diagram_source(&TextPath::top(0), w, cx)));
        vcx.run_until_parked();
        assert_eq!(wheel(spot, vcx), 19, "over the diagram's source");

        vcx.update(|w, cx| ed.update(cx, |e, cx| assert!(e.close_diagram_escape(w, cx))));
        vcx.run_until_parked();
        assert!(body(vcx).is_some(), "the diagram is drawn again");
        ed.update(vcx, |e, cx| {
            e.note_manual_scroll(cx);
            e.list.scroll_to(ListOffset { item_ix: 40, offset_in_item: px(0.0) });
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(wheel(spot, vcx), 20, "over the text the page was scrolled to");
    }

    #[test]
    fn viewer_pan_delta_moves_pan_and_resets_cleanly() {
        let mut pan = (0.0, 0.0);
        viewer::apply_pan_delta(&mut pan, -viewer::VIEWER_PAN_STEP, 0.0);
        viewer::apply_pan_delta(&mut pan, 0.0, -viewer::VIEWER_PAN_STEP);
        assert_eq!(pan, (-48.0, -48.0));
        viewer::apply_pan_delta(&mut pan, viewer::VIEWER_PAN_STEP, viewer::VIEWER_PAN_STEP);
        assert_eq!(pan, (0.0, 0.0));
    }

    #[test]
    fn preview_diagram_ids_are_unique_for_nested_blocks() {
        use marklore_core::edit::Step;
        use std::collections::HashSet;
        let paths = [
            TextPath::top(0),
            TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None },
            TextPath { block: 0, steps: vec![Step::Quote(1)], cell: None },
            TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None },
            TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None },
            TextPath { block: 0, steps: vec![Step::List(1, 20)], cell: None },
            TextPath { block: 0, steps: vec![Step::List(12, 0)], cell: None },
            TextPath { block: 0, steps: vec![Step::Details(1), Step::Quote(0)], cell: None },
            TextPath { block: 0, steps: vec![Step::Column(0, 1)], cell: None },
            TextPath { block: 0, steps: vec![Step::Column(1, 0)], cell: None },
        ];
        let mut pending_hosts = HashSet::new();
        let mut frames = HashSet::new();
        let mut hosts = HashSet::new();
        let mut expands = HashSet::new();
        let mut cards = HashSet::new();
        for p in &paths {
            let ids = preview_diagram_ids(p);
            assert!(pending_hosts.insert(ids.pending_host.clone()), "dup pending_host for {p:?}");
            assert!(frames.insert(ids.frame.clone()), "dup frame for {p:?}");
            assert!(hosts.insert(ids.host.clone()), "dup host for {p:?}");
            assert!(expands.insert(ids.expand.clone()), "dup expand for {p:?}");
            assert!(cards.insert(ids.card.clone()), "dup card for {p:?}");
        }
        assert_eq!(cards.len(), paths.len());
    }

    #[test]
    fn too_long_diagram_translates_key_at_use_site_and_cache_hit() {
        let long_body = "A --> B\n".repeat(7_000);
        let raw = format!("```mermaid\n{long_body}```");
        let key = CompileKey::new(&raw, crate::theme::Theme::Light, 12.8, 600.0);
        match known_or_text(key, &raw) {
            Some(Ok(Outcome::Failed(msg))) => assert_eq!(msg, diagram::TOO_LONG),
            _ => panic!("expected Failed outcome for too-long diagram"),
        }
        match known_or_text(key, &raw) {
            Some(Ok(Outcome::Failed(msg))) => assert_eq!(msg, diagram::TOO_LONG),
            _ => panic!("expected cached Failed outcome for too-long diagram"),
        }
        assert_eq!(
            marklore_core::i18n::lookup_en(diagram::TOO_LONG),
            Some("The diagram is over 50,000 characters. Shorten it to view it")
        );
    }

    #[test]
    fn decide_diagram_uses_exact_hit_dimensions_and_reports_failed_error_height() {
        let theme = crate::theme::current();
        let raw = "```mermaid\ngraph TD\nA-->B\n```";
        let font_px = 16.0 * diagram::FONT_SHARE;
        let key_narrow = CompileKey::new(raw, theme, font_px, 300.0);
        let key_wide = CompileKey::new(raw, theme, font_px, 600.0);
        let job = |w: f32, h: f32| CompileJobResult {
            outcome: Ok(CompiledData {
                svg: "<svg viewBox=\"0 0 100 100\"></svg>".into(),
                width: w,
                height: h,
                view_box: [0.0, 0.0, w, h],
            }),
            compile_us: 0,
            raster: None,
        };
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.record_compile(key_narrow, raw.into(), None, job(200.0, 100.0), false);
            // Compiling at wide updates last_sizes to 400x300.
            s.record_compile(key_wide, raw.into(), None, job(400.0, 300.0), false);
        });
        let card_w_narrow = 300.0 + 2.0 * (CARD_BORDER + HOST_PAD);
        match decide_diagram(raw, None, false, px(16.0), px(card_w_narrow), 800.0, 1.0, None, false) {
            DiagramChoice::Drawn { frame, .. } => {
                assert!((frame.height - 100.0).abs() < 0.5, "expected exact narrow height 100, got {}", frame.height);
            }
            _ => panic!("expected exact Drawn hit for narrow key"),
        }

        // Failed diagram includes error height when closed, plain source when open.
        let bad_raw = "```mermaid\nbad syntax here\n```";
        let bad_key = CompileKey::new(bad_raw, theme, font_px, 600.0);
        let err_msg = "line 1\nline 2".to_string();
        STORE.with(|s| {
            s.borrow_mut().record_compile(
                bad_key,
                bad_raw.into(),
                None,
                CompileJobResult {
                    outcome: Err(err_msg.clone()),
                    compile_us: 0,
                    raster: None,
                },
                false,
            );
        });
        let card_w_wide = 600.0 + 2.0 * (CARD_BORDER + HOST_PAD);
        let parsed = marklore_core::codeblock::parse(bad_raw).unwrap();
        let est = crate::sections::EstimateStyle::current(16.0, 1.7);
        let look_closed = crate::rawdraw::codetoolbar::CodeLook::read_only(&parsed, 16.0, 800.0, 1.0);
        let look_open = crate::rawdraw::codetoolbar::CodeLook { viewport_h: None, ..look_closed };
        let h_closed = crate::rawdraw::codetoolbar::code_card_height(bad_raw, &parsed, look_closed, &est, card_w_wide);
        let h_open = crate::rawdraw::codetoolbar::code_card_height(bad_raw, &parsed, look_open, &est, card_w_wide);
        let expected_err = crate::shell_style::space::S3 + 2.0 * est.ui_sm.line_height;
        assert!(
            ((h_closed - h_open) - expected_err).abs() < 0.01,
            "closed={h_closed} open={h_open} expected_err={expected_err}"
        );
    }
}
