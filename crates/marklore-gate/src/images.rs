//! Image loading, caching, sizing, and GPUI rendering for `marklore-gate`.
//! Decodes images off thread and caches size-specific bitmaps for painting.
//! Remeasures affected list rows on completion to preserve scroll position.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Corners, DevicePixels, ElementId, Entity, Hsla,
    MouseButton, ParsedSvg, Pixels, Point, RenderImage, ShapedLine, SharedString, Size, SvgSize,
    Task, TextAlign, TextRun, WeakEntity, Window, div, point, px, quad, size,
};
use marklore_core::images::{
    DataMime, ImageGrants, ImageSpec, ImageSource, ImageWidth, LocalImageError,
    LocalImageInfo, decode_svg_data_uri, local_image_info, resolve_editor_image_source,
};

use crate::dialog::{ButtonTone, DialogButton, ModalDialog};
use crate::editor::Editor;
use crate::textblock::TextStyle;

#[path = "imggrants.rs"]
pub(crate) mod imggrants;
// Disk-write channel named in ARCHITECTURE.md ("Side effects").
#[allow(clippy::disallowed_methods)]
#[path = "raster_cache.rs"]
pub(crate) mod raster_cache;
pub(crate) mod caption;
mod html;
pub use html::render_html_image;

use crate::imgdecode::{
    DecodeTarget, GifAnimInfo, ImageContent, ImageMeta, ImageProblem, LoadFailure, PaintSource, Reread,
    capped_device_size, decode_raster_bytes, downsample, estimate_render_bytes, first_frame_only,
    load_local, needs_downsampling, raster_want_dims, reread, svg_content, svg_variant_size,
};
#[cfg(test)]
use gpui::SvgRenderer;
#[cfg(test)]
use crate::imgdecode::{decode_local_raster, target_decode_max_dim};
use raster_cache::{MAX_GPU_TEXTURE_DIM, RasterCache, RasterQueue};

pub(crate) fn init_grants(cx: &mut App) {
    imggrants::snapshot(cx);
}

pub(crate) fn grants_snapshot(cx: &mut App) -> Arc<ImageGrants> {
    imggrants::snapshot(cx)
}

/// Off-screen LRU decoded pixel budget across loaded images in one active editor tab.
const DECODED_BUDGET_BYTES: usize = 16 * 1024 * 1024;
/// LRU decoded pixel budget in the shared link preview image store.
const PREVIEW_DECODED_BUDGET_BYTES: usize = 4 * 1024 * 1024;
/// Parsed SVG trees kept alive off-screen in an active editor tab; entries
/// painted in the last two frames remain pinned and are never evicted.
const MAIN_PARSED_SVG_CAP: Option<usize> = Some(16);
/// Maximum number of parsed SVG trees kept alive in the preview store.
const PREVIEW_PARSED_SVG_CAP: usize = 8;
/// Off-screen per-tab budget for bitmaps drawn at a particular device-pixel size.
const VARIANT_BUDGET_BYTES: usize = 8 * 1024 * 1024;
/// Preview store budget for size-specific bitmaps.
const PREVIEW_VARIANT_BUDGET_BYTES: usize = 2 * 1024 * 1024;
/// Vertical margin around block-level images (matches Electron `--gap-img-y: 20px`).
pub const IMG_GAP_Y: f32 = 20.0;
/// Placeholder height while an image is decoding and its dimensions are not yet known.
const LOADING_H: f32 = 48.0;
/// How long a changed file that cannot be read waits for its writer to finish.
const REREAD_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);
/// Gap between images in an `.image-row` (`image-layout.css`).
pub const ROW_GAP_Y: f32 = 12.0;
pub const ROW_GAP_X_RATIO: f32 = 0.019;
pub const ROW_STACK_MAX_W: f32 = 420.0;
pub(crate) const GRANT_PATH_CHANGED: &str = "图片路径已改变，请重试。"; // i18n-key
const PATH_CHANGED: &str = GRANT_PATH_CHANGED;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageKey {
    Local(Arc<LocalImage>),
    DataHash(u64),
    SvgDataHash(u64),
}

#[derive(Clone)]
enum LoadSource {
    Local(Arc<LocalImage>),
    RasterData(DataMime, Vec<u8>),
    SvgData(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct LocalImage {
    pub(crate) path: PathBuf,
    note_dir: Option<PathBuf>,
    library_root: Option<PathBuf>,
}

impl LocalImage {
    pub(crate) fn belongs_to(&self, ctx: &ImageContext) -> bool {
        self.note_dir.as_deref() == ctx.note_dir() && self.library_root == ctx.library_root
    }

    pub(crate) fn info(&self, grants: &ImageGrants) -> Result<LocalImageInfo, LocalImageError> {
        let roots = self.note_dir.iter().chain(&self.library_root).map(PathBuf::as_path);
        local_image_info(&self.path, roots, grants)
    }
}

enum PaintImage {
    Raster { source: LoadSource, target: DecodeTarget },
    Svg { natural: Size<Pixels>, source: LoadSource },
}

impl PaintImage {
    fn from_source(source: PaintSource, load_source: LoadSource, target: DecodeTarget) -> Self {
        match source {
            PaintSource::Raster => Self::Raster { source: load_source, target },
            PaintSource::Svg(natural) => Self::Svg { natural, source: load_source },
        }
    }
}

type PaintedBitmap = (Arc<RenderImage>, Option<(GifAnimInfo, std::time::Instant)>);

pub(crate) fn defer_drop_images(images: Vec<Arc<RenderImage>>, cx: &mut App) {
    if images.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for image in images {
            cx.drop_image(image, None);
        }
    });
}

enum SvgBitmapAction {
    Hit(Arc<RenderImage>),
    Rasterize { tree: Arc<ParsedSvg>, stand_in: Option<Arc<RenderImage>> },
    Reparse { stand_in: Option<Arc<RenderImage>> },
    Wait(Option<Arc<RenderImage>>),
}

enum ImageLookup {
    Loaded(PaintSource, ImageMeta),
    Loading(Option<ImageMeta>),
    Unloaded(Option<ImageMeta>),
    Failed(LoadFailure),
}

