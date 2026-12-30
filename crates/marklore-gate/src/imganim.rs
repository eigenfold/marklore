//! Demand-driven animated GIF decoding, forward worker, and shared memory budget.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

use gpui::{
    AnimatedImageFrame, AnimatedImageSource, AnimatedImageStep, BackgroundExecutor, DevicePixels,
    ImageId, ImageRepeat, ImageTimeline, Instant, RenderImage, Size, Task, WindowId,
    normalize_gif_delay, size,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::imgdecode::{needs_downsampling, raster_want_dims, resize_bgra_u8, scaled_dimensions};

struct BudgetState {
    static_bytes: usize,
    kept_bytes: usize,
    round_headroom_bytes: usize,
    working_bytes: usize,
}

/// Shared memory accounting between static images and animated streams.
///
/// Two kinds of memory are tracked separately:
/// - **Kept** (`static_bytes + kept_bytes`): files, timelines, atlas textures
///   across every window, CPU pixels not yet uploaded, and prefetched frames.
///   Bounded by `budget` (the store's existing limit).
/// - **Working** (`working_bytes`): active decoder canvases and transient
///   resize buffers. Counted and reported, bounded by structure (one active
///   decode at a time, released when a round is kept or goes out of sight),
///   and never triggers eviction of kept rounds.
///
/// Lock order: always `GifAnimStream::state` -> `AnimBudget::inner`.
pub(crate) struct AnimBudget {
    budget: usize,
    inner: Mutex<BudgetState>,
    pressure: OnceLock<async_channel::Sender<()>>,
}

impl AnimBudget {
    pub(crate) fn new(budget: usize) -> Arc<Self> {
        Arc::new(Self {
            budget,
            inner: Mutex::new(BudgetState {
                static_bytes: 0,
                kept_bytes: 0,
                round_headroom_bytes: 0,
                working_bytes: 0,
            }),
            pressure: OnceLock::new(),
        })
    }

    pub(crate) fn budget(&self) -> usize {
        self.budget
    }

    pub(crate) fn kept_bytes(&self) -> usize {
        self.inner.lock().unwrap().kept_bytes
    }

    #[cfg(feature = "shot")]
    pub(crate) fn working_bytes(&self) -> usize {
        self.inner.lock().unwrap().working_bytes
    }

    pub(crate) fn set_static_bytes(&self, bytes: usize) {
        self.inner.lock().unwrap().static_bytes = bytes;
    }

    pub(crate) fn pressure(&self) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.pressure.set(tx).expect("one cache per budget");
        rx
    }

    fn update_stream(
        &self,
        old_kept: usize,
        new_kept: usize,
        old_headroom: usize,
        new_headroom: usize,
        old_working: usize,
        new_working: usize,
    ) {
        let notify = {
            let mut s = self.inner.lock().unwrap();
            s.kept_bytes = s.kept_bytes.saturating_sub(old_kept).saturating_add(new_kept);
            s.round_headroom_bytes = s
                .round_headroom_bytes
                .saturating_sub(old_headroom)
                .saturating_add(new_headroom);
            s.working_bytes = s
                .working_bytes
                .saturating_sub(old_working)
                .saturating_add(new_working);
            new_kept > old_kept && s.static_bytes.saturating_add(s.kept_bytes) > self.budget
        };
        if notify && let Some(tx) = self.pressure.get() {
            let _ = tx.try_send(());
        }
    }

    /// Atomically reserves the finished size of a round so streams that cannot
    /// fit alongside other kept/claimed rounds decline at frame 0 instead of
    /// collecting frames and discarding them later.
    fn try_claim_round(
        &self,
        self_kept: usize,
        self_headroom: usize,
        finished_round_bytes: usize,
    ) -> Option<usize> {
        let mut s = self.inner.lock().unwrap();
        let other_kept = s.kept_bytes.saturating_sub(self_kept);
        let other_headroom = s.round_headroom_bytes.saturating_sub(self_headroom);
        let needed = finished_round_bytes.max(self_kept);
        let projected = s
            .static_bytes
            .saturating_add(other_kept)
            .saturating_add(other_headroom)
            .saturating_add(needed);
        if projected <= self.budget {
            let new_headroom = finished_round_bytes.saturating_sub(self_kept);
            s.round_headroom_bytes = other_headroom.saturating_add(new_headroom);
            Some(new_headroom)
        } else {
            None
        }
    }
}

/// RAII charge held while frame 0 is being decoded before entering `GifAnimStream`.
struct PendingCharge {
    budget: Arc<AnimBudget>,
    kept: usize,
    working: usize,
}

impl PendingCharge {
    fn new(budget: Arc<AnimBudget>, kept: usize, working: usize) -> Self {
        budget.update_stream(0, kept, 0, 0, 0, working);
        Self { budget, kept, working }
    }

    fn set_working(&mut self, working: usize) {
        self.budget.update_stream(0, 0, 0, 0, self.working, working);
        self.working = working;
    }

    fn disarm(&mut self) -> (usize, usize) {
        (std::mem::take(&mut self.kept), std::mem::take(&mut self.working))
    }
}

impl Drop for PendingCharge {
    fn drop(&mut self) {
        if self.kept != 0 || self.working != 0 {
            self.budget
                .update_stream(self.kept, 0, 0, 0, self.working, 0);
        }
    }
}

/// Logical dimensions, cumulative timeline, and repeat count parsed from a GIF
/// without decompressing any LZW image data.
pub(crate) struct GifHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) timeline: ImageTimeline,
    pub(crate) repeat: ImageRepeat,
}

