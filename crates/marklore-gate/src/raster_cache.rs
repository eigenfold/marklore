//! Size variants and the last bitmap used for each picture.

use std::collections::HashMap;
use std::hash::Hash;

/// GPU texture dimension ceiling shared by image decodes, SVG rasters, and diagrams.
pub(crate) const MAX_GPU_TEXTURE_DIM: u32 = 4096;

/// The frames a cache was drawn in, and the screens they showed.
#[derive(Clone, Copy)]
pub(crate) struct FrameClock {
    frame: u64,
    /// Grows whenever a frame shows another screen than the one before.
    screen: u64,
    signature: Option<u64>,
}

impl FrameClock {
    fn new() -> Self {
        Self { frame: 1, screen: 0, signature: None }
    }

    fn advance(&mut self, signature: u64) {
        self.frame = self.frame.saturating_add(1);
        if self.signature.is_some_and(|last| last != signature) {
            self.screen = self.screen.saturating_add(1);
        }
        self.signature = Some(signature);
    }

    pub(crate) fn current(self) -> u64 {
        self.frame
    }

    /// Whether what was drawn in `frame` (0: never) is on the screen: drawn in
    /// the current frame or the one before.
    pub(crate) fn is_pinned(self, frame: u64) -> bool {
        frame > 0 && self.frame.saturating_sub(frame) <= 1
    }
}

/// What a cache dropped for the screen now shown. Asking for it again on that
/// screen is a fault of the cache: test builds count it, script runs stop.
/// Release builds keep nothing.
pub(crate) struct Evictions<K> {
    #[cfg(any(feature = "shot", test))]
    at: HashMap<K, FrameClock>,
    #[cfg(any(feature = "shot", test))]
    repeated: u64,
    #[cfg(not(any(feature = "shot", test)))]
    _key: std::marker::PhantomData<K>,
}