enum Entry {
    Loading {
        waiters: HashSet<usize>,
        meta: Option<ImageMeta>,
        _task: Task<()>,
    },
    Loaded {
        image: ImageContent,
        meta: ImageMeta,
        bytes: usize,
        last_used: u64,
        painted_frame: u64,
        decoded_max_dim: u32,
    },
    Evicted {
        meta: ImageMeta,
    },
    Failed { failure: LoadFailure, waiters: HashSet<usize> },
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum VariantPicture {
    Svg(ImageKey),
    Raster(gpui::ImageId),
}

type VariantSize = (i32, i32);
type VariantKey = (VariantPicture, VariantSize);

enum VariantSource {
    Svg(Arc<ParsedSvg>),
    Raster(Arc<RenderImage>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WakeTarget {
    Main,
    Preview,
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
pub(crate) struct ImageResolutionRecord {
    pub block: usize,
    pub kind: &'static str,
    pub displayed_dev: (i32, i32),
    pub bitmap_px: (i32, i32),
    pub natural_px: Option<(i32, i32)>,
    pub upgrading: bool,
    pub painted_frame: u64,
}

struct ImageCache {
    target: WakeTarget,
    entries: HashMap<ImageKey, Entry>,
    clock: u64,
    decoded_bytes: usize,
    failed_variants: HashSet<VariantKey>,
    bitmaps: RasterCache<VariantPicture, VariantSize, Arc<RenderImage>>,
    max_parsed_svgs: Option<usize>,
    active_preview_key: Option<String>,
    preview_owner_keys: HashMap<String, HashSet<ImageKey>>,
    anim_starts: HashMap<ImageKey, std::time::Instant>,
    paint_frame: u64,
    screen_epoch: u64,
    last_screen_sig: u64,
    row_doc_rev: u64,
    row_entries: HashMap<usize, HashSet<ImageKey>>,
    row_bitmaps: HashMap<usize, HashSet<VariantKey>>,
    decoded_over_logged: bool,
    svg_over_logged: bool,
    #[cfg(feature = "shot")]
    resolution_records: HashMap<(usize, ImageKey), ImageResolutionRecord>,
    #[cfg(any(feature = "shot", test))]
    evicted_entries: HashMap<ImageKey, (u64, u64)>,
    #[cfg(any(feature = "shot", test))]
    entry_thrash: u64,
}

impl ImageCache {
    fn new(target: WakeTarget, max_parsed_svgs: Option<usize>, variant_budget: usize) -> Self {
        Self {
            target,
            entries: HashMap::new(),
            clock: 0,
            decoded_bytes: 0,
            failed_variants: HashSet::new(),
            bitmaps: RasterCache::new(variant_budget),
            max_parsed_svgs,
            active_preview_key: None,
            preview_owner_keys: HashMap::new(),
            anim_starts: HashMap::new(),
            paint_frame: 1,
            screen_epoch: 0,
            last_screen_sig: 0,
            row_doc_rev: 0,
            row_entries: HashMap::new(),
            row_bitmaps: HashMap::new(),
            decoded_over_logged: false,
            svg_over_logged: false,
            #[cfg(feature = "shot")]
            resolution_records: HashMap::new(),
            #[cfg(any(feature = "shot", test))]
            evicted_entries: HashMap::new(),
            #[cfg(any(feature = "shot", test))]
            entry_thrash: 0,
        }
    }

    fn anim_started_at(&mut self, key: &ImageKey) -> std::time::Instant {
        *self.anim_starts.entry(key.clone()).or_insert_with(std::time::Instant::now)
    }

    fn decoded_budget(&self) -> usize {
        match self.target {
            WakeTarget::Main => DECODED_BUDGET_BYTES,
            WakeTarget::Preview => PREVIEW_DECODED_BUDGET_BYTES,
        }
    }

    fn variant_budget(&self) -> usize {
        match self.target {
            WakeTarget::Main => VARIANT_BUDGET_BYTES,
            WakeTarget::Preview => PREVIEW_VARIANT_BUDGET_BYTES,
        }
    }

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
            self.evicted_entries
                .retain(|_, &mut (ef, ep)| ef == frame || ep == epoch);
        }
    }

    fn record_row_entry(&mut self, block: usize, key: &ImageKey) {
        self.row_entries.entry(block).or_default().insert(key.clone());
    }

    fn record_row_bitmap(&mut self, block: usize, pic: &VariantPicture, size: VariantSize) {
        let set = self.row_bitmaps.entry(block).or_default();
        set.retain(|(p, s)| p != pic || *s == size);
        set.insert((pic.clone(), size));
    }

    fn mark_entry_painted(&mut self, key: &ImageKey) {
        if let Some(Entry::Loaded { last_used, painted_frame, .. }) = self.entries.get_mut(key) {
            self.clock += 1;
            *last_used = self.clock;
            *painted_frame = self.paint_frame;
        }
    }

    #[cfg(any(feature = "shot", test))]
    fn note_entry_miss(&mut self, key: &ImageKey, _label: &str) {
        if let Some((evict_frame, evict_epoch)) = self.evicted_entries.remove(key)
            && (evict_frame == self.paint_frame || evict_epoch == self.screen_epoch)
        {
            self.entry_thrash += 1;
            #[cfg(all(feature = "shot", not(test)))]
            {
                let msg = format!(
                    "cache thrash in {_label}: evicted on-screen entry re-requested (frame={}, evict_frame={evict_frame}, epoch={evict_epoch})",
                    self.paint_frame
                );
                crate::log(&msg);
                assert!(false, "{msg}");
            }
        }
    }

    #[cfg(not(any(feature = "shot", test)))]
    fn note_entry_miss(&mut self, _key: &ImageKey, _label: &str) {}

    fn parsed_svg_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e, Entry::Loaded { image: ImageContent::Svg { .. }, .. }))
            .count()
    }

    fn record_preview_owner(&mut self, key: &ImageKey) {
        if self.target != WakeTarget::Preview {
            return;
        }
        let Some(owner_key) = self.active_preview_key.as_deref() else {
            return;
        };
        if let Some(keys) = self.preview_owner_keys.get_mut(owner_key) {
            keys.insert(key.clone());
        } else {
            let mut keys = HashSet::new();
            keys.insert(key.clone());
            self.preview_owner_keys.insert(owner_key.to_string(), keys);
        }
    }

    fn peek(
        &self,
        key: &ImageKey,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    ) -> ImageLookup {
        match self.entries.get(key) {
            Some(Entry::Loaded { image: ImageContent::Raster(..), meta, .. }) => {
                ImageLookup::Loaded(PaintSource::Raster, *meta)
            }
            Some(Entry::Loaded { image: ImageContent::Svg { natural, .. }, meta, .. }) => {
                ImageLookup::Loaded(PaintSource::Svg(*natural), *meta)
            }
            Some(Entry::Loading { meta, .. }) => {
                if let Some(svg @ ImageMeta::Svg(natural, _)) = *meta
                    && self.bitmaps.has_picture(&VariantPicture::Svg(key.clone()))
                {
                    ImageLookup::Loaded(PaintSource::Svg(natural), svg)
                } else {
                    ImageLookup::Loading(*meta)
                }
            }
            Some(Entry::Evicted { meta }) => {
                if let ImageMeta::Svg(natural, _) = *meta {
                    let pic = VariantPicture::Svg(key.clone());
                    if self.bitmaps.has_picture(&pic) {
                        return ImageLookup::Loaded(PaintSource::Svg(natural), *meta);
                    }
                    if raster_queue.contains(&pic) {
                        return ImageLookup::Loading(Some(*meta));
                    }
                }
                ImageLookup::Unloaded(Some(*meta))
            }
            Some(Entry::Failed { failure, .. }) => ImageLookup::Failed(failure.clone()),
            None => ImageLookup::Unloaded(None),
        }
    }

    fn evict_over_budget_with(
        &mut self,
        keep: Option<&ImageKey>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        self.evict_over_budget_to(self.decoded_budget(), keep, raster_queue, drop_image);
    }

    fn evict_over_budget_to(
        &mut self,
        target_budget: usize,
        keep: Option<&ImageKey>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        let budget = self.decoded_budget();
        while self.decoded_bytes > target_budget {
            let victim = self
                .entries
                .iter()
                .filter_map(|(k, e)| match e {
                    Entry::Loaded { image: ImageContent::Raster(..), last_used, painted_frame, .. }
                        if keep != Some(k) && !self.is_pinned_frame(*painted_frame) =>
                    {
                        Some((k.clone(), *last_used))
                    }
                    _ => None,
                })
                .min_by_key(|(_, lu)| *lu)
                .map(|(k, _)| k);

            let Some(k) = victim else { break };
            if let Some(Entry::Loaded { image: ImageContent::Raster(image, _), meta, bytes, .. }) = self.entries.remove(&k) {
                self.decoded_bytes = self.decoded_bytes.saturating_sub(bytes);
                self.anim_starts.remove(&k);
                let pic = VariantPicture::Raster(image.id);
                drop_image(image);
                self.bitmaps.remove_picture(&pic, &mut drop_image);
                self.failed_variants.retain(|(vp, _)| vp != &pic);
                #[cfg(any(feature = "shot", test))]
                self.evicted_entries.insert(k.clone(), (self.paint_frame, self.screen_epoch));
                self.entries.insert(k, Entry::Evicted { meta });
            }
        }
        if self.decoded_bytes > budget {
            #[cfg(feature = "shot")]
            if !self.decoded_over_logged {
                self.decoded_over_logged = true;
                crate::log(&format!(
                    "cache budget exceeded by on-screen entries: decoded_images used={} budget={budget}",
                    self.decoded_bytes
                ));
            }
        }
        if let Some(svg_cap) = self.max_parsed_svgs {
            while self.parsed_svg_count() > svg_cap {
                let victim = self
                    .entries
                    .iter()
                    .filter_map(|(k, e)| match e {
                        Entry::Loaded { image: ImageContent::Svg { .. }, last_used, painted_frame, .. }
                            if keep != Some(k) && !self.is_pinned_frame(*painted_frame) =>
                        {
                            let pic = VariantPicture::Svg(k.clone());
                            let wait_for_bitmap = !self.bitmaps.has_picture(&pic) || raster_queue.contains(&pic);
                            Some((k.clone(), (wait_for_bitmap, *last_used)))
                        }
                        _ => None,
                    })
                    .min_by_key(|(_, priority)| *priority)
                    .map(|(k, _)| k);

                let Some(k) = victim else { break };
                if let Some(Entry::Loaded { image: ImageContent::Svg { .. }, meta, .. }) = self.entries.remove(&k) {
                    #[cfg(any(feature = "shot", test))]
                    self.evicted_entries.insert(k.clone(), (self.paint_frame, self.screen_epoch));
                    self.entries.insert(k, Entry::Evicted { meta });
                }
            }
            if self.parsed_svg_count() > svg_cap {
                #[cfg(feature = "shot")]
                if !self.svg_over_logged {
                    self.svg_over_logged = true;
                    crate::log(&format!(
                        "cache budget exceeded by on-screen entries: parsed_svgs used={} cap={svg_cap}",
                        self.parsed_svg_count()
                    ));
                }
            }
        }
    }

    /// Whether a picture of `key` is on screen, or a bitmap of it ready to be.
    fn shows(&self, key: &ImageKey) -> bool {
        match self.entries.get(key) {
            Some(Entry::Loaded { painted_frame, .. }) => self.is_pinned_frame(*painted_frame),
            Some(Entry::Evicted { meta: ImageMeta::Svg(..) }) => {
                self.bitmaps.has_picture(&VariantPicture::Svg(key.clone()))
            }
            _ => false,
        }
    }

    /// Drops the entry of `key` with its pictures. Returns the size it was
    /// laid out with and the rows that waited for it or show its problem.
    fn remove_entry(
        &mut self,
        key: &ImageKey,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) -> (Option<ImageMeta>, HashSet<usize>) {
        self.anim_starts.remove(key);
        let mut raster_pic = None;
        let left = match self.entries.remove(key) {
            Some(Entry::Loaded { image, meta, bytes, .. }) => {
                if let ImageContent::Raster(image, _) = image {
                    self.decoded_bytes = self.decoded_bytes.saturating_sub(bytes);
                    raster_pic = Some(VariantPicture::Raster(image.id));
                    drop_image(image);
                }
                (Some(meta), HashSet::new())
            }
            Some(Entry::Loading { waiters, meta, .. }) => (meta, waiters),
            Some(Entry::Evicted { meta }) => (Some(meta), HashSet::new()),
            Some(Entry::Failed { waiters, .. }) => (None, waiters),
            None => (None, HashSet::new()),
        };
        if let Some(pic) = raster_pic {
            self.bitmaps.remove_picture(&pic, &mut drop_image);
            self.failed_variants.retain(|(vp, _)| vp != &pic);
        }
        let pic = VariantPicture::Svg(key.clone());
        if !raster_queue.contains(&pic) {
            self.bitmaps.remove_picture(&pic, &mut drop_image);
        }
        self.failed_variants.retain(|(vp, _)| vp != &pic);
        #[cfg(any(feature = "shot", test))]
        self.evicted_entries.remove(key);
        left
    }

    fn finish_paint_frame(
        &mut self,
        doc_rev: u64,
        visible_rows: Option<std::ops::Range<usize>>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    ) -> Vec<Arc<RenderImage>> {
        if doc_rev != self.row_doc_rev {
            self.row_entries.clear();
            self.row_bitmaps.clear();
            self.row_doc_rev = doc_rev;
        }
        if let Some(ref rows) = visible_rows {
            for block in rows.clone() {
                if let Some(keys) = self.row_entries.get(&block).cloned() {
                    for key in keys {
                        self.mark_entry_painted(&key);
                    }
                }
                if let Some(bmps) = self.row_bitmaps.get(&block).cloned() {
                    for (pic, sz) in bmps {
                        self.bitmaps.mark_painted(&pic, &sz);
                    }
                }
            }
        }
        #[cfg(feature = "shot")]
        {
            let frame = self.paint_frame;
            if let Some(ref rows) = visible_rows {
                for ((blk, _), rec) in self.resolution_records.iter_mut() {
                    if rows.contains(blk) {
                        rec.painted_frame = frame;
                    }
                }
            }
            self.resolution_records.retain(|_, rec| {
                rec.painted_frame > 0 && frame.saturating_sub(rec.painted_frame) <= 1
            });
        }
        let mut dropped = Vec::new();
        self.evict_over_budget_with(None, raster_queue, |img| dropped.push(img));
        self.bitmaps.trim(
            "image_variants",
            None,
            |picture| matches!(picture, VariantPicture::Svg(_)) && raster_queue.contains(picture),
            |img| dropped.push(img),
        );
        dropped
    }
}

#[derive(Clone)]
enum ImageOwner {
    Editor(WeakEntity<Editor>),
    Peek(WeakEntity<crate::linkpreview::NotePeek>),
    View(gpui::EntityId),
}

/// Per-editor asynchronous image store with LRU decoded-pixel eviction.
pub struct ImageStore {
    owner: ImageOwner,
    rev: u64,
    raster_queue: RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    /// Pictures whose running raster draws what their file held before it changed.
    outdated_rasters: HashSet<VariantPicture>,
    upgrading: HashMap<ImageKey, (u32, Task<()>, HashSet<usize>)>,
    /// Shown images whose changed files are being read again.
    rereading: HashMap<ImageKey, Task<()>>,
    cache: RefCell<ImageCache>,
    defer_svg_raster: std::cell::Cell<bool>,
    svg_raster_deferred: std::cell::Cell<bool>,
    #[cfg(feature = "shot")]
    pub(crate) svg_rasters: (usize, usize),
}

impl ImageStore {
    pub fn new(editor: WeakEntity<Editor>, cx: &mut App) -> Entity<Self> {
        Self::new_with_target(ImageOwner::Editor(editor), WakeTarget::Main, cx)
    }

    pub(crate) fn new_for_peek(
        peek: WeakEntity<crate::linkpreview::NotePeek>,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::new_with_target(ImageOwner::Peek(peek), WakeTarget::Preview, cx)
    }

    pub(crate) fn new_for_preview_view(view: gpui::EntityId, cx: &mut App) -> Entity<Self> {
        Self::new_with_target(ImageOwner::View(view), WakeTarget::Preview, cx)
    }

    fn new_with_target(owner: ImageOwner, target: WakeTarget, cx: &mut App) -> Entity<Self> {
        let (max_parsed_svgs, variant_budget) = match target {
            WakeTarget::Main => (MAIN_PARSED_SVG_CAP, VARIANT_BUDGET_BYTES),
            WakeTarget::Preview => (Some(PREVIEW_PARSED_SVG_CAP), PREVIEW_VARIANT_BUDGET_BYTES),
        };
        let entity = cx.new(|_| Self {
            owner,
            rev: 0,
            raster_queue: RasterQueue::default(),
            outdated_rasters: HashSet::new(),
            upgrading: HashMap::new(),
            rereading: HashMap::new(),
            cache: RefCell::new(ImageCache::new(target, max_parsed_svgs, variant_budget)),
            defer_svg_raster: std::cell::Cell::new(false),
            svg_raster_deferred: std::cell::Cell::new(false),
            #[cfg(feature = "shot")]
            svg_rasters: (0, 0),
        });
        cx.observe_release(&entity, |store, cx| store.drop_all(cx))
            .detach();
        entity
    }