pub(crate) fn parse_gif_header(bytes: &[u8]) -> Option<GifHeaderInfo> {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos = pos.saturating_add(3usize << ((packed & 0x07) + 1));
    }
    let skip_sub_blocks = |mut p: usize| -> Option<usize> {
        while p < bytes.len() {
            let n = bytes[p] as usize;
            p += 1;
            if n == 0 {
                return Some(p);
            }
            if p + n > bytes.len() {
                return None;
            }
            p += n;
        }
        None
    };

    let mut repeat: Option<ImageRepeat> = None;
    let mut pending_delay: Option<Duration> = None;
    let mut ends = Vec::new();
    let mut total = Duration::ZERO;

    let mut complete = false;
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => {
                complete = true;
                break;
            }
            0x21 => {
                pos += 1;
                if pos >= bytes.len() {
                    break;
                }
                let label = bytes[pos];
                pos += 1;
                if label == 0xF9 && pos + 5 <= bytes.len() && bytes[pos] == 4 {
                    let delay_cs = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
                    let raw = Duration::from_millis(u64::from(delay_cs).saturating_mul(10));
                    pending_delay = Some(normalize_gif_delay(raw));
                    let Some(end) = skip_sub_blocks(pos) else { break };
                    pos = end;
                } else if label == 0xFF
                    && pos + 12 <= bytes.len()
                    && bytes[pos] == 11
                    && (&bytes[pos + 1..pos + 12] == b"NETSCAPE2.0"
                        || &bytes[pos + 1..pos + 12] == b"ANIMEXTS1.0")
                {
                    pos += 12;
                    let mut first = true;
                    while pos < bytes.len() {
                        let sub_len = bytes[pos] as usize;
                        pos += 1;
                        if pos + sub_len > bytes.len() {
                            pos = bytes.len();
                            break;
                        }
                        if sub_len == 0 {
                            break;
                        }
                        if first && repeat.is_none() && sub_len >= 3 && bytes[pos] == 1 {
                            let count = u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]);
                            repeat = Some(if count == 0 {
                                ImageRepeat::Infinite
                            } else {
                                ImageRepeat::Finite(u32::from(count) + 1)
                            });
                        }
                        first = false;
                        pos += sub_len;
                    }
                } else {
                    let Some(end) = skip_sub_blocks(pos) else { break };
                    pos = end;
                }
            }
            0x2C => {
                if pos + 10 > bytes.len() {
                    break;
                }
                let local_packed = bytes[pos + 9];
                pos += 10;
                if local_packed & 0x80 != 0 {
                    pos = pos.saturating_add(3usize << ((local_packed & 0x07) + 1));
                }
                if pos >= bytes.len() {
                    break;
                }
                let Some(end) = skip_sub_blocks(pos + 1) else { break };
                let delay = pending_delay
                    .take()
                    .unwrap_or_else(|| normalize_gif_delay(Duration::ZERO));
                total = total.saturating_add(delay);
                ends.push(total);
                pos = end;
            }
            _ => break,
        }
    }

    Some(GifHeaderInfo {
        width,
        height,
        timeline: ImageTimeline::from_ends(ends),
        repeat: if complete {
            repeat.unwrap_or(ImageRepeat::Finite(1))
        } else {
            ImageRepeat::Finite(1)
        },
    })
}

/// Owned read-only byte slice wrapper so `Cursor<SharedBytes>` is `'static`.
#[derive(Clone)]
struct SharedBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

struct ActiveDecoder {
    next_index: usize,
    frames: image::Frames<'static>,
    last_good: Option<(usize, image::Frame)>,
}

fn open_gif_frames(raw_bytes: Arc<[u8]>, max_alloc: u64) -> Option<image::Frames<'static>> {
    use image::{AnimationDecoder as _, ImageDecoder as _};

    let mut decoder =
        image::codecs::gif::GifDecoder::new(Cursor::new(SharedBytes(raw_bytes))).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_GPU_TEXTURE_DIM);
    limits.max_image_height = Some(MAX_GPU_TEXTURE_DIM);
    limits.max_alloc = Some(max_alloc);
    decoder.set_limits(limits).ok()?;
    Some(decoder.into_frames())
}

/// Converts a decoded RGBA frame to a straight-BGRA `RenderImage` at `(out_w, out_h)`.
fn frame_to_render_image(
    mut frame: image::Frame,
    out_w: u32,
    out_h: u32,
) -> Option<Arc<RenderImage>> {
    let delay = frame.delay();
    let (fw, fh) = frame.buffer().dimensions();
    for pixel in frame.buffer_mut().chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buf = if fw != out_w || fh != out_h {
        resize_bgra_u8(frame.buffer().as_raw(), fw, fh, out_w, out_h)?
    } else {
        frame.into_buffer()
    };
    Some(Arc::new(RenderImage::new(vec![image::Frame::from_parts(
        buf, 0, 0, delay,
    )])))
}

type Dimensions = (u32, u32);

fn pixels((w, h): Dimensions) -> usize {
    (w as usize).saturating_mul(h as usize).saturating_mul(4)
}

/// Estimated transient decode + resize working memory for one frame step.
fn decode_scratch(natural: Dimensions, out: Dimensions) -> usize {
    let nat = pixels(natural);
    if out != natural {
        // local rect + decoded output + premultiplied alpha copy + intermediate row buffer
        nat.saturating_mul(3).saturating_add(
            (out.0 as usize)
                .saturating_mul(natural.1 as usize)
                .saturating_mul(4),
        )
    } else {
        // local rect + decoded output
        nat.saturating_mul(2)
    }
}

#[derive(Clone)]
pub(crate) struct DecoderPool(Arc<mpsc::Sender<Work>>);

impl DecoderPool {
    pub(crate) fn global() -> Option<Self> {
        // The last stream releases the sender. A later load starts a fresh thread.
        static THREAD: Mutex<Weak<mpsc::Sender<Work>>> = Mutex::new(Weak::new());
        let mut slot = THREAD.lock().unwrap();
        let queue = if let Some(queue) = slot.upgrade() {
            queue
        } else {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("marklore-gif-decode".into())
                .spawn(move || worker(rx))
                .ok()?;
            let tx = Arc::new(tx);
            *slot = Arc::downgrade(&tx);
            tx
        };
        Some(Self(queue))
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn isolated() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("marklore-gif-decode-test".into())
            .spawn(move || worker(rx))
            .expect("spawn test gif decode thread");
        Self(Arc::new(tx))
    }
}

struct Decoder {
    id: u64,
    queue: Arc<mpsc::Sender<Work>>,
}

impl Decoder {
    fn new(pool: DecoderPool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            queue: pool.0,
        }
    }

    fn release(&self) {
        let _ = self.queue.send(Work::Release(self.id));
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.release();
    }
}