impl<K: Eq + Hash> Evictions<K> {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(any(feature = "shot", test))]
            at: HashMap::new(),
            #[cfg(any(feature = "shot", test))]
            repeated: 0,
            #[cfg(not(any(feature = "shot", test)))]
            _key: std::marker::PhantomData,
        }
    }

    /// Forgets what was dropped for earlier screens.
    pub(crate) fn prune(&mut self, _frames: FrameClock) {
        #[cfg(any(feature = "shot", test))]
        self.at.retain(|_, dropped| dropped.screen == _frames.screen);
    }

    pub(crate) fn record(&mut self, _key: &K, _frames: FrameClock)
    where
        K: Clone,
    {
        #[cfg(any(feature = "shot", test))]
        self.at.insert(_key.clone(), _frames);
    }

    pub(crate) fn forget(&mut self, _key: &K) {
        #[cfg(any(feature = "shot", test))]
        self.at.remove(_key);
    }

    pub(crate) fn note_miss(&mut self, _key: &K, _frames: FrameClock, _label: &str) {
        #[cfg(any(feature = "shot", test))]
        if let Some(dropped) = self.at.remove(_key)
            && dropped.screen == _frames.screen
        {
            self.repeated += 1;
            #[cfg(all(feature = "shot", not(test)))]
            {
                let msg = format!(
                    "cache thrash in {_label}: evicted on-screen entry re-requested (frame={}, evict_frame={}, screen={})",
                    _frames.frame, dropped.frame, _frames.screen
                );
                crate::log(&msg);
                assert!(false, "{msg}");
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        #[cfg(any(feature = "shot", test))]
        self.at.clear();
    }

    #[cfg(any(feature = "shot", test))]
    pub(crate) fn repeated(&self) -> u64 {
        self.repeated
    }
}

struct Bitmap<B> {
    image: B,
    bytes: usize,
    used: u64,
    painted: bool,
    painted_frame: u64,
}

pub(crate) struct RasterCache<P, S, B> {
    pictures: HashMap<P, HashMap<S, Bitmap<B>>>,
    clock: u64,
    bytes: usize,
    budget: usize,
    frames: FrameClock,
    budget_exceeded_logged: bool,
    evictions: Evictions<(P, S)>,
}

impl<P: Eq + Hash, S: Eq + Hash, B: Clone> RasterCache<P, S, B> {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            pictures: HashMap::new(),
            clock: 0,
            bytes: 0,
            budget,
            frames: FrameClock::new(),
            budget_exceeded_logged: false,
            evictions: Evictions::new(),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Starts a frame that shows the screen `signature` stands for.
    pub(crate) fn begin_frame(&mut self, signature: u64) {
        self.frames.advance(signature);
        self.evictions.prune(self.frames);
    }

    /// The clock of this cache, and of whatever else its owner keeps by frame.
    pub(crate) fn frames(&self) -> FrameClock {
        self.frames
    }

    pub(crate) fn has_picture(&self, picture: &P) -> bool {
        self.pictures.get(picture).is_some_and(|variants| !variants.is_empty())
    }

    pub(crate) fn mark_painted(&mut self, picture: &P, size: &S) {
        if let Some(bitmap) = self.pictures.get_mut(picture).and_then(|v| v.get_mut(size)) {
            self.clock += 1;
            bitmap.used = self.clock;
            bitmap.painted = true;
            bitmap.painted_frame = self.frames.current();
        }
    }

    pub(crate) fn exact(&mut self, picture: &P, size: &S) -> Option<B> {
        let bitmap = self.pictures.get_mut(picture)?.get_mut(size)?;
        self.clock += 1;
        bitmap.used = self.clock;
        bitmap.painted = true;
        bitmap.painted_frame = self.frames.current();
        Some(bitmap.image.clone())
    }

    pub(crate) fn stand_in(&mut self, picture: &P) -> Option<B> {
        let bitmap = self
            .pictures
            .get_mut(picture)?
            .values_mut()
            .max_by_key(|b| (b.painted, b.used))?;
        self.clock += 1;
        bitmap.used = self.clock;
        bitmap.painted = true;
        bitmap.painted_frame = self.frames.current();
        Some(bitmap.image.clone())
    }

    pub(crate) fn insert(&mut self, picture: P, size: S, image: B, bytes: usize)
    where
        P: Clone,
        S: Clone,
    {
        #[cfg(any(feature = "shot", test))]
        self.evictions.forget(&(picture.clone(), size.clone()));
        // A completed raster can stand in immediately. A bitmap actually
        // painted more recently still takes precedence until this one is used.
        let variants = self.pictures.entry(picture).or_default();
        self.bytes += bytes;
        self.clock += 1;
        let previous = variants.insert(
            size,
            Bitmap {
                image,
                bytes,
                used: self.clock,
                painted: false,
                painted_frame: 0,
            },
        );
        debug_assert!(previous.is_none(), "each size is rasterised once while cached");
    }

    #[cfg(any(feature = "shot", test))]
    pub(crate) fn note_miss(&mut self, picture: &P, size: &S, label: &str)
    where
        P: Clone,
        S: Clone,
    {
        self.evictions.note_miss(&(picture.clone(), size.clone()), self.frames, label);
    }

    #[cfg(any(feature = "shot", test))]
    pub(crate) fn thrash_count(&self) -> u64 {
        self.evictions.repeated()
    }

    pub(crate) fn trim(
        &mut self,
        _label: &str,
        keep: Option<(&P, &S)>,
        pending: impl Fn(&P) -> bool,
        mut drop_image: impl FnMut(B),
    ) where
        P: Clone,
        S: Clone,
    {
        let frames = self.frames;
        while self.bytes > self.budget {
            let victim = self
                .pictures
                .iter()
                .filter(|(picture, variants)| variants.len() > 1 || !pending(picture))
                .flat_map(|(picture, variants)| {
                    variants.iter().map(move |(size, bitmap)| (picture, size, bitmap))
                })
                .filter(|(picture, size, bitmap)| {
                    keep != Some((picture, size)) && !frames.is_pinned(bitmap.painted_frame)
                })
                .min_by_key(|(_, _, bitmap)| bitmap.used)
                .map(|(picture, size, _)| (picture.clone(), size.clone()));
            let Some(victim) = victim else { break };
            let (picture, size) = &victim;
            let variants = self.pictures.get_mut(picture).unwrap();
            let bitmap = variants.remove(size).unwrap();
            self.bytes -= bitmap.bytes;
            if variants.is_empty() {
                self.pictures.remove(picture);
            }
            self.evictions.record(&victim, frames);
            drop_image(bitmap.image);
        }
        if self.bytes > self.budget {
            #[cfg(feature = "shot")]
            if !self.budget_exceeded_logged {
                self.budget_exceeded_logged = true;
                crate::log(&format!(
                    "cache budget exceeded by on-screen entries: {_label} used={} budget={}",
                    self.bytes, self.budget
                ));
            }
        }
    }

    pub(crate) fn remove_picture(&mut self, picture: &P, mut drop_image: impl FnMut(B)) {
        if let Some(variants) = self.pictures.remove(picture) {
            for (_, bitmap) in variants {
                self.bytes -= bitmap.bytes;
                drop_image(bitmap.image);
            }
        }
    }

    pub(crate) fn clear(&mut self, mut drop_image: impl FnMut(B)) {
        for (_, variants) in self.pictures.drain() {
            for (_, bitmap) in variants {
                drop_image(bitmap.image);
            }
        }
        self.bytes = 0;
        self.budget_exceeded_logged = false;
        self.evictions.clear();
    }
}

struct Pending<S, J, W> {
    active: S,
    next: Option<(S, J)>,
    waiters: W,
}

/// Each picture has one running job and at most one replacement to start.
pub(crate) struct RasterQueue<P, S, J, W> {
    pending: HashMap<P, Pending<S, J, W>>,
}

impl<P, S, J, W> Default for RasterQueue<P, S, J, W> {
    fn default() -> Self {
        Self { pending: HashMap::new() }
    }
}

impl<P: Eq + Hash, S: Eq + Clone, J, W: Default> RasterQueue<P, S, J, W> {
    pub(crate) fn request(
        &mut self,
        picture: P,
        size: S,
        job: impl FnOnce() -> J,
        subscribe: impl FnOnce(&mut W),
    ) -> Option<J> {
        use std::collections::hash_map::Entry;
        match self.pending.entry(picture) {
            Entry::Occupied(mut entry) => {
                let pending = entry.get_mut();
                subscribe(&mut pending.waiters);
                if pending.active == size {
                    pending.next = None;
                } else if pending.next.as_ref().is_none_or(|(queued, _)| *queued != size) {
                    pending.next = Some((size, job()));
                }
                None
            }
            Entry::Vacant(entry) => {
                let mut waiters = W::default();
                subscribe(&mut waiters);
                entry.insert(Pending { active: size, next: None, waiters });
                Some(job())
            }
        }
    }

    pub(crate) fn finish(&mut self, picture: &P) -> (W, Option<(S, J)>) {
        let pending = self.pending.get_mut(picture).expect("raster in flight");
        if let Some((size, job)) = pending.next.take() {
            pending.active = size.clone();
            (std::mem::take(&mut pending.waiters), Some((size, job)))
        } else {
            (self.pending.remove(picture).unwrap().waiters, None)
        }
    }

    pub(crate) fn contains(&self, picture: &P) -> bool {
        self.pending.contains_key(picture)
    }

    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn discard_active(&mut self, picture: &P) {
        self.pending.remove(picture);
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{RasterCache, RasterQueue};

    #[test]
    fn only_latest_replacement_starts_after_the_running_raster() {
        let mut queue: RasterQueue<_, _, _, Vec<_>> = RasterQueue::default();
        assert_eq!(queue.request("svg", 100, || "first", |w| w.push(1)), Some("first"));
        assert_eq!(queue.request("svg", 110, || "obsolete", |w| w.push(2)), None);
        assert_eq!(queue.request("svg", 120, || "latest", |w| w.push(3)), None);
        assert_eq!(queue.request("svg", 120, || panic!("already queued"), |_| {}), None);
        assert_eq!(queue.request("diagram", 500, || "other", |_| {}), Some("other"));
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.finish(&"svg"), (vec![1, 2, 3], Some((120, "latest"))));
        assert!(queue.contains(&"svg"));
        assert_eq!(queue.finish(&"svg"), (vec![], None));
        assert!(!queue.contains(&"svg"));
        assert!(queue.contains(&"diagram"));
    }

    #[test]
    fn resizing_back_to_the_running_size_discards_the_replacement() {
        let mut queue: RasterQueue<_, _, _, Vec<()>> = RasterQueue::default();
        assert_eq!(queue.request(1, 100, || 100, |_| {}), Some(100));
        assert_eq!(queue.request(1, 110, || 110, |_| {}), None);
        assert_eq!(queue.request(1, 100, || panic!("already running"), |_| {}), None);
        assert_eq!(queue.finish(&1), (vec![], None));
    }

    #[test]
    fn stand_in_uses_the_last_painted_size_of_the_same_picture_and_crop() {
        let mut cache = RasterCache::new(32);
        cache.insert((1, None), 100, "small", 4);
        cache.insert((1, None), 200, "large", 4);
        cache.insert((2, None), 100, "other picture", 4);
        cache.insert((1, Some(5)), 100, "other crop", 4);
        assert_eq!(cache.exact(&(1, None), &200), Some("large"));
        assert_eq!(cache.exact(&(1, None), &100), Some("small"));
        assert_eq!(cache.exact(&(1, None), &190), None);
        cache.insert((1, None), 190, "newly finished", 4);
        assert_eq!(cache.stand_in(&(1, None)), Some("small"));
        assert_eq!(cache.stand_in(&(1, Some(5))), Some("other crop"));
        assert_eq!(cache.stand_in(&(1, Some(6))), None);
    }

    #[test]
    fn budget_keeps_the_only_bitmap_while_its_replacement_is_pending() {
        let mut cache = RasterCache::new(8);
        cache.insert(1, 100, "currently displayed", 4);
        cache.insert(2, 100, "idle", 4);
        cache.insert(3, 100, "new", 4);
        cache.trim("test", Some((&3, &100)), |picture| *picture == 1, |_| ());
        assert_eq!(cache.bytes(), 8);
        assert_eq!(cache.stand_in(&1), Some("currently displayed"));
        assert_eq!(cache.stand_in(&2), None);
        cache.insert(1, 200, "exact", 4);
        cache.trim("test", Some((&1, &200)), |_| false, |_| ());
        assert_eq!(cache.stand_in(&1), Some("currently displayed"));
        assert_eq!(cache.exact(&1, &200), Some("exact"));
        assert_eq!(cache.stand_in(&1), Some("exact"));
    }

    #[test]
    fn remove_picture_and_discard_active_drop_variants_and_pending_work() {
        let mut cache = RasterCache::new(32);
        cache.insert(1, 100, "a", 4);
        cache.insert(1, 200, "b", 6);
        cache.insert(2, 100, "c", 5);
        let mut dropped = Vec::new();
        cache.remove_picture(&1, |img| dropped.push(img));
        dropped.sort_unstable();
        assert_eq!(dropped, vec!["a", "b"]);
        assert_eq!(cache.bytes(), 5);
        assert!(!cache.has_picture(&1));
        assert!(cache.has_picture(&2));

        let mut queue: RasterQueue<_, _, _, Vec<()>> = RasterQueue::default();
        assert_eq!(queue.request(1, 100, || "job1", |_| {}), Some("job1"));
        assert_eq!(queue.request(1, 200, || "job2", |_| {}), None);
        assert!(queue.contains(&1));
        queue.discard_active(&1);
        assert!(!queue.contains(&1));
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn pinned_entries_in_current_and_previous_frame_are_never_evicted_and_evict_after_two_frames() {
        let mut cache = RasterCache::new(4);
        // Frame 2: insert and paint A and B (total 8 > budget 4). Both are pinned.
        cache.begin_frame(0);
        cache.insert(1, 100, "a", 4);
        cache.insert(2, 100, "b", 4);
        assert_eq!(cache.exact(&1, &100), Some("a"));
        assert_eq!(cache.exact(&2, &100), Some("b"));
        cache.trim("test", None, |_| false, |_| {});
        assert_eq!(cache.bytes(), 8);
        assert!(cache.has_picture(&1) && cache.has_picture(&2));

        // Frame 3: only A is painted. B was painted in frame 2 (previous frame), so B stays pinned!
        cache.begin_frame(0);
        assert_eq!(cache.exact(&1, &100), Some("a"));
        cache.trim("test", None, |_| false, |_| {});
        assert_eq!(cache.bytes(), 8);
        assert!(cache.has_picture(&2));

        // Frame 4: only A is painted. B was last painted in frame 2 (2 frames ago), so B is evicted!
        cache.begin_frame(0);
        assert_eq!(cache.exact(&1, &100), Some("a"));
        let mut dropped = Vec::new();
        cache.trim("test", None, |_| false, |img| dropped.push(img));
        assert_eq!(dropped, vec!["b"]);
        assert_eq!(cache.bytes(), 4);
        assert!(cache.has_picture(&1));
        assert!(!cache.has_picture(&2));
        assert_eq!(cache.thrash_count(), 0);
    }

    #[test]
    fn thrash_detected_on_same_screen_not_after_screen_change() {
        let mut cache = RasterCache::new(4);
        cache.begin_frame(10);
        cache.insert(1, 100, "a", 4);
        cache.mark_painted(&1, &100);
        cache.begin_frame(10);
        cache.begin_frame(10);
        cache.insert(99, 100, "pin", 4);
        cache.mark_painted(&99, &100);
        // Now frame 2 was 2 frames ago -> entry 1 is evicted on screen 10.
        cache.trim("test", None, |_| false, |_| {});
        assert!(!cache.has_picture(&1));

        // Re-requesting on the same screen counts as thrash.
        cache.note_miss(&1, &100, "test");
        assert_eq!(cache.thrash_count(), 1);

        // Evicting on epoch 10 then moving to epoch 11 is NOT thrash.
        cache.insert(2, 100, "b", 4);
        cache.trim("test", None, |_| false, |_| {});
        assert!(!cache.has_picture(&2));
        cache.begin_frame(11);
        cache.note_miss(&2, &100, "test");
        assert_eq!(cache.thrash_count(), 1);
    }
}