    /// Defers new SVG/downsampled variant rasterization while live window resizing
    /// is active so stand-in bitmaps hold until resize settles. Returns whether any
    /// raster was deferred when `defer` clears back to `false`.
    pub(crate) fn set_defer_svg_raster(&self, defer: bool) -> bool {
        self.defer_svg_raster.set(defer);
        if defer {
            false
        } else {
            self.svg_raster_deferred.replace(false)
        }
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn parsed_svg_count(&self) -> usize {
        self.cache.borrow().parsed_svg_count()
    }

    pub(crate) fn begin_paint_frame(&self, screen_sig: u64) {
        self.cache.borrow_mut().begin_paint_frame(screen_sig);
    }

    pub(crate) fn finish_paint_frame(
        &self,
        doc_rev: u64,
        visible_rows: Option<std::ops::Range<usize>>,
    ) -> Vec<Arc<RenderImage>> {
        self.cache.borrow_mut().finish_paint_frame(doc_rev, visible_rows, &self.raster_queue)
    }

    #[cfg(any(feature = "shot", test))]
    pub(crate) fn thrash_count(&self) -> u64 {
        let c = self.cache.borrow();
        c.entry_thrash + c.bitmaps.thrash_count()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn resolution_records(&self) -> Vec<ImageResolutionRecord> {
        let c = self.cache.borrow();
        c.resolution_records
            .iter()
            .map(|((block, key), rec)| {
                let mut r = rec.clone();
                r.block = *block;
                let loading = c.entries.get(key).is_some_and(|e| matches!(e, Entry::Loading { .. }));
                r.upgrading = r.upgrading
                    || loading
                    || self.upgrading.contains_key(key)
                    || self.raster_queue.contains(&VariantPicture::Svg(key.clone()));
                r
            })
            .collect()
    }

    #[cfg(feature = "shot")]
    #[allow(clippy::too_many_arguments)]
    fn record_resolution(
        &self,
        block: usize,
        key: &ImageKey,
        kind: &'static str,
        displayed_dev: Size<DevicePixels>,
        bitmap: &RenderImage,
        natural_px: Option<(i32, i32)>,
        upgrading: bool,
    ) {
        let mut c = self.cache.borrow_mut();
        let painted_frame = c.paint_frame;
        let bmp_sz = bitmap.size(0);
        c.resolution_records.insert(
            (block, key.clone()),
            ImageResolutionRecord {
                block,
                kind,
                displayed_dev: (displayed_dev.width.0, displayed_dev.height.0),
                bitmap_px: (bmp_sz.width.0, bmp_sz.height.0),
                natural_px,
                upgrading,
                painted_frame,
            },
        );
    }

    pub(crate) fn record_preview_owner(&mut self, key: &ImageKey) {
        self.cache.borrow_mut().record_preview_owner(key);
    }

    fn peek(&self, key: &ImageKey) -> ImageLookup {
        self.cache.borrow().peek(key, &self.raster_queue)
    }

    pub(crate) fn touch_in_block(&self, key: &ImageKey, block: usize) {
        let mut c = self.cache.borrow_mut();
        c.record_preview_owner(key);
        c.record_row_entry(block, key);
        c.mark_entry_painted(key);
    }

    fn spawn_decode(
        source: LoadSource,
        target: DecodeTarget,
        decoded_budget: usize,
        cx: &mut Context<Self>,
    ) -> Task<Result<(ImageContent, ImageMeta, u32), LoadFailure>> {
        let svg_renderer = cx.svg_renderer();
        match source {
            LoadSource::Local(source) => {
                let grants = imggrants::snapshot(cx);
                cx.background_executor().spawn(async move {
                    let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
                    load_local(&source, &grants, svg_renderer, target, decoded_budget)
                })
            }
            LoadSource::SvgData(bytes) => cx.background_executor().spawn(async move {
                let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
                svg_content(&svg_renderer, &bytes, false)
                    .map(|(img, meta)| (img, meta, 0))
                    .map_err(Into::into)
            }),
            LoadSource::RasterData(mime, bytes) => {
                let fmt = match mime {
                    DataMime::Png => image::ImageFormat::Png,
                    DataMime::Jpeg => image::ImageFormat::Jpeg,
                    DataMime::Gif => image::ImageFormat::Gif,
                    DataMime::Webp => image::ImageFormat::WebP,
                };
                cx.background_executor().spawn(async move {
                    let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
                    decode_raster_bytes(svg_renderer, fmt, bytes, target, decoded_budget).map_err(Into::into)
                })
            }
        }
    }

    fn request_load(
        &mut self,
        key: ImageKey,
        source: LoadSource,
        block_ix: usize,
        target: DecodeTarget,
        cx: &mut Context<Self>,
    ) {
        let (prior_meta, decoded_budget) = {
            let mut c = self.cache.borrow_mut();
            let decoded_budget = c.decoded_budget();
            c.record_row_entry(block_ix, &key);
            let paint_frame = c.paint_frame;
            c.clock += 1;
            let tick = c.clock;
            match c.entries.get_mut(&key) {
                Some(Entry::Loaded { last_used, painted_frame, .. }) => {
                    *last_used = tick;
                    *painted_frame = paint_frame;
                    return;
                }
                Some(Entry::Failed { .. }) => return,
                Some(Entry::Loading { waiters, .. }) => {
                    waiters.insert(block_ix);
                    return;
                }
                Some(Entry::Evicted { meta }) => {
                    let meta = *meta;
                    if matches!(meta, ImageMeta::Svg(..))
                        && self.raster_queue.contains(&VariantPicture::Svg(key.clone()))
                    {
                        return;
                    }
                    c.note_entry_miss(&key, "image_load");
                    (Some(meta), decoded_budget)
                }
                None => (None, decoded_budget),
            }
        };

        let bg_fut = Self::spawn_decode(source, target, decoded_budget, cx);
        let key_done = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = bg_fut.await;
            let _ = this.update(cx, |store, cx| {
                store.finish_load(key_done, res, cx);
            });
        });

        let mut waiters = HashSet::new();
        waiters.insert(block_ix);
        self.cache.borrow_mut().entries.insert(
            key,
            Entry::Loading {
                waiters,
                meta: prior_meta,
                _task: task,
            },
        );
    }

