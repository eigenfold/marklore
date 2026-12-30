//! LRU cache state for decoded images, parsed SVGs, and per-size bitmaps.

use super::*;

pub(super) struct ImageCache {
    pub(super) target: WakeTarget,
    pub(super) entries: HashMap<ImageKey, Entry>,
    pub(super) clock: u64,
    pub(super) static_decoded_bytes: usize,
    pub(super) anim_budget: Arc<AnimBudget>,
    pub(super) failed_variants: HashSet<VariantKey>,
    pub(super) bitmaps: RasterCache<VariantPicture, VariantSize, Arc<RenderImage>>,
    pub(super) max_parsed_svgs: Option<usize>,
    pub(super) active_preview_key: Option<String>,
    pub(super) preview_owner_keys: HashMap<String, HashSet<ImageKey>>,
    pub(super) paint_frame: u64,
    pub(super) screen_epoch: u64,
    pub(super) last_screen_sig: u64,
    pub(super) row_doc_rev: u64,
    pub(super) row_entries: HashMap<usize, HashSet<ImageKey>>,
    pub(super) row_bitmaps: HashMap<usize, HashSet<VariantKey>>,
    pub(super) decoded_over_logged: bool,
    pub(super) svg_over_logged: bool,
    #[cfg(feature = "shot")]
    pub(super) resolution_records: HashMap<(usize, ImageKey), ImageResolutionRecord>,
    #[cfg(any(feature = "shot", test))]
    pub(super) evicted_entries: HashMap<ImageKey, (u64, u64)>,
    #[cfg(any(feature = "shot", test))]
    pub(super) entry_thrash: u64,
}