enum Work {
    Open {
        id: u64,
        raw: Arc<[u8]>,
        max_alloc: u64,
        size: Dimensions,
        reply: async_channel::Sender<Arc<RenderImage>>,
    },
    Turn(Weak<GifAnimStream>),
    Release(u64),
}

fn worker(rx: mpsc::Receiver<Work>) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut decoders = HashMap::new();
    while let Ok(work) = rx.recv() {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        match work {
            Work::Open {
                id,
                raw,
                max_alloc,
                size,
                reply,
            } => {
                if reply.is_closed() {
                    continue;
                }
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let mut frames = open_gif_frames(raw, max_alloc)?;
                    let first = frame_to_render_image(frames.next()?.ok()?, size.0, size.1)?;
                    Some((
                        first,
                        ActiveDecoder {
                            frames,
                            next_index: 1,
                            last_good: None,
                        },
                    ))
                }));
                if let Ok(Some((first, decoder))) = result
                    && reply.try_send(first).is_ok()
                {
                    decoders.insert(id, decoder);
                }
            }
            Work::Release(id) => {
                decoders.remove(&id);
            }
            Work::Turn(stream) => {
                let Some(stream) = stream.upgrade() else {
                    continue;
                };
                let id = stream.decoder.id;
                let Some((req_gen, target)) = stream.begin_turn() else {
                    decoders.remove(&id);
                    continue;
                };
                let result = catch_unwind(AssertUnwindSafe(|| {
                    stream.decode_one(&mut decoders, target)
                }));
                let outcome = result.ok().flatten().unwrap_or(Outcome::Stopped(None));
                if matches!(outcome, Outcome::Stopped(_)) {
                    decoders.remove(&id);
                }
                let keep_decoder = stream.finish_turn(req_gen, target, outcome);
                if !keep_decoder {
                    decoders.remove(&id);
                }
            }
        }
    }
}

pub(crate) struct DecodedGif {
    decoder: Decoder,
    pub(crate) frame0: Arc<RenderImage>,
    pub(crate) raw_bytes: Arc<[u8]>,
    pub(crate) out_w: u32,
    pub(crate) out_h: u32,
    natural: Dimensions,
    max_alloc: u64,
    pub(crate) repeat: ImageRepeat,
    pub(crate) timeline: ImageTimeline,
    pending: PendingCharge,
}

impl DecodedGif {
    pub(crate) async fn open(
        raw_bytes: Arc<[u8]>,
        out_w: u32,
        out_h: u32,
        max_alloc: u64,
        header: GifHeaderInfo,
        budget: Arc<AnimBudget>,
    ) -> Option<Self> {
        let pool = DecoderPool::global()?;
        Self::open_with_pool(raw_bytes, out_w, out_h, max_alloc, header, budget, pool).await
    }

    pub(crate) async fn open_with_pool(
        raw_bytes: Arc<[u8]>,
        out_w: u32,
        out_h: u32,
        max_alloc: u64,
        header: GifHeaderInfo,
        budget: Arc<AnimBudget>,
        pool: DecoderPool,
    ) -> Option<Self> {
        let natural = (header.width, header.height);
        let kept_est = raw_bytes
            .len()
            .saturating_add(header.timeline.len().saturating_mul(std::mem::size_of::<Duration>()))
            .saturating_add(pixels((out_w, out_h)));
        let open_working = pixels(natural).saturating_add(decode_scratch(natural, (out_w, out_h)));
        let mut pending = PendingCharge::new(budget, kept_est, open_working);

        let decoder = Decoder::new(pool);
        let (reply, rx) = async_channel::bounded(1);
        decoder
            .queue
            .send(Work::Open {
                id: decoder.id,
                raw: raw_bytes.clone(),
                size: (out_w, out_h),
                max_alloc,
                reply,
            })
            .ok()?;
        let frame0 = rx.recv().await.ok()?;
        // Transient decode/resize scratch is freed once frame 0 returns; only the live canvas remains.
        pending.set_working(pixels(natural));
        Some(Self {
            decoder,
            frame0,
            raw_bytes,
            out_w,
            out_h,
            natural,
            max_alloc,
            timeline: header.timeline,
            repeat: header.repeat,
            pending,
        })
    }