    fn request_upgrade(
        &mut self,
        key: ImageKey,
        source: LoadSource,
        block_ix: usize,
        want_max: u32,
        cx: &mut Context<Self>,
    ) {
        if let Some((cur_dim, _, waiters)) = self.upgrading.get_mut(&key)
            && *cur_dim >= want_max
        {
            waiters.insert(block_ix);
            return;
        }
        let mut waiters = self
            .upgrading
            .remove(&key)
            .map(|(_, _, w)| w)
            .unwrap_or_default();
        waiters.insert(block_ix);
        let decoded_budget = self.cache.borrow().decoded_budget();
        let bg_fut = Self::spawn_decode(source, DecodeTarget::DeviceDim(want_max), decoded_budget, cx);
        let key_done = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = bg_fut.await;
            let _ = this.update(cx, |store, cx| {
                store.finish_upgrade(key_done, want_max, res, cx);
            });
        });
        self.upgrading.insert(key, (want_max, task, waiters));
    }

    fn finish_upgrade(
        &mut self,
        key: ImageKey,
        target_max: u32,
        res: Result<(ImageContent, ImageMeta, u32), LoadFailure>,
        cx: &mut Context<Self>,
    ) {
        let Some((cur_dim, _, _)) = self.upgrading.get(&key) else {
            return;
        };
        if *cur_dim != target_max {
            return;
        }
        let Some((_, _, waiters)) = self.upgrading.remove(&key) else {
            return;
        };
        let mut dropped = Vec::new();
        let upgraded = self.apply_upgrade(&key, !waiters.is_empty(), res, |img| dropped.push(img));
        defer_drop_images(dropped, cx);
        if upgraded {
            self.wake_rows(waiters, cx);
        }
    }

    fn apply_upgrade(
        &mut self,
        key: &ImageKey,
        pin: bool,
        res: Result<(ImageContent, ImageMeta, u32), LoadFailure>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) -> bool {
        let Ok((ImageContent::Raster(new_img, new_anim), new_meta, new_max_dim)) = res else {
            return false;
        };
        let mut c = self.cache.borrow_mut();
        let new_bytes = estimate_render_bytes(&new_img);
        let mut new_img = Some(new_img);
        let mut new_anim = Some(new_anim);
        let mut old_pic = None;
        let mut bytes_delta: isize = 0;
        let paint_frame = c.paint_frame;
        c.clock += 1;
        let tick = c.clock;
        if let Some(Entry::Loaded {
            image: ImageContent::Raster(img_slot, anim_slot),
            meta,
            bytes,
            last_used,
            painted_frame,
            decoded_max_dim,
        }) = c.entries.get_mut(key)
            && new_max_dim >= *decoded_max_dim
            && let Some(replacement) = new_img.take()
        {
            let old_id = img_slot.id;
            let prev_img = std::mem::replace(img_slot, replacement);
            drop_image(prev_img);
            *anim_slot = new_anim.take().unwrap_or(None);
            old_pic = Some(VariantPicture::Raster(old_id));
            bytes_delta = new_bytes as isize - *bytes as isize;
            *bytes = new_bytes;
            *meta = new_meta;
            *decoded_max_dim = new_max_dim;
            *last_used = tick;
            if pin {
                *painted_frame = paint_frame;
            }
        }
        let upgraded = new_img.is_none();
        if let Some(unused) = new_img {
            drop_image(unused);
        }
        if upgraded {
            c.decoded_bytes = c.decoded_bytes.saturating_add_signed(bytes_delta);
            if let Some(pic) = old_pic {
                c.bitmaps.remove_picture(&pic, &mut drop_image);
                c.failed_variants.retain(|(vp, _)| vp != &pic);
            }
            c.evict_over_budget_with(Some(key), &self.raster_queue, drop_image);
        }
        upgraded
    }

    fn finish_load(
        &mut self,
        key: ImageKey,
        res: Result<(ImageContent, ImageMeta, u32), LoadFailure>,
        cx: &mut Context<Self>,
    ) {
        let mut dropped = Vec::new();
        let Some(waiters) = self.apply_load(key, res, |image| dropped.push(image)) else {
            return;
        };
        defer_drop_images(dropped, cx);
        self.wake_rows(waiters, cx);
    }

    fn apply_load(
        &mut self,
        key: ImageKey,
        res: Result<(ImageContent, ImageMeta, u32), LoadFailure>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) -> Option<HashSet<usize>> {
        let mut c = self.cache.borrow_mut();
        let (waiters, prior) = match c.entries.remove(&key) {
            Some(Entry::Loading { waiters, meta, .. }) => (waiters, meta),
            Some(other) => {
                c.entries.insert(key, other);
                return None;
            }
            None => return None,
        };

        match res {
            Ok((mut image, meta, decoded_max_dim)) => {
                Self::forget_changed_svg_in(&mut c, &key, prior, Some(meta), &mut drop_image);
                #[cfg(any(feature = "shot", test))]
                c.evicted_entries.remove(&key);
                if crate::links::is_script_mode() && let ImageKey::Local(source) = &key {
                    crate::log(&format!("image loaded: {}", source.path.display()));
                }
                let bytes = match &mut image {
                    ImageContent::Raster(img, anim) => {
                        let mut b = estimate_render_bytes(img);
                        let budget = c.decoded_budget();
                        if c.decoded_bytes.saturating_add(b) > budget {
                            c.evict_over_budget_to(
                                budget.saturating_sub(b),
                                Some(&key),
                                &self.raster_queue,
                                &mut drop_image,
                            );
                        }
                        if c.decoded_bytes.saturating_add(b) > budget && img.frame_count() > 1 {
                            if let Some(f0) = first_frame_only(img) {
                                let prev = std::mem::replace(img, f0);
                                drop_image(prev);
                                *anim = None;
                                b = estimate_render_bytes(img);
                            }
                        }
                        b
                    }
                    ImageContent::Svg { .. } => 0,
                };
                c.anim_starts.remove(&key);
                c.clock += 1;
                let last_used = c.clock;
                let painted_frame = if waiters.is_empty() { 0 } else { c.paint_frame };
                c.decoded_bytes += bytes;
                c.entries.insert(
                    key.clone(),
                    Entry::Loaded {
                        image,
                        meta,
                        bytes,
                        last_used,
                        painted_frame,
                        decoded_max_dim,
                    },
                );
                c.evict_over_budget_with(Some(&key), &self.raster_queue, drop_image);
            }
            Err(failure) => {
                Self::forget_changed_svg_in(&mut c, &key, prior, None, drop_image);
                if crate::links::is_script_mode() && let Some(path) = &failure.path {
                    crate::log(&format!(
                        "image failed: {} action={} path={}",
                        failure.reason, if failure.needs_grant { "grant" } else { "retry" }, path.display()
                    ));
                }
                c.entries.insert(key, Entry::Failed { failure, waiters: waiters.clone() });
            }
        }
        Some(waiters)
    }

    /// A reparsed SVG whose bytes changed (or failed to reload): its bitmaps and
    /// failed sizes were of the old picture, so none may show or block the new one.
    fn forget_changed_svg_in(
        c: &mut ImageCache,
        key: &ImageKey,
        prior: Option<ImageMeta>,
        meta: Option<ImageMeta>,
        drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        let drop = match (prior, meta) {
            (Some(ImageMeta::Svg(_, old)), Some(ImageMeta::Svg(_, new))) => old != new,
            (Some(ImageMeta::Svg(..)), _) => true,
            _ => false,
        };
        if drop {
            let pic = VariantPicture::Svg(key.clone());
            c.bitmaps.remove_picture(&pic, drop_image);
            c.failed_variants.retain(|(vp, _)| vp != &pic);
        }
    }

    pub(crate) fn retry_failed(&mut self, current: &ImageContext, cx: &mut Context<Self>) -> (usize, HashSet<usize>) {
        let mut failed = Vec::new();
        self.cache.borrow_mut().entries.retain(|key, entry| {
            if let (ImageKey::Local(source), Entry::Failed { waiters, .. }) = (key, entry) {
                if source.belongs_to(current) {
                    failed.push((source.clone(), std::mem::take(waiters)));
                }
                false
            } else {
                true
            }
        });
        let count = failed.len();
        let mut rows = HashSet::new();
        for (source, waiters) in failed {
            let key = ImageKey::Local(source.clone());
            for row in waiters {
                self.request_load(
                    key.clone(),
                    LoadSource::Local(source.clone()),
                    row,
                    DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
                    cx,
                );
                rows.insert(row);
            }
        }
        if count > 0 {
            self.rev += 1;
        }
        (count, rows)
    }

    /// Reads the local images again whose files `changed` names: one on screen
    /// at once, its picture staying until the new one is there, any other when
    /// its row is next drawn. Such a row keeps the height it has until then.
    pub(crate) fn reload_changed_files(
        &mut self,
        changed: impl Fn(&std::path::Path) -> bool,
        cx: &mut Context<Self>,
    ) {
        let (shown, hidden): (Vec<ImageKey>, Vec<ImageKey>) = {
            let c = self.cache.borrow();
            c.entries
                .keys()
                .filter(|k| matches!(k, ImageKey::Local(source) if changed(&source.path)))
                .cloned()
                .partition(|k| c.shows(k))
        };
        for key in shown {
            self.reread_shown(key, cx);
        }
        if hidden.is_empty() {
            return;
        }
        let mut dropped = Vec::new();
        let rows = self.forget_files(hidden, |image| dropped.push(image));
        defer_drop_images(dropped, cx);
        self.wake_rows(rows, cx);
    }

    fn reread_shown(&mut self, key: ImageKey, cx: &mut Context<Self>) {
        let ImageKey::Local(local) = &key else { return };
        let source = LoadSource::Local(local.clone());
        let upgrade = self.upgrading.remove(&key).map_or(0, |(dim, ..)| dim);
        let (old, old_meta, dim, sizes, budget) = {
            let c = self.cache.borrow();
            let (old, meta, dim) = match c.entries.get(&key) {
                Some(Entry::Loaded { image: ImageContent::Raster(image, _), meta, decoded_max_dim, .. }) => {
                    (Some(image.clone()), *meta, (*decoded_max_dim).max(upgrade))
                }
                Some(Entry::Loaded { meta, .. } | Entry::Evicted { meta }) => (None, *meta, MAX_GPU_TEXTURE_DIM),
                _ => return,
            };
            let pic = old.as_ref().map_or_else(|| VariantPicture::Svg(key.clone()), |i| VariantPicture::Raster(i.id));
            let sizes: HashSet<VariantSize> =
                c.row_bitmaps.values().flatten().filter(|(p, _)| *p == pic).map(|(_, size)| *size).collect();
            (old, meta, dim, sizes.into_iter().collect::<Vec<_>>(), c.decoded_budget())
        };
        let key_done = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut again = true;
            let res = loop {
                let Ok((load, renderer)) = this.update(cx, |_, cx| {
                    let load = Self::spawn_decode(source.clone(), DecodeTarget::DeviceDim(dim), budget, cx);
                    (load, cx.svg_renderer())
                }) else {
                    return;
                };
                match load.await {
                    Ok(new) => {
                        let work = async move { reread(old.as_deref(), old_meta, new, sizes, &renderer) };
                        break Ok(cx.background_executor().spawn(work).await);
                    }
                    // Its writer may not be done yet, or puts a new file in its place.
                    Err(_) if again => {
                        again = false;
                        cx.background_executor().timer(REREAD_PAUSE).await;
                    }
                    Err(failure) => break Err(failure),
                }
            };
            let _ = this.update(cx, |store, cx| store.finish_reread(key_done, res, cx));
        });
        self.rereading.insert(key, task);
    }

    /// `res` holds nothing when the file still holds the picture shown.
    fn finish_reread(&mut self, key: ImageKey, res: Result<Option<Reread>, LoadFailure>, cx: &mut Context<Self>) {
        self.rereading.remove(&key);
        let failed = match self.cache.borrow().entries.get(&key) {
            Some(Entry::Loaded { .. } | Entry::Evicted { meta: ImageMeta::Svg(..) }) => false,
            // A row read the file for itself while it was still being written.
            Some(Entry::Failed { .. }) => true,
            _ => return,
        };
        let (res, bitmaps) = match res {
            Ok(None) if failed => {
                let rows = self.forget_files(vec![key], |_| {});
                self.wake_rows(rows, cx);
                return;
            }
            Ok(None) => return,
            Ok(Some(new)) => (Ok((new.image, new.meta, new.max_dim)), new.bitmaps),
            Err(failure) => (Err(failure), Vec::new()),
        };
        let pic = match &res {
            Ok((ImageContent::Raster(image, _), ..)) => VariantPicture::Raster(image.id),
            _ => VariantPicture::Svg(key.clone()),
        };
        let mut dropped = Vec::new();
        let mut waiters = self.forget_files(vec![key.clone()], |image| dropped.push(image));
        defer_drop_images(dropped, cx);
        {
            let mut c = self.cache.borrow_mut();
            waiters.extend(c.row_entries.iter().filter(|(_, keys)| keys.contains(&key)).map(|(row, _)| *row));
            let meta = match c.entries.remove(&key) {
                Some(Entry::Evicted { meta }) => Some(meta),
                _ => None,
            };
            c.entries.insert(key.clone(), Entry::Loading { waiters, meta, _task: Task::ready(()) });
        }
        self.finish_load(key.clone(), res, cx);
        let mut c = self.cache.borrow_mut();
        if let Some(Entry::Loaded { image: ImageContent::Raster(image, _), .. }) = c.entries.get(&key)
            && pic != VariantPicture::Raster(image.id)
        {
            // Cut to its first frame to keep the memory limit.
            return;
        }
        for (size, image) in bitmaps {
            let bytes = estimate_render_bytes(&image);
            c.bitmaps.insert(pic.clone(), size, image, bytes);
            c.bitmaps.mark_painted(&pic, &size);
        }
    }

    /// Drops what is known of the images but their sizes. Returns the rows
    /// that waited for them.
    fn forget_files(&mut self, keys: Vec<ImageKey>, mut drop_image: impl FnMut(Arc<RenderImage>)) -> HashSet<usize> {
        let mut c = self.cache.borrow_mut();
        let mut rows = HashSet::new();
        for k in keys {
            self.rereading.remove(&k);
            if let Some((_, _, waiters)) = self.upgrading.remove(&k) {
                rows.extend(waiters);
            }
            let (meta, waiters) = c.remove_entry(&k, &self.raster_queue, &mut drop_image);
            rows.extend(waiters);
            let pic = VariantPicture::Svg(k.clone());
            if self.raster_queue.contains(&pic) {
                c.bitmaps.remove_picture(&pic, &mut drop_image);
                self.outdated_rasters.insert(pic);
            }
            if let Some(meta) = meta {
                c.entries.insert(k, Entry::Evicted { meta });
            }
        }
        rows
    }

    fn wake_rows(&mut self, waiters: HashSet<usize>, cx: &mut App) {
        self.rev += 1;
        let target = self.cache.borrow().target;
        match (&self.owner, target) {
            (ImageOwner::Editor(editor), WakeTarget::Main) => {
                let _ = editor.update(cx, |ed, cx| {
                    for ix in waiters {
                        ed.remeasure_block_keeping_reading_line(ix);
                    }
                    cx.notify();
                });
            }
            (ImageOwner::Peek(peek), _) => {
                let _ = peek.update(cx, |pk, cx| {
                    for ix in waiters {
                        pk.remeasure_block(ix, cx);
                    }
                });
            }
            (ImageOwner::Editor(editor), WakeTarget::Preview) => {
                let _ = editor.update(cx, |_, cx| cx.notify());
            }
            (ImageOwner::View(view), _) => {
                cx.notify(*view);
            }
        }
    }

    fn variant(
        &mut self,
        key: VariantKey,
        block: usize,
        source: impl FnOnce() -> VariantSource,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let (picture, size) = &key;
        let stand_in = {
            let mut c = self.cache.borrow_mut();
            c.record_row_bitmap(block, picture, *size);
            if let Some(image) = c.bitmaps.exact(picture, size) {
                return Some(image);
            }
            let stand_in = c.bitmaps.stand_in(picture);
            if c.failed_variants.contains(&key) {
                return stand_in;
            }
            #[cfg(any(feature = "shot", test))]
            if !self.raster_queue.contains(picture) {
                c.bitmaps.note_miss(picture, size, "raster_variants");
            }
            stand_in
        };
        if let Some(source) = self.raster_queue.request(picture.clone(), *size, source, |waiters| {
            waiters.insert(block);
        }) {
            self.start_variant(key, source, cx);
        }
        stand_in
    }

    fn resolve_svg_bitmap(&mut self, img_key: &ImageKey, size: VariantSize, block: usize) -> SvgBitmapAction {
        let pic = VariantPicture::Svg(img_key.clone());
        let mut c = self.cache.borrow_mut();
        c.record_row_entry(block, img_key);
        c.record_row_bitmap(block, &pic, size);
        if let Some(image) = c.bitmaps.exact(&pic, &size) {
            c.mark_entry_painted(img_key);
            return SvgBitmapAction::Hit(image);
        }
        let stand_in = c.bitmaps.stand_in(&pic);
        if c.failed_variants.contains(&(pic.clone(), size)) {
            return SvgBitmapAction::Wait(stand_in);
        }
        let paint_frame = c.paint_frame;
        c.clock += 1;
        let tick = c.clock;
        if let Some(Entry::Loaded { image: ImageContent::Svg { tree, .. }, last_used, painted_frame, .. }) =
            c.entries.get_mut(img_key)
        {
            *last_used = tick;
            *painted_frame = paint_frame;
            let tree = tree.clone();
            #[cfg(any(feature = "shot", test))]
            if !self.raster_queue.contains(&pic) {
                c.bitmaps.note_miss(&pic, &size, "svg_bitmaps");
            }
            return SvgBitmapAction::Rasterize { tree, stand_in };
        }
        if self.raster_queue.contains(&pic)
            || matches!(c.entries.get(img_key), Some(Entry::Loading { .. }))
        {
            SvgBitmapAction::Wait(stand_in)
        } else {
            #[cfg(any(feature = "shot", test))]
            {
                c.note_entry_miss(img_key, "parsed_svg");
                c.bitmaps.note_miss(&pic, &size, "svg_bitmaps");
            }
            SvgBitmapAction::Reparse { stand_in }
        }
    }

    fn cached_bitmap(
        &self,
        paint: &PaintImage,
        img_key: &ImageKey,
        pixels: Size<DevicePixels>,
        block: usize,
    ) -> Option<PaintedBitmap> {
        let mut c = self.cache.borrow_mut();
        match paint {
            PaintImage::Svg { natural, .. } => {
                let (width, height) = svg_variant_size(*natural, pixels);
                let pic = VariantPicture::Svg(img_key.clone());
                c.record_row_entry(block, img_key);
                c.record_row_bitmap(block, &pic, (width, height));
                let hit = c.bitmaps.exact(&pic, &(width, height))?;
                c.mark_entry_painted(img_key);
                Some((hit, None))
            }
            PaintImage::Raster { .. } => {
                c.record_row_entry(block, img_key);
                let paint_frame = c.paint_frame;
                c.clock += 1;
                let tick = c.clock;
                let (img, anim, nat_w, nat_h, decoded_max_dim) = match c.entries.get_mut(img_key) {
                    Some(Entry::Loaded {
                        image: ImageContent::Raster(image, anim),
                        meta: ImageMeta::Raster { nat_w, nat_h, .. },
                        last_used,
                        painted_frame,
                        decoded_max_dim,
                        ..
                    }) => {
                        *last_used = tick;
                        *painted_frame = paint_frame;
                        (image.clone(), anim.clone(), *nat_w, *nat_h, *decoded_max_dim)
                    }
                    _ => return None,
                };
                let (want_w, want_h, want_max) = raster_want_dims(pixels, nat_w, nat_h);
                let cur = img.size(0);
                let needs_upgrade = want_max > decoded_max_dim
                    && (cur.width.0 + 1 < want_w || cur.height.0 + 1 < want_h);
                if needs_upgrade
                    && !self
                        .upgrading
                        .get(img_key)
                        .is_some_and(|(dim, ..)| *dim >= want_max)
                {
                    return None;
                }
                let anim_meta = anim.map(|a| (a, c.anim_started_at(img_key)));
                let capped = capped_device_size(pixels);
                let var_bytes = img
                    .frame_count()
                    .saturating_mul(capped.0.max(0) as usize)
                    .saturating_mul(capped.1.max(0) as usize)
                    .saturating_mul(4);
                let skip_multi_downsample = img.frame_count() > 1 && var_bytes > c.variant_budget();
                if skip_multi_downsample
                    || !needs_downsampling(cur, size(DevicePixels(capped.0), DevicePixels(capped.1)))
                {
                    return Some((img, anim_meta));
                }
                let pic = VariantPicture::Raster(img.id);
                c.record_row_bitmap(block, &pic, capped);
                c.bitmaps.exact(&pic, &capped).map(|bmp| (bmp, anim_meta))
            }
        }
    }

    fn raster_bitmap(
        &mut self,
        img_key: &ImageKey,
        source: &LoadSource,
        block: usize,
        target: DecodeTarget,
        pixels: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> Option<PaintedBitmap> {
        let (img, anim_meta, nat_w, nat_h, decoded_max_dim, var_budget) = {
            let mut c = self.cache.borrow_mut();
            let var_budget = c.variant_budget();
            c.record_row_entry(block, img_key);
            let paint_frame = c.paint_frame;
            c.clock += 1;
            let tick = c.clock;
            let (img, anim, nat_w, nat_h, decoded_max_dim) = match c.entries.get_mut(img_key) {
                Some(Entry::Loaded {
                    image: ImageContent::Raster(image, anim),
                    meta: ImageMeta::Raster { nat_w, nat_h, .. },
                    last_used,
                    painted_frame,
                    decoded_max_dim,
                    ..
                }) => {
                    *last_used = tick;
                    *painted_frame = paint_frame;
                    (image.clone(), anim.clone(), *nat_w, *nat_h, *decoded_max_dim)
                }
                Some(Entry::Evicted { .. }) | None => {
                    drop(c);
                    self.request_load(img_key.clone(), source.clone(), block, target, cx);
                    return None;
                }
                Some(Entry::Loading { .. } | Entry::Failed { .. } | Entry::Loaded { .. }) => {
                    return None;
                }
            };
            let anim_meta = anim.map(|a| (a, c.anim_started_at(img_key)));
            (img, anim_meta, nat_w, nat_h, decoded_max_dim, var_budget)
        };
        let (want_w, want_h, want_max) = raster_want_dims(pixels, nat_w, nat_h);
        let cur = img.size(0);
        if want_max > decoded_max_dim && (cur.width.0 + 1 < want_w || cur.height.0 + 1 < want_h) {
            self.request_upgrade(img_key.clone(), source.clone(), block, want_max, cx);
        }
        let capped = capped_device_size(pixels);
        let var_bytes = img
            .frame_count()
            .saturating_mul(capped.0.max(0) as usize)
            .saturating_mul(capped.1.max(0) as usize)
            .saturating_mul(4);
        let skip_multi_downsample = img.frame_count() > 1 && var_bytes > var_budget;
        if skip_multi_downsample
            || !needs_downsampling(cur, size(DevicePixels(capped.0), DevicePixels(capped.1)))
        {
            return Some((img, anim_meta));
        }
        if self.defer_svg_raster.get() {
            self.svg_raster_deferred.set(true);
            return Some((img, anim_meta));
        }
        let key = (VariantPicture::Raster(img.id), capped);
        self.variant(key, block, || VariantSource::Raster(img), cx)
            .map(|bmp| (bmp, anim_meta))
    }

    fn svg_bitmap(
        &mut self,
        img_key: &ImageKey,
        size: VariantSize,
        block: usize,
        source: &LoadSource,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        match self.resolve_svg_bitmap(img_key, size, block) {
            SvgBitmapAction::Hit(image) => Some(image),
            SvgBitmapAction::Rasterize { tree, stand_in } => {
                if self.defer_svg_raster.get() && stand_in.is_some() {
                    self.svg_raster_deferred.set(true);
                    return stand_in;
                }
                let pic = VariantPicture::Svg(img_key.clone());
                if let Some(var_src) = self.raster_queue.request(
                    pic.clone(),
                    size,
                    || VariantSource::Svg(tree),
                    |waiters| {
                        waiters.insert(block);
                    },
                ) {
                    self.start_variant((pic, size), var_src, cx);
                }
                stand_in
            }
            SvgBitmapAction::Reparse { stand_in } => {
                self.request_load(
                    img_key.clone(),
                    source.clone(),
                    block,
                    DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
                    cx,
                );
                stand_in
            }
            SvgBitmapAction::Wait(stand_in) => stand_in,
        }
    }

    fn start_variant(&mut self, key: VariantKey, source: VariantSource, cx: &mut Context<Self>) {
        #[cfg(feature = "shot")]
        if matches!(&source, VariantSource::Svg(_)) {
            self.svg_rasters.1 += 1;
        }
        let (width, height) = key.1;
        let job = match source {
            VariantSource::Svg(svg) => {
                let renderer = cx.svg_renderer();
                let target = size(DevicePixels(width), DevicePixels(height));
                cx.background_executor().spawn(async move {
                    let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
                    renderer.render_parsed(&svg, SvgSize::ExactSize(target)).ok()
                })
            }
            VariantSource::Raster(image) => cx.background_executor().spawn(async move {
                let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
                downsample(&image, width as u32, height as u32)
            }),
        };
        cx.spawn(async move |this, cx| {
            let image = job.await;
            let _ = this.update(cx, |store, cx| store.finish_variant(key, image, cx));
        }).detach();
    }

    fn finish_variant(&mut self, key: VariantKey, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        #[cfg(feature = "shot")]
        if matches!(&key.0, VariantPicture::Svg(_)) {
            self.svg_rasters.0 += 1;
        }
        if self.outdated_rasters.remove(&key.0) {
            let rows = if self.raster_queue.contains(&key.0) {
                self.raster_queue.finish(&key.0).0
            } else {
                HashSet::new()
            };
            // A size asked for meanwhile would be drawn from the old file too.
            self.raster_queue.discard_active(&key.0);
            defer_drop_images(image.into_iter().collect(), cx);
            self.wake_rows(rows, cx);
            return;
        }
        let mut dropped = Vec::new();
        {
            let mut c = self.cache.borrow_mut();
            if let VariantPicture::Svg(ref img_key) = key.0
                && !matches!(
                    c.entries.get(img_key),
                    Some(
                        Entry::Loaded { image: ImageContent::Svg { .. }, .. }
                            | Entry::Evicted { meta: ImageMeta::Svg(..) }
                            | Entry::Loading { meta: Some(ImageMeta::Svg(..)), .. }
                    )
                )
            {
                self.raster_queue.discard_active(&key.0);
                c.bitmaps.remove_picture(&key.0, |img| dropped.push(img));
                if let Some(img) = image {
                    dropped.push(img);
                }
                drop(c);
                defer_drop_images(dropped, cx);
                return;
            }
        }
        if !self.raster_queue.contains(&key.0) {
            if let Some(img) = image {
                dropped.push(img);
            }
            defer_drop_images(dropped, cx);
            return;
        }
        let (waiters, next) = self.raster_queue.finish(&key.0);
        {
            let mut c = self.cache.borrow_mut();
            let keep = if let Some(image) = image {
                let bytes = estimate_render_bytes(&image);
                c.bitmaps.insert(key.0.clone(), key.1, image, bytes);
                if !waiters.is_empty() {
                    c.bitmaps.mark_painted(&key.0, &key.1);
                }
                Some((&key.0, &key.1))
            } else {
                c.failed_variants.insert(key.clone());
                None
            };
            c.bitmaps.trim(
                "image_variants",
                keep,
                |picture| matches!(picture, VariantPicture::Svg(_)) && self.raster_queue.contains(picture),
                |image| dropped.push(image),
            );
        }
        defer_drop_images(dropped, cx);
        if let Some((size, source)) = next {
            self.start_variant((key.0, size), source, cx);
        }
        self.wake_rows(waiters, cx);
    }

    pub(crate) fn sync_preview_owners(
        &mut self,
        active_key: Option<&str>,
        retained_owner_keys: &HashSet<String>,
        cx: &mut App,
    ) {
        let mut dropped = Vec::new();
        self.sync_preview_owners_with(active_key, retained_owner_keys, |image| dropped.push(image));
        defer_drop_images(dropped, cx);
    }

    fn sync_preview_owners_with(
        &mut self,
        active_key: Option<&str>,
        retained_owner_keys: &HashSet<String>,
        mut drop_image: impl FnMut(Arc<RenderImage>),
    ) {
        let mut c = self.cache.borrow_mut();
        if c.target != WakeTarget::Preview {
            return;
        }
        c.active_preview_key = active_key.map(str::to_string);
        c.preview_owner_keys.retain(|owner_key, _| retained_owner_keys.contains(owner_key));
        let keep_keys: HashSet<ImageKey> = c
            .preview_owner_keys
            .values()
            .flat_map(|keys| keys.iter().cloned())
            .collect();
        let drop_keys: Vec<ImageKey> = c
            .entries
            .keys()
            .filter(|k| !keep_keys.contains(*k))
            .cloned()
            .collect();
        for k in drop_keys {
            self.upgrading.remove(&k);
            self.rereading.remove(&k);
            c.remove_entry(&k, &self.raster_queue, &mut drop_image);
        }
    }

    /// Evicts all loaded bitmaps and parsed SVGs into lightweight `Evicted`
    /// metadata entries (keeping layout dimensions while freeing CPU + GPU RAM).
    pub(crate) fn release_bitmaps(&mut self, cx: &mut App) {
        let mut dropped = Vec::new();
        let mut c = self.cache.borrow_mut();
        let mut released_any = c.bitmaps.bytes() > 0 || self.raster_queue.len() > 0;
        let mut drop_loading_keys = Vec::new();
        for (k, entry) in c.entries.iter_mut() {
            match entry {
                Entry::Loaded { meta, .. } => {
                    let meta = *meta;
                    let prev = std::mem::replace(entry, Entry::Evicted { meta });
                    if let Entry::Loaded { image: ImageContent::Raster(img, _), .. } = prev {
                        dropped.push(img);
                    }
                    released_any = true;
                }
                Entry::Loading { meta, .. } => {
                    if let Some(m) = *meta {
                        *entry = Entry::Evicted { meta: m };
                    } else {
                        drop_loading_keys.push(k.clone());
                    }
                    released_any = true;
                }
                _ => {}
            }
        }
        for k in drop_loading_keys {
            c.entries.remove(&k);
        }
        c.decoded_bytes = 0;
        c.anim_starts.clear();
        self.upgrading.clear();
        self.rereading.clear();
        self.raster_queue.clear();
        c.failed_variants.clear();
        c.bitmaps.clear(|img| dropped.push(img));
        c.row_entries.clear();
        c.row_bitmaps.clear();
        c.decoded_over_logged = false;
        c.svg_over_logged = false;
        #[cfg(feature = "shot")]
        c.resolution_records.clear();
        #[cfg(any(feature = "shot", test))]
        c.evicted_entries.clear();
        drop(c);
        if released_any {
            self.rev += 1;
        }
        defer_drop_images(dropped, cx);
    }

    fn drop_all(&mut self, cx: &mut App) {
        let mut dropped = Vec::new();
        let mut c = self.cache.borrow_mut();
        for (_, entry) in c.entries.drain() {
            if let Entry::Loaded { image: ImageContent::Raster(image, _), .. } = entry {
                dropped.push(image);
            }
        }
        c.decoded_bytes = 0;
        c.anim_starts.clear();
        c.failed_variants.clear();
        c.active_preview_key = None;
        c.preview_owner_keys.clear();
        self.upgrading.clear();
        self.rereading.clear();
        self.raster_queue.clear();
        c.bitmaps.clear(|image| dropped.push(image));
        c.row_entries.clear();
        c.row_bitmaps.clear();
        c.decoded_over_logged = false;
        c.svg_over_logged = false;
        #[cfg(feature = "shot")]
        c.resolution_records.clear();
        let is_main = c.target == WakeTarget::Main;
        #[cfg(any(feature = "shot", test))]
        c.evicted_entries.clear();
        drop(c);
        if is_main && let ImageOwner::Editor(editor) = &self.owner {
            crate::diagram_view::clear_editor_diagrams(editor.entity_id());
        }
        defer_drop_images(dropped, cx);
    }

    pub(crate) fn has_pending_loads(&self) -> bool {
        if self.raster_queue.len() > 0 || !self.upgrading.is_empty() || !self.rereading.is_empty() {
            return true;
        }
        self.cache
            .borrow()
            .entries
            .values()
            .any(|e| matches!(e, Entry::Loading { .. }))
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn stats(&self) -> (usize, usize, usize, usize, usize) {
        let c = self.cache.borrow();
        let (mut loaded, mut loading, mut evicted, mut failed) = (0, 0, 0, 0);
        for e in c.entries.values() {
            match e {
                Entry::Loaded { .. } => loaded += 1,
                Entry::Loading { .. } => loading += 1,
                Entry::Evicted { .. } => evicted += 1,
                Entry::Failed { .. } => failed += 1,
            }
        }
        loading += self.raster_queue.len();
        (loaded, loading, evicted, failed, c.decoded_bytes + c.bitmaps.bytes())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn mem_detail(&self) -> ImageStoreMemDetail {
        let c = self.cache.borrow();
        let mut out = ImageStoreMemDetail {
            decoded_bytes: c.decoded_bytes,
            variant_bytes: c.bitmaps.bytes(),
            ..Default::default()
        };
        for e in c.entries.values() {
            match e {
                Entry::Loaded { image, meta, .. } => {
                    out.loaded += 1;
                    match (image, meta) {
                        (ImageContent::Raster(..), ImageMeta::Raster { nat_w, nat_h, .. }) => {
                            out.natural_bytes += (*nat_w as usize) * (*nat_h as usize) * 4;
                        }
                        (ImageContent::Svg { .. }, _) => {
                            out.parsed_svgs += 1;
                        }
                        _ => {}
                    }
                }
                Entry::Evicted { .. } => out.evicted += 1,
                _ => {}
            }
        }
        out
    }
}

#[cfg(feature = "shot")]
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ImageStoreMemDetail {
    pub loaded: usize,
    pub evicted: usize,
    pub decoded_bytes: usize,
    pub variant_bytes: usize,
    pub natural_bytes: usize,
    pub parsed_svgs: usize,
}

fn note_dir_of(note_path: &std::path::Path) -> Option<PathBuf> {
    note_path.parent().map(|dir| {
        if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir.to_path_buf()
        }
    })
}

fn resolve_local_for_note(
    note_path: &std::path::Path,
    library_root: Option<&std::path::Path>,
    src: &str,
) -> Result<LocalImage, ImageProblem> {
    match resolve_editor_image_source(note_path, src) {
        ImageSource::Local(path) => Ok(LocalImage {
            path,
            note_dir: note_dir_of(note_path),
            library_root: library_root.map(std::path::Path::to_path_buf),
        }),
        ImageSource::RemoteDisabled { url } => Err(ImageProblem::Remote(url)),
        ImageSource::Invalid { reason } => Err(ImageProblem::Invalid(reason)),
        ImageSource::DataUri { .. } => Err(ImageProblem::Invalid("data URI")),
    }
}

fn resolve_for_display(ctx: &ImageContext, src: &str) -> Result<(ImageKey, LoadSource), ImageProblem> {
    if let Some(result) = decode_svg_data_uri(src) {
        let bytes = result.map_err(ImageProblem::Invalid)?;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hash);
        return Ok((ImageKey::SvgDataHash(hash.finish()), LoadSource::SvgData(bytes)));
    }
    match resolve_editor_image_source(&ctx.note_path, src) {
        ImageSource::Local(_) => {
            let local = Arc::new(resolve_local_for_note(
                &ctx.note_path,
                ctx.library_root.as_deref(),
                src,
            )?);
            Ok((ImageKey::Local(local.clone()), LoadSource::Local(local)))
        }
        ImageSource::DataUri { mime, bytes } => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            mime.hash(&mut h);
            bytes.hash(&mut h);
            Ok((ImageKey::DataHash(h.finish()), LoadSource::RasterData(mime, bytes)))
        }
        ImageSource::RemoteDisabled { url } => Err(ImageProblem::Remote(url)),
        ImageSource::Invalid { reason } => Err(ImageProblem::Invalid(reason)),
    }
}