impl ImageCache {
    pub(super) fn new(target: WakeTarget, max_parsed_svgs: Option<usize>, variant_budget: usize) -> Self {
        let decoded_budget = match target {
            WakeTarget::Main => DECODED_BUDGET_BYTES,
            WakeTarget::Preview => PREVIEW_DECODED_BUDGET_BYTES,
        };
        Self {
            target,
            entries: HashMap::new(),
            clock: 0,
            static_decoded_bytes: 0,
            anim_budget: AnimBudget::new(decoded_budget),
            failed_variants: HashSet::new(),
            bitmaps: RasterCache::new(variant_budget),
            max_parsed_svgs,
            active_preview_key: None,
            preview_owner_keys: HashMap::new(),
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

    pub(super) fn decoded_bytes(&self) -> usize {
        self.static_decoded_bytes
            .saturating_add(self.anim_budget.kept_bytes())
    }

    pub(super) fn set_static_bytes(&mut self, bytes: usize) {
        self.static_decoded_bytes = bytes;
        self.anim_budget.set_static_bytes(bytes);
    }

    pub(super) fn add_static_bytes(&mut self, delta: usize) {
        self.set_static_bytes(self.static_decoded_bytes.saturating_add(delta));
    }

    pub(super) fn sub_static_bytes(&mut self, delta: usize) {
        self.set_static_bytes(self.static_decoded_bytes.saturating_sub(delta));
    }

    pub(super) fn decoded_budget(&self) -> usize {
        self.anim_budget.budget()
    }

    fn is_pinned_frame(&self, frame: u64) -> bool {
        frame > 0 && self.paint_frame.saturating_sub(frame) <= 1
    }

    pub(super) fn begin_paint_frame(&mut self, screen_sig: u64) {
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

    pub(super) fn record_row_entry(&mut self, block: usize, key: &ImageKey) {
        self.row_entries.entry(block).or_default().insert(key.clone());
    }

    pub(super) fn record_row_bitmap(&mut self, block: usize, pic: &VariantPicture, size: VariantSize) {
        let set = self.row_bitmaps.entry(block).or_default();
        set.retain(|(p, s)| p != pic || *s == size);
        set.insert((pic.clone(), size));
    }

    pub(super) fn mark_entry_painted(&mut self, key: &ImageKey) {
        if let Some(Entry::Loaded { last_used, painted_frame, retained_frame, .. }) =
            self.entries.get_mut(key)
        {
            self.clock += 1;
            *last_used = self.clock;
            *painted_frame = self.paint_frame;
            *retained_frame = self.paint_frame;
        }
    }

    pub(super) fn mark_entry_retained(&mut self, key: &ImageKey) {
        if let Some(Entry::Loaded { retained_frame, .. }) = self.entries.get_mut(key) {
            *retained_frame = self.paint_frame;
        }
    }

    #[cfg(any(feature = "shot", test))]
    pub(super) fn note_entry_miss(&mut self, key: &ImageKey, _label: &str) {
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
    pub(super) fn note_entry_miss(&mut self, _key: &ImageKey, _label: &str) {}

    pub(super) fn parsed_svg_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e, Entry::Loaded { image: ImageContent::Svg { .. }, .. }))
            .count()
    }

    pub(super) fn record_preview_owner(&mut self, key: &ImageKey) {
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

    pub(super) fn peek(
        &self,
        key: &ImageKey,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    ) -> ImageLookup {
        match self.entries.get(key) {
            Some(Entry::Loaded { image: ImageContent::Raster(_) | ImageContent::Animated(_), meta, .. }) => {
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

    pub(super) fn evict_over_budget_with(
        &mut self,
        keep: Option<&ImageKey>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        drop_image: impl FnMut(DroppedImage),
    ) {
        self.evict_over_budget_to(self.decoded_budget(), keep, raster_queue, drop_image);
    }

    pub(super) fn evict_over_budget_to(
        &mut self,
        target_budget: usize,
        keep: Option<&ImageKey>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        mut drop_image: impl FnMut(DroppedImage),
    ) {
        let budget = self.decoded_budget();
        while self.decoded_bytes() > target_budget {
            let victim = self
                .entries
                .iter()
                .filter_map(|(k, e)| match e {
                    Entry::Loaded {
                        image: ImageContent::Raster(_) | ImageContent::Animated(_),
                        last_used,
                        painted_frame,
                        retained_frame,
                        ..
                    } if keep != Some(k) && !self.is_pinned_frame(*painted_frame) => {
                        Some((k.clone(), (self.is_pinned_frame(*retained_frame), *last_used)))
                    }
                    _ => None,
                })
                .min_by_key(|(_, prio)| *prio)
                .map(|(k, _)| k);

            let Some(k) = victim else { break };
            match self.entries.remove(&k) {
                Some(Entry::Loaded { image: ImageContent::Raster(image), meta, bytes, .. }) => {
                    self.sub_static_bytes(bytes);
                    let pic = VariantPicture::Raster(image.id);
                    drop_image(DroppedImage::Still(image));
                    self.bitmaps.remove_picture(&pic, |img| drop_image(DroppedImage::Still(img)));
                    self.failed_variants.retain(|(vp, _)| vp != &pic);
                    #[cfg(any(feature = "shot", test))]
                    self.evicted_entries.insert(k.clone(), (self.paint_frame, self.screen_epoch));
                    self.entries.insert(k, Entry::Evicted { meta });
                }
                Some(Entry::Loaded { image: ImageContent::Animated(stream), meta, .. }) => {
                    let image_id = stream.image_id();
                    drop(stream);
                    drop_image(DroppedImage::AnimDrop(image_id));
                    #[cfg(any(feature = "shot", test))]
                    self.evicted_entries.insert(k.clone(), (self.paint_frame, self.screen_epoch));
                    self.entries.insert(k, Entry::Evicted { meta });
                }
                Some(other) => {
                    self.entries.insert(k, other);
                    break;
                }
                None => {}
            }
        }
        // If still over budget, drop kept round frames of animated pictures
        // (oldest first, then `keep` itself). Each continues playing from its current frame.
        let mut pending_freed = 0usize;
        while self.decoded_bytes().saturating_sub(pending_freed) > target_budget {
            let victim = self
                .entries
                .iter()
                .filter_map(|(k, e)| match e {
                    Entry::Loaded { image: ImageContent::Animated(stream), last_used, .. }
                        if stream.has_kept_frames() =>
                    {
                        Some((k.clone(), (keep == Some(k), *last_used), Arc::clone(stream)))
                    }
                    _ => None,
                })
                .min_by_key(|(_, prio, _)| *prio)
                .map(|(_, _, stream)| stream);
            let Some(stream) = victim else { break };
            let freed = stream.evict_kept_frames();
            pending_freed = pending_freed.saturating_add(freed);
            let source: Arc<dyn gpui::AnimatedImageSource> = stream;
            drop_image(DroppedImage::AnimPrune(Arc::downgrade(&source)));
        }
        if self.decoded_bytes() > budget {
            #[cfg(feature = "shot")]
            if !self.decoded_over_logged {
                self.decoded_over_logged = true;
                crate::log(&format!(
                    "cache budget exceeded by on-screen entries: decoded_images used={} budget={budget}",
                    self.decoded_bytes()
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
    pub(super) fn shows(&self, key: &ImageKey) -> bool {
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
    pub(super) fn remove_entry(
        &mut self,
        key: &ImageKey,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
        mut drop_image: impl FnMut(DroppedImage),
    ) -> (Option<ImageMeta>, HashSet<usize>) {
        let mut raster_pic = None;
        let left = match self.entries.remove(key) {
            Some(Entry::Loaded { image, meta, bytes, .. }) => {
                match image {
                    ImageContent::Raster(image) => {
                        self.sub_static_bytes(bytes);
                        raster_pic = Some(VariantPicture::Raster(image.id));
                        drop_image(DroppedImage::Still(image));
                    }
                    ImageContent::Animated(stream) => {
                        let image_id = stream.image_id();
                        drop(stream);
                        drop_image(DroppedImage::AnimDrop(image_id));
                    }
                    ImageContent::Svg { .. } => {}
                }
                (Some(meta), HashSet::new())
            }
            Some(Entry::Loading { waiters, meta, .. }) => (meta, waiters),
            Some(Entry::Evicted { meta }) => (Some(meta), HashSet::new()),
            Some(Entry::Failed { waiters, .. }) => (None, waiters),
            None => (None, HashSet::new()),
        };
        if let Some(pic) = raster_pic {
            self.bitmaps.remove_picture(&pic, |img| drop_image(DroppedImage::Still(img)));
            self.failed_variants.retain(|(vp, _)| vp != &pic);
        }
        let pic = VariantPicture::Svg(key.clone());
        if !raster_queue.contains(&pic) {
            self.bitmaps.remove_picture(&pic, |img| drop_image(DroppedImage::Still(img)));
        }
        self.failed_variants.retain(|(vp, _)| vp != &pic);
        #[cfg(any(feature = "shot", test))]
        self.evicted_entries.remove(key);
        left
    }

    pub(super) fn finish_paint_frame(
        &mut self,
        doc_rev: u64,
        visible_rows: Option<std::ops::Range<usize>>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    ) -> Vec<DroppedImage> {
        self.finish_paint_frame_with_retained(doc_rev, visible_rows, None, raster_queue)
    }

    pub(super) fn finish_paint_frame_with_retained(
        &mut self,
        doc_rev: u64,
        visible_rows: Option<std::ops::Range<usize>>,
        retained_rows: Option<std::ops::Range<usize>>,
        raster_queue: &RasterQueue<VariantPicture, VariantSize, VariantSource, HashSet<usize>>,
    ) -> Vec<DroppedImage> {
        if doc_rev != self.row_doc_rev {
            self.row_entries.clear();
            self.row_bitmaps.clear();
            self.row_doc_rev = doc_rev;
        }
        if let Some(ref rows) = retained_rows {
            for block in rows.clone() {
                if let Some(keys) = self.row_entries.get(&block).cloned() {
                    for key in keys {
                        self.mark_entry_retained(&key);
                    }
                }
            }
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
            |img| dropped.push(DroppedImage::Still(img)),
        );
        dropped
    }
}