    pub(crate) fn into_stream(mut self, budget: Arc<AnimBudget>) -> Arc<GifAnimStream> {
        let (initial_kept, initial_working) = if Arc::ptr_eq(&self.pending.budget, &budget) {
            self.pending.disarm()
        } else {
            (0, 0)
        };
        let current = CurrentFrame {
            key: Target {
                index: 0,
                size: (self.out_w, self.out_h),
            },
            version: 1,
            pixels: Some(self.frame0),
            uploaded_by: HashSet::new(),
        };
        let count = self.timeline.len();
        let stream = Arc::new_cyclic(|weak| GifAnimStream {
            weak: weak.clone(),
            id: current.pixels.as_ref().unwrap().id,
            decoder: self.decoder,
            raw: self.raw_bytes,
            natural: self.natural,
            max_alloc: self.max_alloc,
            timeline: self.timeline,
            count,
            budget,
            #[cfg(test)]
            idle: std::sync::Condvar::new(),
            state: Mutex::new(Playback {
                current,
                next_version: 2,
                next: None,
                last_good: None,
                kept: Vec::new(),
                keeping_round: false,
                retention_epoch: 1,
                atlas_bytes_by_window: HashMap::new(),
                clock: None,
                shown_round: 0,
                decode_ema: normalize_gif_delay(Duration::ZERO),
                repeat: self.repeat,
                stopped: None,
                failed_size: None,
                placements: Vec::new(),
                request: None,
                request_gen: 0,
                worker_busy: false,
                decoder_live: true,
                working_scratch: 0,
                kept_bytes: initial_kept,
                round_headroom: 0,
                working_bytes: initial_working,
                decoded: 1,
                #[cfg(test)]
                hook: None,
                #[cfg(test)]
                hook_each: None,
                #[cfg(test)]
                force_resize_fail: false,
                #[cfg(test)]
                shown_sample: None,
            }),
        });
        stream.account(&mut stream.state.lock().unwrap());
        stream
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Target {
    index: usize,
    size: Dimensions,
}

#[derive(Clone)]
struct DecodedFrame {
    key: Target,
    image: Arc<RenderImage>,
    late: bool,
}

struct CurrentFrame {
    key: Target,
    version: u64,
    /// Present until every live visible window has confirmed atlas upload.
    pixels: Option<Arc<RenderImage>>,
    uploaded_by: HashSet<WindowId>,
}

struct Clock {
    anchor: Instant,
    base_elapsed: Duration,
}

struct Placement {
    window_id: WindowId,
    size: Weak<Size<DevicePixels>>,
}

enum Outcome {
    Progress,
    Ready(Target, Arc<RenderImage>),
    ResizeFailed(Dimensions),
    Stopped(Option<(Target, Arc<RenderImage>)>),
}

struct Request {
    token: u64,
    target: Target,
    waiters: Vec<async_channel::Sender<()>>,
    requested_at: Instant,
    due_at: Instant,
    executor: BackgroundExecutor,
}

impl Request {
    fn wanted(&mut self) -> bool {
        self.waiters.retain(|tx| !tx.is_closed());
        !self.waiters.is_empty()
    }
}

struct Playback {
    current: CurrentFrame,
    next_version: u64,
    next: Option<DecodedFrame>,
    /// Most recently decoded valid frame at `current.key.size`, retained so a
    /// corrupt subsequent frame never falls back to an older picture.
    last_good: Option<(Target, Arc<RenderImage>)>,
    /// Presence flags for kept atlas frames (allocated only while `keeping_round`).
    kept: Vec<bool>,
    keeping_round: bool,
    retention_epoch: u64,
    atlas_bytes_by_window: HashMap<WindowId, usize>,
    clock: Option<Clock>,
    shown_round: u32,
    decode_ema: Duration,
    repeat: ImageRepeat,
    stopped: Option<usize>,
    failed_size: Option<Dimensions>,
    placements: Vec<Placement>,
    request: Option<Request>,
    request_gen: u64,
    worker_busy: bool,
    decoder_live: bool,
    working_scratch: usize,
    kept_bytes: usize,
    round_headroom: usize,
    working_bytes: usize,
    decoded: u64,
    #[cfg(test)]
    hook: Option<Box<dyn FnMut() + Send>>,
    #[cfg(test)]
    hook_each: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    force_resize_fail: bool,
    #[cfg(test)]
    shown_sample: Option<(Dimensions, [u8; 4])>,
}

pub(crate) struct GifAnimStream {
    weak: Weak<Self>,
    decoder: Decoder,
    id: ImageId,
    raw: Arc<[u8]>,
    natural: Dimensions,
    max_alloc: u64,
    budget: Arc<AnimBudget>,
    timeline: ImageTimeline,
    count: usize,
    #[cfg(test)]
    idle: std::sync::Condvar,
    state: Mutex<Playback>,
}

impl Drop for GifAnimStream {
    fn drop(&mut self) {
        let p = self.state.get_mut().unwrap();
        self.budget.update_stream(
            p.kept_bytes,
            0,
            p.round_headroom,
            0,
            p.working_bytes,
            0,
        );
    }
}

impl GifAnimStream {
    pub(crate) fn image_id(&self) -> ImageId {
        self.id
    }

    pub(crate) fn raw_bytes(&self) -> Arc<[u8]> {
        self.raw.clone()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn current_size_and_upgrading(&self, displayed_dev: (i32, i32)) -> ((i32, i32), bool) {
        let p = self.state.lock().unwrap();
        let cur = (p.current.key.size.0 as i32, p.current.key.size.1 as i32);
        let req_size = p.request.as_ref().map(|r| (r.target.size.0 as i32, r.target.size.1 as i32));
        let want_dev = displayed_dev;
        let upgrading = req_size.is_some_and(|s| s != cur)
            || (p.failed_size.is_none()
                && (cur.0 + 1 < want_dev.0.min(self.natural.0 as i32)
                    || cur.1 + 1 < want_dev.1.min(self.natural.1 as i32)));
        (cur, upgrading)
    }

    pub(crate) fn has_kept_frames(&self) -> bool {
        self.state.lock().unwrap().kept.iter().any(|&k| k)
    }

    /// Drops all kept round frames and returns the approximate atlas bytes freed.
    pub(crate) fn evict_kept_frames(&self) -> usize {
        let mut p = self.state.lock().unwrap();
        let kept_count = p.kept.iter().filter(|&&k| k).count();
        let windows = p.atlas_bytes_by_window.len().max(1);
        let freed = kept_count
            .saturating_sub(usize::from(p.kept.get(p.current.key.index) == Some(&true)))
            .saturating_mul(pixels(p.current.key.size))
            .saturating_mul(windows);
        if p.keeping_round || !p.kept.is_empty() {
            p.keeping_round = false;
            p.kept.clear();
            p.kept.shrink_to_fit();
            p.retention_epoch = p.retention_epoch.wrapping_add(1);
            self.account(&mut p);
        }
        freed
    }

    fn fixed_bytes(&self) -> usize {
        self.raw
            .len()
            .saturating_add(self.count.saturating_mul(std::mem::size_of::<Duration>()))
    }

    fn round_finished_bytes(&self, p: &Playback, size: Dimensions) -> usize {
        let windows = p.atlas_bytes_by_window.len().max(1);
        self.fixed_bytes()
            .saturating_add(self.count)
            .saturating_add(self.count.saturating_mul(pixels(size)).saturating_mul(windows))
    }

    fn prefetch_lead(&self, p: &Playback) -> Duration {
        p.decode_ema.max(normalize_gif_delay(Duration::ZERO))
    }

    fn all_live_windows_uploaded(p: &Playback) -> bool {
        let mut any = false;
        for pl in &p.placements {
            if pl.size.strong_count() != 0 {
                any = true;
                if !p.current.uploaded_by.contains(&pl.window_id) {
                    return false;
                }
            }
        }
        any
    }

    fn account(&self, p: &mut Playback) {
        let atlas_total = p
            .atlas_bytes_by_window
            .values()
            .copied()
            .fold(0usize, usize::saturating_add);
        let current_cpu = p
            .current
            .pixels
            .as_ref()
            .map_or(0, |_| pixels(p.current.key.size));
        let next_cpu = p.next.as_ref().map_or(0, |n| pixels(n.key.size));
        let kept_index_bytes = p.kept.capacity();
        let new_kept = self
            .fixed_bytes()
            .saturating_add(kept_index_bytes)
            .saturating_add(atlas_total)
            .saturating_add(current_cpu)
            .saturating_add(next_cpu);
        let new_headroom = if p.keeping_round {
            self.round_finished_bytes(p, p.current.key.size)
                .saturating_sub(new_kept)
        } else {
            0
        };
        let last_good_cpu = p.last_good.as_ref().map_or(0, |(k, _)| pixels(k.size));
        let new_working = usize::from(p.decoder_live)
            .saturating_mul(pixels(self.natural))
            .saturating_add(p.working_scratch)
            .saturating_add(last_good_cpu);
        self.budget.update_stream(
            p.kept_bytes,
            new_kept,
            p.round_headroom,
            new_headroom,
            p.working_bytes,
            new_working,
        );
        p.kept_bytes = new_kept;
        p.round_headroom = new_headroom;
        p.working_bytes = new_working;
        #[cfg(test)]
        if p.request.is_none() && !p.worker_busy {
            self.idle.notify_all();
        }
    }

    fn release_decoder(&self, p: &mut Playback) {
        if p.decoder_live {
            self.decoder.release();
            p.decoder_live = false;
        }
        p.working_scratch = 0;
    }

    fn clear_kept(&self, p: &mut Playback) {
        if p.keeping_round || !p.kept.is_empty() {
            p.keeping_round = false;
            p.kept.clear();
            p.kept.shrink_to_fit();
            p.retention_epoch = p.retention_epoch.wrapping_add(1);
        }
    }

    fn try_start_keeping_round(&self, p: &mut Playback, size: Dimensions) -> bool {
        if p.keeping_round {
            return true;
        }
        let finished = self.round_finished_bytes(p, size);
        if let Some(headroom) = self
            .budget
            .try_claim_round(p.kept_bytes, p.round_headroom, finished)
        {
            p.round_headroom = headroom;
            p.keeping_round = true;
            p.kept = vec![false; self.count];
            if let Some(slot) = p.kept.get_mut(p.current.key.index) {
                *slot = true;
            }
            true
        } else {
            false
        }
    }

    fn begin_turn(&self) -> Option<(u64, Target)> {
        let mut p = self.state.lock().unwrap();
        if !p.request.as_mut().is_some_and(Request::wanted) {
            p.request = None;
            p.worker_busy = false;
            p.decoder_live = false;
            p.working_scratch = 0;
            p.last_good = None;
            self.account(&mut p);
            return None;
        }
        let (req_gen, target) = {
            let r = p.request.as_ref()?;
            (r.token, r.target)
        };
        p.decoder_live = true;
        p.working_scratch = decode_scratch(self.natural, target.size);
        self.account(&mut p);
        Some((req_gen, target))
    }

    fn decode_one(
        &self,
        decoders: &mut HashMap<u64, ActiveDecoder>,
        target: Target,
    ) -> Option<Outcome> {
        #[cfg(test)]
        let force_resize_fail = {
            let (mut hook, hook_each, fail) = {
                let mut p = self.state.lock().unwrap();
                (p.hook.take(), p.hook_each.clone(), p.force_resize_fail)
            };
            if let Some(mut h) = hook.take() {
                h();
            }
            if let Some(h) = hook_each {
                h();
            }
            fail
        };
        let id = self.decoder.id;
        if decoders.get(&id).is_none_or(|d| d.next_index > target.index) {
            decoders.remove(&id);
            decoders.insert(
                id,
                ActiveDecoder {
                    frames: open_gif_frames(self.raw.clone(), self.max_alloc)?,
                    next_index: 0,
                    last_good: None,
                },
            );
        }
        let d = decoders.get_mut(&id)?;
        let convert = |index, frame: image::Frame| -> Option<(Target, Arc<RenderImage>)> {
            #[cfg(test)]
            if force_resize_fail && target.size != self.natural {
                return None;
            }
            let image = frame_to_render_image(frame, target.size.0, target.size.1)?;
            Some((Target { index, ..target }, image))
        };
        let index = d.next_index;
        let Some(Ok(frame)) = d.frames.next() else {
            return Some(Outcome::Stopped(
                d.last_good.take().and_then(|(i, f)| convert(i, f)),
            ));
        };
        d.next_index += 1;
        if index == target.index {
            d.last_good = None;
            let Some((key, image)) = convert(index, frame) else {
                return Some(Outcome::ResizeFailed(target.size));
            };
            Some(Outcome::Ready(key, image))
        } else {
            d.last_good = Some((index, frame));
            Some(Outcome::Progress)
        }
    }

    fn ensure_queued(&self, p: &mut Playback) {
        if p.worker_busy {
            return;
        }
        if self.decoder.queue.send(Work::Turn(self.weak.clone())).is_ok() {
            p.worker_busy = true;
        } else {
            p.stopped = Some(p.current.key.index);
            p.request = None;
            p.decoder_live = false;
            p.working_scratch = 0;
        }
    }

    fn record_decode_sample(&self, p: &mut Playback, sample: Duration) {
        if sample > p.decode_ema {
            p.decode_ema = sample;
        } else {
            p.decode_ema = Duration::from_nanos(
                ((p.decode_ema.as_nanos() * 3 + sample.as_nanos()) / 4) as u64,
            );
        }
    }

    /// Returns `true` if the worker should keep the open `ActiveDecoder`.
    fn finish_turn(&self, req_gen: u64, req_target: Target, outcome: Outcome) -> bool {
        let mut p = self.state.lock().unwrap();
        p.worker_busy = false;
        p.working_scratch = 0;
        // Work done counts, also when nobody waits for the answer any more.
        if matches!(outcome, Outcome::Ready(..) | Outcome::Progress) {
            p.decoded += 1;
        }

        let req_matches = p
            .request
            .as_mut()
            .is_some_and(|r| r.wanted() && r.token == req_gen);
        if !req_matches {
            if let Outcome::Ready(key, image) = outcome
                && key.size == p.current.key.size
            {
                p.last_good = Some((key, image));
            }
            let keep = if p.request.as_mut().is_some_and(Request::wanted) {
                self.ensure_queued(&mut p);
                true
            } else {
                p.request = None;
                p.last_good = None;
                p.decoder_live = false;
                false
            };
            self.account(&mut p);
            return keep;
        }

        let keep_decoder = match outcome {
            Outcome::Stopped(last) => {
                p.decoder_live = false;
                let final_frame = last.or_else(|| p.last_good.take());
                if let Some((key, image)) = final_frame {
                    p.stopped = Some(key.index);
                    p.failed_size = Some(req_target.size);
                    if key == p.current.key {
                        if p.current.pixels.is_none() && p.current.uploaded_by.is_empty() {
                            p.current.pixels = Some(image);
                        }
                    } else {
                        p.next = Some(DecodedFrame {
                            key,
                            image,
                            late: false,
                        });
                    }
                } else {
                    p.stopped = Some(p.current.key.index);
                    p.failed_size = Some(req_target.size);
                }
                p.repeat = ImageRepeat::Finite(1);
                self.clear_kept(&mut p);
                p.request = None;
                false
            }
            Outcome::ResizeFailed(bad_size) => {
                p.failed_size = Some(bad_size);
                p.request = None;
                p.decoder_live
            }
            Outcome::Ready(key, image) => {
                let (finished_at, requested_at, due_at) = {
                    let r = p.request.as_ref().unwrap();
                    (r.executor.now(), r.requested_at, r.due_at)
                };
                self.record_decode_sample(&mut p, finished_at.saturating_duration_since(requested_at));
                p.last_good = None;
                if key == p.current.key {
                    // Re-decode requested after atlas loss for the currently displayed frame.
                    p.current.pixels = Some(image);
                    p.current.uploaded_by.clear();
                    p.request = None;
                } else if key == req_target {
                    let late = key.size == p.current.key.size
                        && p.clock.is_some()
                        && finished_at >= due_at
                        && self.due(&p, finished_at).0 != key.index;
                    p.next = Some(DecodedFrame { key, image, late });
                    // Dropping all senders notifies every waiting window.
                    p.request = None;
                } else {
                    self.ensure_queued(&mut p);
                }
                p.decoder_live
            }
            Outcome::Progress => {
                p.working_scratch = pixels(self.natural);
                self.ensure_queued(&mut p);
                true
            }
        };
        self.account(&mut p);
        keep_decoder
    }

    fn subscribe(
        &self,
        p: &mut Playback,
        target: Target,
        requested_at: Instant,
        due_at: Instant,
        executor: &BackgroundExecutor,
    ) -> Task<()> {
        let (tx, rx) = async_channel::bounded(1);
        if let Some(r) = &mut p.request {
            if r.target != target {
                p.request_gen = p.request_gen.wrapping_add(1);
                r.token = p.request_gen;
                r.target = target;
                r.requested_at = requested_at;
                r.due_at = due_at;
            }
            r.waiters.retain(|t| !t.is_closed());
            r.waiters.push(tx);
        } else {
            p.request_gen = p.request_gen.wrapping_add(1);
            p.request = Some(Request {
                token: p.request_gen,
                target,
                waiters: vec![tx],
                requested_at,
                due_at,
                executor: executor.clone(),
            });
        }
        self.ensure_queued(p);
        executor.spawn(async move {
            let _ = rx.recv().await;
        })
    }

    fn wanted_size(&self, p: &Playback) -> Dimensions {
        let current = p.current.key.size;
        let mut largest = Size::<DevicePixels>::default();
        for pl in &p.placements {
            if let Some(sz) = pl.size.upgrade() {
                largest.width.0 = largest.width.0.max(sz.width.0);
                largest.height.0 = largest.height.0.max(sz.height.0);
            }
        }
        let (w, h) = self.natural;
        let (x, y, dim) = raster_want_dims(largest, w, h);
        let old = size(DevicePixels(current.0 as i32), DevicePixels(current.1 as i32));
        if old.width.0 + 1 < x || old.height.0 + 1 < y || needs_downsampling(old, largest) {
            let (width, height, _) = scaled_dimensions(w, h, dim);
            if p.failed_size != Some((width, height))
                && pixels((width, height)) <= self.budget.budget()
            {
                return (width, height);
            }
        }
        current
    }

    fn due(&self, p: &Playback, now: Instant) -> (usize, Option<Duration>) {
        if let Some(last) = p.stopped {
            return (last, None);
        }
        let Some(ref clock) = p.clock else {
            return (0, None);
        };
        let elapsed = clock
            .base_elapsed
            .saturating_add(now.saturating_duration_since(clock.anchor));
        self.timeline.at(p.repeat, elapsed)
    }

    fn show(&self, p: &mut Playback, target: Target) {
        if p.current.key == target {
            return;
        }
        let (pixels_opt, uploaded_by) = if p
            .next
            .as_ref()
            .is_some_and(|pic| pic.key == target)
        {
            let pic = p.next.take().unwrap();
            #[cfg(test)]
            {
                p.shown_sample = pic
                    .image
                    .as_bytes(0)
                    .and_then(|raw| raw.first_chunk::<4>())
                    .map(|px| (target.size, *px));
            }
            (Some(pic.image), HashSet::new())
        } else if p.current.key.size == target.size
            && p.kept.get(target.index) == Some(&true)
        {
            (
                None,
                p.atlas_bytes_by_window.keys().copied().collect(),
            )
        } else {
            return;
        };

        let previous_key = p.current.key;
        let next_version = if previous_key.size == target.size {
            p.current.version
        } else {
            let v = p.next_version;
            p.next_version = p.next_version.wrapping_add(1);
            v
        };
        p.current = CurrentFrame {
            key: target,
            version: next_version,
            pixels: pixels_opt,
            uploaded_by,
        };
        if previous_key.size == target.size && p.keeping_round {
            if let Some(slot) = p.kept.get_mut(previous_key.index) {
                *slot = true;
            }
            if let Some(slot) = p.kept.get_mut(target.index) {
                *slot = true;
            }
            if p.kept.len() == self.count && p.kept.iter().all(|&k| k) {
                self.release_decoder(p);
            }
        } else {
            self.clear_kept(p);
            p.retention_epoch = p.retention_epoch.wrapping_add(1);
        }
    }

    #[cfg(test)]
    pub(crate) fn reported_bytes(&self) -> usize {
        self.state.lock().unwrap().kept_bytes
    }

    #[cfg(test)]
    pub(crate) fn working_bytes(&self) -> usize {
        self.state.lock().unwrap().working_bytes
    }
}

impl AnimatedImageSource for GifAnimStream {
    fn image_id(&self) -> ImageId {
        self.id
    }

    fn display_size(&self, window_id: WindowId, placement: &Arc<Size<DevicePixels>>) {
        let mut p = self.state.lock().unwrap();
        p.placements.retain(|pl| pl.size.strong_count() != 0);
        p.placements.push(Placement {
            window_id,
            size: Arc::downgrade(placement),
        });
    }

    fn on_placements_changed(&self, _window_id: WindowId) {
        let mut p = self.state.lock().unwrap();
        p.placements.retain(|pl| pl.size.strong_count() != 0);
        if p.placements.is_empty() {
            p.next = None;
            p.last_good = None;
            p.request = None;
            p.request_gen = p.request_gen.wrapping_add(1);
            self.release_decoder(&mut p);
            if !p.current.uploaded_by.is_empty() {
                p.current.pixels = None;
            }
            self.account(&mut p);
        } else if !p.current.uploaded_by.is_empty() && Self::all_live_windows_uploaded(&p) {
            p.current.pixels = None;
            self.account(&mut p);
        }
    }

    fn step(
        &self,
        now: Instant,
        reduce_motion: bool,
        executor: Option<&BackgroundExecutor>,
    ) -> AnimatedImageStep {
        let mut p = self.state.lock().unwrap();
        if !reduce_motion && executor.is_some() {
            p.clock.get_or_insert(Clock {
                anchor: now,
                base_elapsed: Duration::ZERO,
            });
        }
        let wanted = self.wanted_size(&p);

        // If the decoder fell behind and finished a valid forward frame, rebase
        // the clock to that frame so playback advances smoothly instead of
        // stalling on frame 0 or discarding every decoded frame.
        let mut rebased_round = false;
        if !reduce_motion
            && p.stopped.is_none()
            && p.current.key.size == wanted
            && let Some(ref ready) = p.next
            && ready.late
            && ready.key.size == wanted
            && ready.key.index != p.current.key.index
        {
            let ready_index = ready.key.index;
            if ready_index < p.current.key.index {
                p.shown_round = p.shown_round.saturating_add(1);
                rebased_round = true;
            }
            let base_elapsed = self
                .timeline
                .cycle()
                .saturating_mul(p.shown_round)
                .saturating_add(self.timeline.frame_start(ready_index));
            p.clock = Some(Clock {
                anchor: now,
                base_elapsed,
            });
        }

        let (index, mut next_delay) = if reduce_motion {
            (0, None)
        } else {
            self.due(&p, now)
        };
        let target = Target {
            index,
            size: wanted,
        };
        let mut decode_ready = None;
        if let Some(executor) = executor {
            let prev_index = p.current.key.index;
            self.show(&mut p, target);
            if !rebased_round
                && p.current.key.index < prev_index
                && !reduce_motion
                && p.stopped.is_none()
            {
                p.shown_round = p.shown_round.saturating_add(1);
            }

            if !reduce_motion
                && p.stopped.is_none()
                && p.current.key == target
                && !p.keeping_round
                && p.kept.is_empty()
            {
                self.try_start_keeping_round(&mut p, target.size);
            }

            let mut prefetch_due_at = now;
            let fetch = if p.current.key != target {
                if !reduce_motion
                    && p.stopped.is_none()
                    && p.current.key.size == wanted
                    && let Some(r) = &p.request
                    && r.target.size == wanted
                    && r.target.index != p.current.key.index
                {
                    // Keep the in-flight forward decode instead of discarding it.
                    prefetch_due_at = r.due_at;
                    Some(r.target)
                } else {
                    Some(target)
                }
            } else if let Some(remaining) = next_delay {
                let upcoming = (index + 1) % self.count;
                if p.kept.get(upcoming) == Some(&true) {
                    None
                } else {
                    let lead = self.prefetch_lead(&p);
                    if remaining <= lead
                        || p.next
                            .as_ref()
                            .is_some_and(|n| n.key.index == upcoming && n.key.size == target.size)
                        || p.request
                            .as_ref()
                            .is_some_and(|r| r.target.index == upcoming && r.target.size == target.size)
                    {
                        prefetch_due_at = now + remaining;
                        Some(Target {
                            index: upcoming,
                            ..target
                        })
                    } else {
                        next_delay = Some(remaining.saturating_sub(lead));
                        None
                    }
                }
            } else {
                self.clear_kept(&mut p);
                if p.request
                    .as_ref()
                    .is_none_or(|r| r.target != p.current.key)
                {
                    p.request = None;
                    p.request_gen = p.request_gen.wrapping_add(1);
                    p.last_good = None;
                    self.release_decoder(&mut p);
                }
                None
            };

            if p.next
                .as_ref()
                .is_some_and(|next| Some(next.key) != fetch)
            {
                p.next = None;
            }
            if let Some(fetch) = fetch
                && p.next.is_none()
            {
                decode_ready = Some(self.subscribe(&mut p, fetch, now, prefetch_due_at, executor));
            }
            self.account(&mut p);
        }
        AnimatedImageStep {
            frame: AnimatedImageFrame {
                frame_index: p.current.key.index,
                version: p.current.version,
                image: p.current.pixels.clone(),
                image_frame_index: 0,
            },
            next_delay,
            decode_ready,
        }
    }

    fn frame_uploaded(
        &self,
        window_id: WindowId,
        frame_index: usize,
        version: u64,
        window_atlas_bytes: usize,
    ) {
        let mut p = self.state.lock().unwrap();
        p.atlas_bytes_by_window.insert(window_id, window_atlas_bytes);
        if p.keeping_round && p.atlas_bytes_by_window.len() > 1 {
            let finished = self.round_finished_bytes(&p, p.current.key.size);
            if let Some(headroom) = self
                .budget
                .try_claim_round(p.kept_bytes, p.round_headroom, finished)
            {
                p.round_headroom = headroom;
            } else {
                self.clear_kept(&mut p);
            }
        }
        if p.current.key.index == frame_index && p.current.version == version {
            p.current.uploaded_by.insert(window_id);
            if Self::all_live_windows_uploaded(&p) {
                p.current.pixels = None;
            }
        }
        self.account(&mut p);
    }

    fn atlas_bytes_changed(&self, window_id: WindowId, window_atlas_bytes: usize) {
        let mut p = self.state.lock().unwrap();
        if window_atlas_bytes == 0 {
            p.atlas_bytes_by_window.remove(&window_id);
            p.current.uploaded_by.remove(&window_id);
        } else {
            p.atlas_bytes_by_window.insert(window_id, window_atlas_bytes);
        }
        self.account(&mut p);
    }

    fn request_pixels(
        &self,
        frame_index: usize,
        executor: &BackgroundExecutor,
    ) -> Option<Task<()>> {
        let mut p = self.state.lock().unwrap();
        if p.current.key.index == frame_index && p.current.pixels.is_some() {
            return Some(Task::ready(()));
        }
        if p.next
            .as_ref()
            .is_some_and(|n| n.key.index == frame_index && n.key.size == p.current.key.size)
        {
            return Some(Task::ready(()));
        }
        let now = executor.now();
        // A frame whose time has passed is not read again while the one that
        // replaces it is on its way.
        let (due, _) = self.due(&p, now);
        let target = match &p.request {
            Some(r) if due != frame_index && r.target.index == due => r.target,
            _ => Target {
                index: frame_index,
                size: p.current.key.size,
            },
        };
        Some(self.subscribe(&mut p, target, now, now, executor))
    }

    fn next_delay(&self, now: Instant) -> Option<Duration> {
        let p = self.state.lock().unwrap();
        let (target, delay) = self.due(&p, now);
        if target != p.current.key.index && p.request.is_none() {
            Some(Duration::ZERO)
        } else if let Some(remaining) = delay
            && p.next.is_none()
            && p.request.is_none()
            && p.kept.get((target + 1) % self.count) != Some(&true)
        {
            let lead = self.prefetch_lead(&p);
            if remaining > lead {
                Some(remaining.saturating_sub(lead))
            } else {
                Some(Duration::ZERO)
            }
        } else {
            delay
        }
    }

    fn is_frame_retained(&self, frame_index: usize) -> bool {
        let p = self.state.lock().unwrap();
        p.current.key.index == frame_index || p.kept.get(frame_index) == Some(&true)
    }

    fn retention_epoch(&self) -> Option<u64> {
        Some(self.state.lock().unwrap().retention_epoch)
    }
}

#[cfg(all(test, feature = "shot"))]
impl GifAnimStream {
    pub(crate) fn on_decode(&self, hook: impl FnMut() + Send + 'static) {
        self.state.lock().unwrap().hook = Some(Box::new(hook));
    }

    pub(crate) fn on_decode_each(&self, hook: impl Fn() + Send + Sync + 'static) {
        self.state.lock().unwrap().hook_each = Some(Arc::new(hook));
    }

    pub(crate) fn clear_decode_hook(&self) {
        let mut p = self.state.lock().unwrap();
        p.hook = None;
        p.hook_each = None;
    }

    pub(crate) fn set_force_resize_fail(&self, fail: bool) {
        self.state.lock().unwrap().force_resize_fail = fail;
    }

    pub(crate) fn wait_for_decode(&self, timeout: Duration) -> bool {
        let p = self.state.lock().unwrap();
        let waited = p.request.is_some() || p.worker_busy;
        let (p, _) = self
            .idle
            .wait_timeout_while(p, timeout, |p| p.request.is_some() || p.worker_busy)
            .unwrap();
        assert!(p.request.is_none() && !p.worker_busy, "decoder did not finish");
        waited
    }

    pub(crate) fn decoded_frame_count(&self) -> u64 {
        self.state.lock().unwrap().decoded
    }

    pub(crate) fn current_frame_index(&self) -> usize {
        self.state.lock().unwrap().current.key.index
    }

    pub(crate) fn kept_frame_count(&self) -> usize {
        self.state.lock().unwrap().kept.iter().filter(|&&k| k).count()
    }
}

#[cfg(test)]
impl GifAnimStream {
    pub(crate) fn repeat(&self) -> ImageRepeat {
        self.state.lock().unwrap().repeat
    }
}

#[cfg(all(test, feature = "shot"))]
impl GifAnimStream {
    pub(crate) fn has_cpu_pixels(&self) -> bool {
        self.state.lock().unwrap().current.pixels.is_some()
    }

    pub(crate) fn has_next_frame(&self) -> bool {
        self.state.lock().unwrap().next.is_some()
    }

    pub(crate) fn current_size(&self) -> (u32, u32) {
        self.state.lock().unwrap().current.key.size
    }

    pub(crate) fn current_version(&self) -> u64 {
        self.state.lock().unwrap().current.version
    }

    /// Size and first pixel of the newest decoded frame that was put on show.
    pub(crate) fn shown_sample(&self) -> Option<((u32, u32), [u8; 4])> {
        self.state.lock().unwrap().shown_sample
    }

    pub(crate) fn worker_busy(&self) -> bool {
        self.state.lock().unwrap().worker_busy
    }

    pub(crate) fn only_current(&self) -> bool {
        let p = self.state.lock().unwrap();
        p.request.is_none()
            && !p.worker_busy
            && !p.decoder_live
            && p.next.is_none()
            && !p.kept.iter().any(|&k| k)
    }
}

#[cfg(test)]
impl GifAnimStream {
    /// Headless helper for verifying a later frame in non-`shot` unit tests.
    pub(crate) fn decode_frame_for_test(&self, index: usize, out_w: u32, out_h: u32) -> Arc<RenderImage> {
        let mut frames = open_gif_frames(self.raw.clone(), self.max_alloc).expect("open gif");
        for i in 0..index {
            let _ = frames.next().expect("frame").expect("decode");
            let _ = i;
        }
        let frame = frames.next().expect("target frame").expect("decode target");
        frame_to_render_image(frame, out_w, out_h).expect("convert target frame")
    }
}