/// Context passed into `TextBlock` and `rawdraw` for image resolution and lazy loading.
#[derive(Clone)]
pub struct ImageContext {
    pub store: Entity<ImageStore>,
    pub note_path: PathBuf,
    pub library_root: Option<PathBuf>,
    pub block_ix: usize,
    pub viewport_h: f32,
    /// Where HTML images record where they are drawn (`imgedit.rs`).
    pub hits: Option<crate::imgedit::ImageHits>,
    pub layout: Option<marklore_core::imglayout::ImagePlace>,
}

impl ImageContext {
    pub fn for_note(
        store: Entity<ImageStore>,
        note_path: PathBuf,
        library_root: Option<PathBuf>,
        block_ix: usize,
        viewport_h: f32,
    ) -> Self {
        Self {
            store,
            note_path,
            library_root,
            block_ix,
            viewport_h,
            hits: None,
            layout: None,
        }
    }

    fn note_dir(&self) -> Option<&std::path::Path> {
        self.note_path.parent().map(|dir| {
            if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir }
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum GrantChoice {
    Cancel,
    Once,
    Directory,
}

pub(crate) fn build_image_grant_dialog(
    displayed_path: &std::path::Path,
    on_choose: impl Fn(GrantChoice, &mut Window, &mut App) + Clone + 'static,
) -> ModalDialog {
    let buttons = [
        ("image-grant-cancel", marklore_core::i18n::t("取消"), ButtonTone::Secondary, GrantChoice::Cancel),
        ("image-grant-once", marklore_core::i18n::t("仅本次加载"), ButtonTone::Secondary, GrantChoice::Once),
        ("image-grant-directory", marklore_core::i18n::t("记住此图片目录"), ButtonTone::Secondary, GrantChoice::Directory),
    ]
    .into_iter()
    .map(|(id, label, tone, choice)| {
        let cb = on_choose.clone();
        DialogButton {
            id: id.into(),
            label: label.into(),
            tone,
            on_press: Rc::new(move |window, cx| cb(choice, window, cx)),
        }
    })
    .collect();
    ModalDialog {
        title: marklore_core::i18n::t("允许笔记加载此本地图片？").into(),
        message: marklore_core::i18n::tf!(
            "{}\n\n目录授权仅用于图片，不授予其他文件的读取权限。可选择仅在本次运行中加载此图片。",
            marklore_core::paths::strip_verbatim_prefix(&displayed_path.to_string_lossy())
        )
        .into(),
        buttons,
        default_ix: 0,
        cancel_ix: 0,
    }
}

fn script_image_outcome(message: &str) {
    if crate::links::is_script_mode() {
        crate::log(message);
    }
}

fn screen_signature(
    doc_rev: u64,
    body_size: u16,
    scroll: gpui::ListOffset,
    visible: std::ops::Range<usize>,
    viewport: Size<Pixels>,
    scale: f32,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    doc_rev.hash(&mut h);
    body_size.hash(&mut h);
    scroll.item_ix.hash(&mut h);
    f32::from(scroll.offset_in_item).to_bits().hash(&mut h);
    visible.start.hash(&mut h);
    visible.end.hash(&mut h);
    f32::from(viewport.width).to_bits().hash(&mut h);
    f32::from(viewport.height).to_bits().hash(&mut h);
    scale.to_bits().hash(&mut h);
    h.finish()
}

pub(crate) fn finish_media_paint_frame_from(
    images: &Entity<ImageStore>,
    doc_rev: u64,
    list: &gpui::ListState,
    editor_id: gpui::EntityId,
    cx: &mut App,
) {
    let visible = list.laid_out_item_range();
    // Overscan rows stay retained by the list; keep their images (and GIF
    // animations) pinned so scrolling them back in never re-uploads.
    let retained = list.retained_item_range();
    let keep = if retained.is_empty() {
        visible.clone()
    } else {
        retained.start.min(visible.start)..retained.end.max(visible.end)
    };
    let dropped = images.read(cx).finish_paint_frame(doc_rev, Some(keep));
    defer_drop_images(dropped, cx);
    crate::diagram_view::finish_paint_frame(editor_id, doc_rev, visible, None, cx);
}

impl Editor {
    pub(crate) fn begin_media_paint_frame(&self, window: &Window, cx: &App) {
        let main_sig = screen_signature(
            self.doc_rev(),
            self.body_size,
            self.list.logical_scroll_top(),
            self.list.laid_out_item_range(),
            window.viewport_size(),
            window.scale_factor(),
        );
        self.images.read(cx).begin_paint_frame(main_sig);
        let diag_sig = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            main_sig.hash(&mut h);
            self.diagram_viewer_sig(window).hash(&mut h);
            h.finish()
        };
        crate::diagram_view::begin_paint_frame(diag_sig);
    }

    fn owns_image_source(&self, source: &LocalImage) -> bool {
        source.belongs_to(&self.image_context(0))
    }

    pub(crate) fn retry_failed_images(&mut self, cx: &mut Context<Self>) -> usize {
        let current = self.image_context(0);
        let (mut count, rows) = self.images.update(cx, |store, cx| store.retry_failed(&current, cx));
        for row in rows {
            self.remeasure_block_keeping_reading_line(row);
        }
        if let Some(pk) = self.note_peek().cloned() {
            count += pk.update(cx, |p, cx| p.retry_failed_images(cx));
        }
        script_image_outcome(&format!("image retry: files={count}"));
        cx.notify();
        count
    }

    fn confirm_image_grant(
        &mut self,
        source: Arc<LocalImage>,
        displayed_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_l3_modal() {
            return;
        }
        let grants = imggrants::snapshot(cx);
        let Ok(info) = source.info(&grants) else {
            self.image_grant_error(marklore_core::i18n::t(PATH_CHANGED), true, cx);
            return;
        };
        if info.path != displayed_path || !self.owns_image_source(&source) {
            self.image_grant_error(marklore_core::i18n::t(PATH_CHANGED), true, cx);
            return;
        }
        if info.authorized {
            script_image_outcome("image grant: already authorized");
            self.retry_failed_images(cx);
            return;
        }

        self.close_link_box(false, window, cx);
        self.close_ctx_menu(false, window, cx);
        let editor = cx.weak_entity();
        let src = source.clone();
        let disp = displayed_path.clone();
        let dlg = build_image_grant_dialog(&displayed_path, move |choice, window, cx| {
            let _ = editor.update(cx, |ed, cx| {
                ed.close_dialog(window, cx);
                ed.apply_image_grant(&src, &disp, choice, cx);
            });
        });
        self.open_dialog(dlg, window, cx);
        script_image_outcome("image grant: dialog opened");
    }

    fn apply_image_grant(
        &mut self,
        source: &LocalImage,
        displayed_path: &std::path::Path,
        choice: GrantChoice,
        cx: &mut Context<Self>,
    ) {
        if matches!(choice, GrantChoice::Cancel) {
            script_image_outcome("image grant: canceled");
            return;
        }
        let grants = imggrants::snapshot(cx);
        let Ok(info) = source.info(&grants) else {
            self.image_grant_error(marklore_core::i18n::t(PATH_CHANGED), true, cx);
            return;
        };
        if info.path != displayed_path || !self.owns_image_source(source) {
            self.image_grant_error(marklore_core::i18n::t(PATH_CHANGED), true, cx);
            return;
        }
        match choice {
            GrantChoice::Once => {
                imggrants::allow_file(info.path, cx);
                script_image_outcome("image grant: once");
            }
            GrantChoice::Directory => {
                let result = info.path.parent().ok_or(std::io::ErrorKind::InvalidInput.into())
                    .and_then(|dir| imggrants::remember_directory(dir, cx));
                if let Err(error) = result {
                    self.image_grant_error(&marklore_core::i18n::tf!("无法记住此图片目录：{error}", error => error), false, cx);
                    return;
                }
                script_image_outcome("image grant: directory remembered");
            }
            GrantChoice::Cancel => unreachable!(),
        }
        self.retry_failed_images(cx);
    }

    fn image_grant_error(&mut self, message: &str, retry: bool, cx: &mut Context<Self>) {
        script_image_outcome(&format!("image grant: {message}"));
        self.show_toast(message, cx);
        if retry {
            self.retry_failed_images(cx);
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn failed_grant_target(
        ctx: &ImageContext,
        store: &Entity<ImageStore>,
        src: &str,
        cx: &App,
    ) -> Result<(Arc<LocalImage>, PathBuf), String> {
        let (key, _) = resolve_for_display(ctx, src)
            .map_err(|_| format!("invalid image source {src:?}"))?;
        let (ImageKey::Local(source), ImageLookup::Failed(failure)) =
            (&key, store.read(cx).peek(&key))
        else {
            return Err(format!("no failed local image {src:?}"));
        };
        let path = failure.path.filter(|_| failure.needs_grant)
            .ok_or_else(|| format!("image {src:?} needs retry"))?;
        Ok((source.clone(), path))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_image_grant(
        &mut self, src: &str, window: &mut Window, cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (source, path) = Self::failed_grant_target(&self.image_context(0), &self.images, src, cx)?;
        self.confirm_image_grant(source, path, window, cx);
        Ok(())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_preview_image_grant(
        &mut self, src: &str, window: &mut Window, cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pk = self.note_peek().cloned().ok_or("no active link preview")?;
        pk.update(cx, |p, cx| p.script_image_grant(src, window, cx))
    }
}

#[cfg(feature = "shot")]
pub(crate) fn failed_grant_target(
    ctx: &ImageContext,
    store: &Entity<ImageStore>,
    src: &str,
    cx: &App,
) -> Result<(Arc<LocalImage>, PathBuf), String> {
    Editor::failed_grant_target(ctx, store, src, cx)
}

// ---------------------------------------------------------------------------
// Inline / block image layout & painting inside TextBlock
// ---------------------------------------------------------------------------

enum ImageVisual {
    Loaded(ImagePaint),
    Loading(ShapedLine),
    Card {
        title: ShapedLine,
        detail: ShapedLine,
    },
    LocalProblem(LocalProblemCard),
}

struct LocalProblemCard {
    title: String,
    failure: LoadFailure,
    source: Arc<LocalImage>,
    owner: ImageOwner,
}

impl LocalProblemCard {
    fn action_label(&self) -> &'static str {
        if self.failure.needs_grant { marklore_core::i18n::t("授权加载图片…") } else { marklore_core::i18n::t("重试") }
    }
}

const CARD_PADDING: f32 = 16.0;
const CARD_BORDER: f32 = 1.0;
const CARD_GAP_X: f32 = 12.0;
const CARD_GAP_Y: f32 = 8.0;
const CARD_REASON_MIN: f32 = 150.0;
const CARD_BUTTON_PAD: f32 = 8.0;

fn local_card_height(card: &LocalProblemCard, width: Pixels, window: &mut Window, cx: &App) -> Pixels {
    let md = crate::shell_style::ui_scale().md;
    let inner = (width - px(2.0 * (CARD_PADDING + CARD_BORDER))).max(px(1.0));
    let text_system = window.text_system();
    let run = |text: &str| TextRun {
        len: text.len(),
        font: crate::shell_style::ui_font(cx),
        color: crate::theme::palette().ink,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let label = card.action_label();
    let button = text_system.shape_line(label.into(), px(md.size), &[run(label)], None).width
        + px(2.0 * CARD_BUTTON_PAD);
    let inline_reason = inner - button - px(CARD_GAP_X);
    let stacked = inline_reason < px(CARD_REASON_MIN);
    let height = |text: &str, width: Pixels| {
        let lines = text_system.shape_text(text.to_owned().into(), px(md.size), &[run(text)], Some(width), None)
            .map(|lines| lines.iter().map(|line| 1 + line.wrap_boundaries.len()).sum::<usize>())
            .unwrap_or(1);
        px(md.line_height * lines as f32)
    };
    let without_button = card.failure.unsupported;
    let reason = height(&card.failure.reason, if stacked || without_button { inner } else { inline_reason });
    let footer = if without_button {
        reason
    } else if stacked {
        reason + px(CARD_GAP_Y + crate::shell_style::ui_scale().row_h)
    } else {
        reason.max(px(crate::shell_style::ui_scale().row_h))
    };
    px(2.0 * (CARD_PADDING + CARD_BORDER) + CARD_GAP_Y)
        + height(&card.title, inner) + footer
}

fn render_local_problem_card(
    card: &LocalProblemCard, width: Pixels, id: SharedString, cx: &App,
) -> AnyElement {
    let p = crate::theme::palette();
    let label = card.action_label();
    let owner = card.owner.clone();
    let source = card.source.clone();
    let grant_path = card.failure.path.clone().filter(|_| card.failure.needs_grant);
    let title = card.failure.path.as_deref().map(|p| marklore_core::paths::strip_verbatim_prefix(&p.to_string_lossy()));
    let inner = width - px(2.0 * (CARD_PADDING + CARD_BORDER));
    div()
        .id(id)
        .w_full()
        .max_w(width)
        .min_w(px(0.0))
        .p(px(CARD_PADDING))
        .rounded(px(6.0))
        .border_1()
        .border_color(p.line)
        .flex()
        .flex_col()
        .gap_y(px(CARD_GAP_Y))
        .font(crate::shell_style::ui_font(cx))
        .text_size(px(crate::shell_style::ui_scale().md.size))
        .line_height(px(crate::shell_style::ui_scale().md.line_height))
        .text_color(p.ink)
        .when_some(title, |card, path| card.tooltip(crate::tooltip::Tooltip::text(path)))
        .child(div().w_full().child(card.title.clone()))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(CARD_GAP_X))
                .gap_y(px(CARD_GAP_Y))
                .child(div().flex_1().min_w(px(CARD_REASON_MIN).min(inner)).text_color(p.muted)
                    .child(card.failure.reason.clone()))
                .children((!card.failure.unsupported).then(|| div()
                    .id("image-problem-action")
                    .tab_index(0)
                    .flex_none()
                    .flex()
                    .items_center()
                    .h(px(crate::shell_style::ui_scale().row_h))
                    .px(px(CARD_BUTTON_PAD))
                    .rounded(px(crate::shell_style::radius::SM))
                    .text_color(p.accent)
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .active(move |s| s.bg(p.pressed))
                    .focus(move |s| s.bg(p.accent_soft))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        match &owner {
                            ImageOwner::Editor(editor) => {
                                let _ = editor.update(cx, |ed, cx| {
                                    if let Some(path) = &grant_path {
                                        ed.confirm_image_grant(source.clone(), path.clone(), window, cx);
                                    } else {
                                        ed.retry_failed_images(cx);
                                    }
                                });
                            }
                            ImageOwner::Peek(peek) => {
                                let _ = peek.update(cx, |pk, cx| {
                                    if let Some(path) = &grant_path {
                                        pk.confirm_image_grant(source.clone(), path.clone(), window, cx);
                                    } else {
                                        pk.retry_failed_images(cx);
                                    }
                                });
                            }
                            ImageOwner::View(_) => {}
                        }
                    })
                    .child(label))),
        )
        .into_any_element()
}

struct ImagePaint {
    image: PaintImage,
    store: Entity<ImageStore>,
    key: ImageKey,
    block: usize,
}

impl ImagePaint {
    fn new(image: PaintImage, key: ImageKey, ctx: &ImageContext) -> Self {
        Self { image, store: ctx.store.clone(), key, block: ctx.block_ix }
    }

    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let scale = window.scale_factor();
        let mut bounds = snap_image_bounds(bounds, scale);
        let pixels = device_size(bounds.size, scale);
        if pixels.width.0 <= 0 || pixels.height.0 <= 0 {
            return;
        }
        let Some((image, anim)) = self.bitmap(pixels, cx) else {
            let p = crate::theme::palette();
            window.paint_quad(quad(
                bounds,
                Corners::all(px(6.0)),
                p.image_loading_bg,
                gpui::Edges::all(px(1.0)),
                p.line,
                Default::default(),
            ));
            return;
        };
        if matches!(self.image, PaintImage::Svg { .. }) && image.size(0).width == pixels.width {
            // The SVG bitmap height follows its aspect ratio at the rounded width.
            bounds.size.height = px(image.size(0).height.0 as f32 / scale);
        }
        if let Some((anim, started_at)) = anim
            && image.frame_count() > 1
            && !crate::motion::reduced_motion(cx)
        {
            let _ = window.paint_animated_image(
                bounds,
                bounds,
                Corners::default(),
                image,
                anim.delays,
                anim.repeat,
                started_at.elapsed(),
                false,
                cx,
            );
        } else {
            let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
        }
    }

    fn bitmap(&self, pixels: Size<DevicePixels>, cx: &mut App) -> Option<PaintedBitmap> {
        let result = if let Some(hit) = self.store.read(cx).cached_bitmap(&self.image, &self.key, pixels, self.block) {
            Some(hit)
        } else {
            match &self.image {
                PaintImage::Svg { natural, source } => {
                    let (width, height) = svg_variant_size(*natural, pixels);
                    self.store
                        .update(cx, |store, cx| {
                            store.svg_bitmap(&self.key, (width, height), self.block, source, cx)
                        })
                        .map(|bmp| (bmp, None))
                }
                PaintImage::Raster { source, target } => {
                    self.store.update(cx, |store, cx| {
                        store.raster_bitmap(&self.key, source, self.block, *target, pixels, cx)
                    })
                }
            }
        };
        #[cfg(feature = "shot")]
        if let Some((ref bmp, _)) = result {
            let store = self.store.read(cx);
            let mut upgrading = store.upgrading.contains_key(&self.key)
                || store.raster_queue.contains(&VariantPicture::Svg(self.key.clone()));
            let (kind, natural_px) = match &self.image {
                PaintImage::Svg { .. } => ("svg", None),
                PaintImage::Raster { .. } => {
                    let nat = match store.cache.borrow().entries.get(&self.key) {
                        Some(Entry::Loaded {
                            image: ImageContent::Raster(image, _),
                            meta: ImageMeta::Raster { nat_w, nat_h, .. },
                            ..
                        }) => {
                            upgrading |= store.raster_queue.contains(&VariantPicture::Raster(image.id));
                            Some((*nat_w as i32, *nat_h as i32))
                        }
                        _ => None,
                    };
                    ("raster", nat)
                }
            };
            store.record_resolution(self.block, &self.key, kind, pixels, bmp, natural_px, upgrading);
        }
        result
    }
}

/// Rounds both position and extent so moving an image cannot change its pixel size.
pub(crate) fn snap_image_bounds(bounds: Bounds<Pixels>, scale: f32) -> Bounds<Pixels> {
    let snap = |value: Pixels| px((f32::from(value) * scale).round() / scale);
    Bounds {
        origin: point(snap(bounds.origin.x), snap(bounds.origin.y)),
        size: bounds.size.map(snap),
    }
}

fn device_size(logical: Size<Pixels>, scale: f32) -> Size<DevicePixels> {
    logical.map(|value| DevicePixels((f32::from(value) * scale).round() as i32))
}

pub struct InlineImageLayout {
    pending: Option<(ImageKey, LoadSource, usize, DecodeTarget)>,
    loaded_key: Option<ImageKey>,
    block_ix: usize,
    visual: ImageVisual,
    pub box_w: Pixels,
    pub box_h: Pixels,
    pub margin_top: Pixels,
    pub margin_bottom: Pixels,
    pub(crate) caption: Option<caption::CaptionLayout>,
}

impl InlineImageLayout {
    pub(crate) fn total_h(&self) -> Pixels {
        match &self.caption {
            Some(c) => self.box_h + px(caption::CAPTION_GAP_PX + c.height),
            None => self.box_h,
        }
    }

    pub(crate) fn attach_caption(
        &mut self,
        title: Option<&str>,
        wrap_w: f32,
        align: TextAlign,
        style: &TextStyle,
        window: &Window,
    ) {
        if matches!(self.visual, ImageVisual::LocalProblem(_)) {
            return;
        }
        self.caption = caption::build_caption(title, wrap_w, align, style, window);
    }
}

fn shape_ui_line(
    window: &mut Window,
    text: String,
    size: Pixels,
    color: Hsla,
    style: &TextStyle,
) -> ShapedLine {
    let len = text.len();
    let run = TextRun {
        len,
        font: style.font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(text.into(), size, &[run], None)
}

fn problem_card_size(col_width: Pixels, title: &ShapedLine, detail: &ShapedLine) -> (Pixels, Pixels) {
    let w = (title.width.max(detail.width) + px(34.0))
        .max(px(260.0))
        .min(col_width);
    let h = px(12.0 * 2.0) + title.ascent + title.descent + px(4.0) + detail.ascent + detail.descent;
    (w.max(px(40.0)), h.max(px(48.0)))
}

fn placeholder_size(
    explicit: Option<ImageWidth>,
    meta: Option<ImageMeta>,
    col_width: f32,
    viewport_h: f32,
) -> (f32, f32) {
    if let Some(m) = meta {
        return m.display_size(explicit, col_width, viewport_h);
    }
    let w = match explicit {
        Some(ImageWidth::Percent(p)) => (col_width * p / 100.0).min(col_width).max(32.0),
        Some(ImageWidth::Pixels(v)) => v.min(col_width).max(32.0),
        None => col_width.min(240.0).max(48.0),
    };
    (w, LOADING_H)
}

pub fn build_inline_image(
    spec: &ImageSpec,
    ctx: Option<(&ImageContext, &App)>,
    col_width: Pixels,
    style: &TextStyle,
    window: &mut Window,
) -> InlineImageLayout {
    let col_w = f32::from(col_width).max(40.0);
    let ui = crate::shell_style::ui_scale();
    let alt_title = if spec.alt.trim().is_empty() {
        marklore_core::i18n::t("图片").to_string()
    } else {
        spec.alt.trim().to_string()
    };

    let Some((ctx, cx)) = ctx else {
        let title = shape_ui_line(window, alt_title, px(ui.md.size), style.color, style);
        let detail = shape_ui_line(window, spec.src.clone(), px(ui.sm.size), style.muted, style);
        let (w, h) = problem_card_size(col_width, &title, &detail);
        return InlineImageLayout {
            pending: None,
            loaded_key: None,
            block_ix: 0,
            visual: ImageVisual::Card { title, detail },
            box_w: w,
            box_h: h,
            margin_top: px(0.0),
            margin_bottom: px(0.0),
            caption: None,
        };
    };

    let (key, resolved) = match resolve_for_display(ctx, &spec.src) {
        Err(ImageProblem::Remote(url)) => {
            let title_text = marklore_core::i18n::tf!("{alt_title}（远程图片默认禁用）", alt_title => alt_title);
            let title = shape_ui_line(window, title_text, px(ui.md.size), style.color, style);
            let detail = shape_ui_line(window, url, px(ui.sm.size), style.muted, style);
            let (w, h) = problem_card_size(col_width, &title, &detail);
            return InlineImageLayout {
                pending: None,
                loaded_key: None,
                block_ix: ctx.block_ix,
                visual: ImageVisual::Card { title, detail },
                box_w: w,
                box_h: h,
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            };
        }
        Err(ImageProblem::Invalid(reason)) => {
            let title = shape_ui_line(window, alt_title, px(ui.md.size), style.color, style);
            let detail = shape_ui_line(window, reason.to_string(), px(ui.sm.size), style.muted, style);
            let (w, h) = problem_card_size(col_width, &title, &detail);
            return InlineImageLayout {
                pending: None,
                loaded_key: None,
                block_ix: ctx.block_ix,
                visual: ImageVisual::Card { title, detail },
                box_w: w,
                box_h: h,
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            };
        }
        Ok(source) => source,
    };

    let scale = window.scale_factor();
    let lookup = ctx.store.read(cx).peek(&key);
    match lookup {
        ImageLookup::Loaded(image, meta) => {
            let (w, h) = meta.display_size(spec.width, col_w, ctx.viewport_h);
            let target = DecodeTarget::Display {
                explicit_width: spec.width,
                col_w,
                viewport_h: ctx.viewport_h,
                scale,
            };
            let visual = ImageVisual::Loaded(
                ImagePaint::new(PaintImage::from_source(image, resolved, target), key.clone(), ctx),
            );
            InlineImageLayout {
                pending: None,
                loaded_key: Some(key),
                block_ix: ctx.block_ix,
                visual,
                box_w: px(w),
                box_h: px(h),
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            }
        }
        ImageLookup::Failed(reason) => {
            if let ImageKey::Local(source) = key {
                let card = LocalProblemCard {
                    title: alt_title,
                    failure: reason,
                    source,
                    owner: ctx.store.read(cx).owner.clone(),
                };
                let w = px(col_w);
                let h = local_card_height(&card, w, window, cx);
                return InlineImageLayout {
                    pending: None,
                    loaded_key: None,
                    block_ix: ctx.block_ix,
                    visual: ImageVisual::LocalProblem(card),
                    box_w: w, box_h: h,
                    margin_top: px(0.0), margin_bottom: px(0.0),
                    caption: None,
                };
            }
            let title = shape_ui_line(window, alt_title, px(ui.md.size), style.color, style);
            let detail = shape_ui_line(window, reason.reason, px(ui.sm.size), style.muted, style);
            let (w, h) = problem_card_size(col_width, &title, &detail);
            InlineImageLayout {
                pending: None,
                loaded_key: None,
                block_ix: ctx.block_ix,
                visual: ImageVisual::Card { title, detail },
                box_w: w,
                box_h: h,
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            }
        }
        ImageLookup::Loading(meta) => {
            let (w, h) = placeholder_size(spec.width, meta, col_w, ctx.viewport_h);
            let label = shape_ui_line(window, alt_title, px(ui.sm.size), style.muted, style);
            let target = DecodeTarget::Display {
                explicit_width: spec.width,
                col_w,
                viewport_h: ctx.viewport_h,
                scale,
            };
            InlineImageLayout {
                pending: Some((key, resolved, ctx.block_ix, target)),
                loaded_key: None,
                block_ix: ctx.block_ix,
                visual: ImageVisual::Loading(label),
                box_w: px(w),
                box_h: px(h),
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            }
        }
        ImageLookup::Unloaded(meta) => {
            let (w, h) = placeholder_size(spec.width, meta, col_w, ctx.viewport_h);
            let label = shape_ui_line(window, alt_title, px(ui.sm.size), style.muted, style);
            let target = DecodeTarget::Display {
                explicit_width: spec.width,
                col_w,
                viewport_h: ctx.viewport_h,
                scale,
            };
            InlineImageLayout {
                pending: Some((key, resolved, ctx.block_ix, target)),
                loaded_key: None,
                block_ix: ctx.block_ix,
                visual: ImageVisual::Loading(label),
                box_w: px(w),
                box_h: px(h),
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            }
        }
    }
}

pub fn paint_inline_image(
    img_lay: &InlineImageLayout,
    origin: Point<Pixels>,
    piece_x: Pixels,
    line_top: Pixels,
    col_width: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let rect = Bounds {
        origin: point(origin.x + piece_x, origin.y + line_top + img_lay.margin_top),
        size: size(img_lay.box_w, img_lay.box_h),
    };
    match &img_lay.visual {
        ImageVisual::Loaded(image) => image.paint(rect, window, cx),
        ImageVisual::Loading(label) => {
            let p = crate::theme::palette();
            window.paint_quad(quad(
                rect,
                Corners::all(px(6.0)),
                p.image_loading_bg,
                gpui::Edges::all(px(1.0)),
                p.line,
                Default::default(),
            ));
            let lx = rect.origin.x + ((rect.size.width - label.width) / 2.0).max(px(6.0));
            let ly = rect.origin.y + ((rect.size.height - (label.ascent + label.descent)) / 2.0).max(px(4.0));
            let _ = label.paint(point(lx, ly), label.ascent + label.descent, TextAlign::Left, None, window, cx);
        }
        ImageVisual::Card { title, detail } => {
            let p = crate::theme::palette();
            window.paint_quad(quad(
                rect,
                Corners::all(px(6.0)),
                p.image_card_bg,
                gpui::Edges::all(px(1.0)),
                p.line,
                Default::default(),
            ));
            let tx = rect.origin.x + px(16.0);
            let ty = rect.origin.y + px(12.0);
            let th = title.ascent + title.descent;
            let dh = detail.ascent + detail.descent;
            let _ = title.paint(point(tx, ty), th, TextAlign::Left, None, window, cx);
            let _ = detail.paint(point(tx, ty + th + px(4.0)), dh, TextAlign::Left, None, window, cx);
        }
        ImageVisual::LocalProblem(_) => {}
    }
    if let Some(cap) = &img_lay.caption {
        let bounds = caption::caption_bounds_in_block(
            origin,
            piece_x,
            img_lay.box_w,
            line_top + img_lay.margin_top,
            img_lay.box_h,
            col_width,
            cap,
        );
        caption::paint_caption(cap, bounds.origin, window, cx);
    }
}

impl InlineImageLayout {
    pub(crate) fn prepaint_problem_card(
        &self, origin: Point<Pixels>, id: impl FnOnce() -> SharedString, window: &mut Window, cx: &mut App,
    ) -> Option<AnyElement> {
        let mut element = match &self.visual {
            ImageVisual::LocalProblem(card) => render_local_problem_card(card, self.box_w, id(), cx),
            ImageVisual::Loaded(_) => {
                let id: ElementId = (ElementId::from(id()), "image-hover").into();
                let base = div().id(id.clone()).w(self.box_w).h(self.box_h);
                if let Some(overlay) = crate::motion::current_hover_overlay(window) {
                    let visual = crate::motion::HoverVisual::Outline {
                        color: crate::theme::palette().accent,
                        max_alpha: 0.25,
                        dilate: 3.0,
                        shadow: false,
                    };
                    crate::motion::attach_note_hover(
                        base,
                        &overlay,
                        crate::motion::OverlayKey::Id(id),
                        visual,
                        crate::shell_style::motion::BASE,
                        false,
                        true,
                    )
                    .into_any_element()
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        element.prepaint_as_root(
            origin + point(px(0.0), self.margin_top),
            size(self.box_w, self.box_h).into(), window, cx,
        );
        Some(element)
    }
}

pub fn request_loads_in_items(
    items: &[&InlineImageLayout],
    store: &Entity<ImageStore>,
    cx: &mut App,
) {
    let mut any_pending = false;
    let mut any_loaded = false;
    for it in items {
        if it.pending.is_some() {
            any_pending = true;
            break;
        }
        if it.loaded_key.is_some() {
            any_loaded = true;
        }
    }
    if any_pending {
        store.update(cx, |s, cx| {
            for it in items {
                if let Some((key, source, block_ix, target)) = &it.pending {
                    s.record_preview_owner(key);
                    s.request_load(key.clone(), source.clone(), *block_ix, *target, cx);
                } else if let Some(key) = &it.loaded_key {
                    s.touch_in_block(key, it.block_ix);
                }
            }
        });
    } else if any_loaded {
        let s = store.read(cx);
        for it in items {
            if let Some(key) = &it.loaded_key {
                s.touch_in_block(key, it.block_ix);
            }
        }
    }
}

/// Geometry of a side-by-side `.image-row` (`image-layout.css`).
pub struct RowImageSlot {
    pub img: InlineImageLayout,
    pub x: Pixels,
    pub y: Pixels,
    pub row_ix: usize,
    pub row_height: Pixels,
}

pub fn layout_image_row(
    specs: Vec<ImageSpec>,
    col_width: Pixels,
    ctx: Option<(&ImageContext, &App)>,
    style: &TextStyle,
    window: &mut Window,
) -> (Vec<RowImageSlot>, Pixels) {
    let cw = f32::from(col_width).max(40.0);
    let stacked = cw <= ROW_STACK_MAX_W;
    let gap_x = if stacked { 0.0 } else { cw * ROW_GAP_X_RATIO };
    let preview = ctx.and_then(|(ctx, _)| ctx.hits.as_ref()?.row_preview(&ctx.layout.as_ref()?.line));
    let mut built: Vec<InlineImageLayout> = specs
        .into_iter()
        .enumerate()
        .map(|(index, mut spec)| {
            if stacked {
                spec.width = Some(ImageWidth::Percent(100.0));
            } else if let Some(share) = preview.and_then(|(left, pair)| pair.get(index.checked_sub(left)?).copied()) {
                spec.width = Some(ImageWidth::Percent(share));
            }
            let mut im = build_inline_image(&spec, ctx, col_width, style, window);
            im.attach_caption(spec.title.as_deref(), f32::from(im.box_w), TextAlign::Center, style, window);
            im
        })
        .collect();

    // Group into wrapped rows.
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_w = 0.0f32;
    for (i, im) in built.iter().enumerate() {
        let w = f32::from(im.box_w);
        if stacked {
            rows.push(vec![i]);
            continue;
        }
        let next_w = if cur.is_empty() { w } else { cur_w + gap_x + w };
        if !cur.is_empty() && next_w > cw + 0.5 {
            rows.push(std::mem::take(&mut cur));
            cur.push(i);
            cur_w = w;
        } else {
            cur.push(i);
            cur_w = next_w;
        }
    }
    if !cur.is_empty() {
        rows.push(cur);
    }

    let mut slots: Vec<Option<RowImageSlot>> = (0..built.len()).map(|_| None).collect();
    let mut y = 0.0f32;
    for (row_ix, row) in rows.iter().enumerate() {
        if row_ix > 0 {
            y += ROW_GAP_Y;
        }
        let total_w: f32 = row.iter().map(|&i| f32::from(built[i].box_w)).sum::<f32>()
            + gap_x * (row.len().saturating_sub(1) as f32);
        let row_h: f32 = row
            .iter()
            .map(|&i| f32::from(built[i].total_h()))
            .fold(0.0, f32::max);
        let mut x = ((cw - total_w) / 2.0).max(0.0);
        for &i in row {
            let im = std::mem::replace(
                &mut built[i],
                InlineImageLayout {
                    pending: None,
                    loaded_key: None,
                    block_ix: 0,
                    visual: ImageVisual::Loading(shape_ui_line(
                        window,
                        String::new(),
                        style.size,
                        style.muted,
                        style,
                    )),
                    box_w: px(0.0),
                    box_h: px(0.0),
                    margin_top: px(0.0),
                    margin_bottom: px(0.0),
                    caption: None,
                },
            );
            let w = f32::from(im.box_w);
            slots[i] = Some(RowImageSlot {
                img: im,
                x: px(x),
                y: px(y),
                row_ix,
                row_height: px(row_h),
            });
            x += w + gap_x;
        }
        y += row_h;
    }

    (slots.into_iter().flatten().collect(), px(y))
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
