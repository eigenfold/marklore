//! Demand-driven animated GIF decoding, forward worker, and shared memory budget.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

use gpui::{
    AnimatedImageFrame, AnimatedImageSource, AnimatedImageStep, BackgroundExecutor, DevicePixels,
    ImageId, ImageRepeat, ImageTimeline, Instant, RenderImage, Size, WindowId,
    normalize_gif_delay, size,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::imgdecode::{needs_downsampling, raster_want_dims, resize_bgra_u8, scaled_dimensions};

struct BudgetState {
    static_bytes: usize,
    in_transfer: usize,
    kept_bytes: usize,
    round_headroom_bytes: usize,
    working_bytes: usize,
}

impl BudgetState {
    fn committed(&self) -> usize {
        self.static_bytes.saturating_add(self.kept_bytes).saturating_add(self.round_headroom_bytes)
    }

    fn fits(&self, limit: usize, releasing: usize, adding: usize) -> bool {
        self.committed()
            .saturating_add(self.in_transfer)
            .saturating_sub(releasing)
            .saturating_add(adding) <= limit
    }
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
                in_transfer: 0,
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
        let s = self.inner.lock().unwrap();
        s.kept_bytes.saturating_add(s.in_transfer)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn working_bytes(&self) -> usize {
        self.inner.lock().unwrap().working_bytes
    }

    pub(crate) fn set_static_bytes(&self, bytes: usize) {
        let mut s = self.inner.lock().unwrap();
        let grew = bytes > s.static_bytes;
        s.static_bytes = bytes;
        let over = grew && s.committed() > self.budget;
        drop(s);
        self.notify_pressure(over);
    }

    pub(crate) fn committed(&self) -> usize {
        self.inner.lock().unwrap().committed()
    }

    fn notify_pressure(&self, needed: bool) {
        if needed && let Some(tx) = self.pressure.get() {
            let _ = tx.try_send(());
        }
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
        transfer: (usize, usize),
    ) {
        let notify = {
            let mut s = self.inner.lock().unwrap();
            s.in_transfer = s.in_transfer.saturating_sub(transfer.0).saturating_add(transfer.1);
            let old = old_kept.saturating_add(old_headroom);
            let new = new_kept.saturating_add(new_headroom);
            s.kept_bytes = s.kept_bytes.saturating_sub(old_kept).saturating_add(new_kept);
            s.round_headroom_bytes = s
                .round_headroom_bytes
                .saturating_sub(old_headroom)
                .saturating_add(new_headroom);
            s.working_bytes = s
                .working_bytes
                .saturating_sub(old_working)
                .saturating_add(new_working);
            new > old && s.committed() > self.budget
        };
        self.notify_pressure(notify);
    }

    /// Reserve optional work before dispatch. A promise becomes actual bytes
    /// under this same lock, never an uncharged gap between the two.
    fn try_claim(
        &self,
        self_kept: usize,
        self_headroom: usize,
        total: usize,
    ) -> Option<usize> {
        let mut s = self.inner.lock().unwrap();
        let other_headroom = s.round_headroom_bytes.saturating_sub(self_headroom);
        if s.fits(self.budget, self_kept.saturating_add(self_headroom), total.max(self_kept)) {
            let new_headroom = total.saturating_sub(self_kept);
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
        // Pending loads (including unchanged rereads) block new optional
        // claims but cannot evict a round until the store accepts the file.
        budget.update_stream(0, 0, 0, 0, 0, working, (0, kept));
        Self { budget, kept, working }
    }

    fn set_working(&mut self, working: usize) {
        self.budget.update_stream(0, 0, 0, 0, self.working, working, (0, 0));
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
                .update_stream(0, 0, 0, 0, self.working, 0, (self.kept, 0));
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
        raw: Arc<[u8]>,
        max_alloc: u64,
        size: Dimensions,
        reply: async_channel::Sender<Arc<RenderImage>>,
    },
    Turn(Weak<GifAnimStream>),
    #[cfg(test)]
    Barrier(mpsc::Sender<()>),
    Release(u64),
}

fn worker(rx: mpsc::Receiver<Work>) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut decoders = HashMap::new();
    while let Ok(work) = rx.recv() {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        match work {
            Work::Open {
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
                    frame_to_render_image(frames.next()?.ok()?, size.0, size.1)
                }));
                // The decoder (including its canvas) dies before the reply.
                if let Ok(Some(first)) = result {
                    let _ = reply.try_send(first);
                }
            }
            #[cfg(test)]
            Work::Barrier(done) => {
                let _ = done.send(());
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
                let outcome = result.ok().flatten().unwrap_or(Outcome::Stopped);
                if matches!(outcome, Outcome::Stopped) {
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
                raw: raw_bytes.clone(),
                size: (out_w, out_h),
                max_alloc,
                reply,
            })
            .ok()?;
        let frame0 = rx.recv().await.ok()?;
        pending.set_working(0);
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
        let (pending_bytes, initial_working) = if Arc::ptr_eq(&self.pending.budget, &budget) {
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
                valid: true,
                next: None,
                windows: HashMap::new(),
                retention_epoch: 1,
                origin: None,
                play: Play::default(),
                decode_ema: normalize_gif_delay(Duration::ZERO),
                repeat: self.repeat,
                failed: HashSet::new(),
                demand: None,
                placements: Vec::new(),
                request: None,
                request_gen: 0,
                worker_busy: false,
                decoder_live: false,
                working_scratch: 0,
                kept_bytes: 0,
                in_transfer: pending_bytes,
                round_headroom: 0,
                working_bytes: initial_working,
                #[cfg(all(test, feature = "shot"))]
                decoded: 1,
                #[cfg(all(test, feature = "shot"))]
                hook: None,
                #[cfg(all(test, feature = "shot"))]
                hook_each: None,
                #[cfg(all(test, feature = "shot"))]
                force_resize_fail: false,
                #[cfg(all(test, feature = "shot"))]
                shown_sample: None,
            }),
        });
        stream.account(&mut stream.state.lock().unwrap());
        stream
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Target {
    index: usize,
    size: Dimensions,
}

struct DecodedFrame {
    key: Target,
    image: Arc<RenderImage>,
    started: Option<Duration>,
    optional: bool,
}

struct CurrentFrame {
    key: Target,
    version: u64,
    pixels: Option<Arc<RenderImage>>,
}

#[derive(Clone, Copy)]
enum Purpose {
    Forward,
    Repair { window: WindowId, serial: u64, version: u64 },
    Poster,
}

struct Request {
    token: u64,
    purpose: Purpose,
    target: Target,
    waiters: Vec<async_channel::Sender<()>>,
    optional: bool,
    started: Duration,
}

struct Placement {
    window_id: WindowId,
    size: Weak<Size<DevicePixels>>,
}

enum Outcome {
    Progress,
    Ready(Target, Arc<RenderImage>),
    ResizeFailed,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shown {
    index: usize,
    version: u64,
    serial: u64,
}

struct Delivery {
    serial: u64,
    size: Dimensions,
    frame: AnimatedImageFrame,
}

#[derive(Default)]
struct Resident {
    bytes: usize,
    // Only confirmations from this window for the current size generation.
    frames: HashSet<usize>,
    collecting: bool,
    shown: Option<Shown>,
    delivery: Option<Delivery>,
}

impl Resident {
    fn is_newer(&self, serial: u64, version: u64) -> bool {
        self.shown.is_none_or(|s| s.version != version || serial > s.serial)
    }

    fn note_shown(&mut self, index: usize, version: u64, serial: u64) {
        if self.shown.is_none_or(|s| s.index != index || s.version != version) {
            self.shown = Some(Shown { index, version, serial });
        }
    }

    fn deliver(&mut self, serial: u64, size: Dimensions, frame: AnimatedImageFrame) {
        let for_round = self.collecting && !self.frames.contains(&frame.frame_index);
        if for_round || self.is_newer(serial, frame.version) {
            self.delivery = Some(Delivery { serial, size, frame });
        }
    }

    /// Returns `(frame_to_show, optional_frame_to_retain_only)`.
    fn choose(
        &mut self,
        current: AnimatedImageFrame,
        current_size: Dimensions,
    ) -> (AnimatedImageFrame, Option<AnimatedImageFrame>) {
        let valid = self
            .delivery
            .as_ref()
            .is_some_and(|d| d.frame.version == current.version && d.size == current_size);
        if !valid {
            self.delivery = None;
        }
        let current_ready = current.image.is_some() || self.frames.contains(&current.frame_index);
        let same_as_shown = self
            .shown
            .is_some_and(|s| s.index == current.frame_index && s.version == current.version);
        let Some(d) = self.delivery.as_ref() else {
            return (current, None);
        };
        if self.is_newer(d.serial, d.frame.version) && (!current_ready || same_as_shown) {
            (d.frame.clone(), None)
        } else if self.collecting && !self.frames.contains(&d.frame.frame_index) {
            (current, Some(d.frame.clone()))
        } else {
            self.delivery = None;
            (current, None)
        }
    }
}

#[derive(Default)]
struct Play {
    serial: u64,
    round: u32,
    since: Duration,
    reduced: bool,
    deferred: bool,
}

#[derive(PartialEq, Eq, Debug)]
enum Order {
    Stop,
    Wait(Option<Duration>),
    Fetch { optional: bool },
    Show,
}

impl Play {
    // No wall clock or decoder here. A boundary is measured from the last
    // frame actually taken, never from the time a notification was sent.
    fn order(&self, elapsed: Duration, delay: Duration, lead: Duration,
             available: bool, pending: bool, blocked: bool) -> Order {
        if self.reduced || blocked {
            return Order::Stop;
        }
        let left = delay.saturating_sub(elapsed.saturating_sub(self.since));
        if left.is_zero() {
            if available {
                Order::Show
            } else if pending {
                Order::Wait(None)
            } else {
                Order::Fetch { optional: false }
            }
        } else if available || pending || self.deferred {
            Order::Wait(Some(left))
        } else if left > lead {
            Order::Wait(Some(left - lead))
        } else {
            Order::Fetch { optional: true }
        }
    }

    fn advance(&mut self, now: Duration, wrapped: bool) {
        self.serial = self.serial.saturating_add(1);
        self.round = self.round.saturating_add(u32::from(wrapped));
        self.since = now;
        self.deferred = false;
    }
}

struct Playback {
    valid: bool,
    current: CurrentFrame,
    next: Option<DecodedFrame>,
    windows: HashMap<WindowId, Resident>,
    retention_epoch: u64,
    origin: Option<Instant>,
    play: Play,
    decode_ema: Duration,
    repeat: ImageRepeat,
    failed: HashSet<Target>,
    demand: Option<Dimensions>,
    placements: Vec<Placement>,
    request: Option<Request>,
    request_gen: u64,
    worker_busy: bool,
    decoder_live: bool,
    working_scratch: usize,
    kept_bytes: usize,
    in_transfer: usize,
    round_headroom: usize,
    working_bytes: usize,
    #[cfg(all(test, feature = "shot"))]
    decoded: u64,
    #[cfg(all(test, feature = "shot"))]
    hook: Option<Box<dyn FnMut() + Send>>,
    #[cfg(all(test, feature = "shot"))]
    hook_each: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(all(test, feature = "shot"))]
    force_resize_fail: bool,
    #[cfg(all(test, feature = "shot"))]
    shown_sample: Option<(Dimensions, [u8; 4])>,
}

impl Playback {
    fn visible(&self, id: WindowId) -> bool {
        self.placements.iter().any(|p| p.window_id == id)
    }

    fn resident(&self, index: usize) -> bool {
        self.windows.iter().any(|(&id, w)| self.visible(id) && w.collecting && w.frames.contains(&index))
    }

    fn clear_round(&mut self) {
        for w in self.windows.values_mut() {
            w.collecting = false;
        }
        self.retention_epoch = self.retention_epoch.wrapping_add(1);
    }

    fn set_demand(&mut self, size: Option<Dimensions>) {
        if self.demand != size {
            self.demand = size;
            self.failed.clear();
            self.play.deferred = false;
        }
    }

    fn remove_invisible(&mut self) -> bool {
        self.placements.retain(|pl| pl.size.upgrade().is_some());
        let placements = &self.placements;
        self.windows.retain(|&id, w| {
            if placements.iter().any(|pl| pl.window_id == id) {
                true
            } else {
                w.delivery = None;
                w.collecting = false;
                w.bytes != 0
            }
        });
        if self.placements.is_empty() {
            self.set_demand(None);
            self.request = None;
            self.next = None;
            self.clear_round();
            true
        } else {
            if let Some(Request { purpose: Purpose::Repair { window, .. }, .. }) = &self.request
                && !self.visible(*window)
            {
                self.request = None;
            }
            false
        }
    }

    fn release_uploaded(&mut self) {
        if !self.placements.is_empty() && self.placements.iter().all(|pl| {
            self.windows.get(&pl.window_id).is_some_and(|w| w.frames.contains(&self.current.key.index))
        }) {
            self.current.pixels = None;
        }
    }

    fn frame(&mut self, window: WindowId) -> (AnimatedImageFrame, Option<AnimatedImageFrame>) {
        let current = AnimatedImageFrame {
            frame_index: self.current.key.index,
            version: self.current.version,
            image: self.current.pixels.clone(),
            image_frame_index: 0,
        };
        self.windows
            .entry(window)
            .or_default()
            .choose(current, self.current.key.size)
    }

    fn show(&mut self, now: Duration, target: Target, image: Option<Arc<RenderImage>>) {
        let resized = target.size != self.current.key.size;
        if resized {
            self.clear_round();
            self.current.version = self.current.version.wrapping_add(1);
            for w in self.windows.values_mut() {
                w.frames.clear();
                w.delivery = None;
            }
        }
        #[cfg(all(test, feature = "shot"))]
        if let Some(img) = &image {
            self.shown_sample = img.as_bytes(0).and_then(|raw| raw.first_chunk::<4>())
                .map(|px| (target.size, *px));
        }
        self.current.key = target;
        self.current.pixels = image;
        self.play.advance(now, target.index == 0 && !self.play.reduced);
    }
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
            (p.in_transfer, 0),
        );
    }
}

impl GifAnimStream {
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn image_id(&self) -> ImageId {
        self.id
    }

    pub(crate) fn raw_bytes(&self) -> Arc<[u8]> {
        self.raw.clone()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn current_size_and_upgrading(&self) -> ((i32, i32), bool) {
        let p = self.state.lock().unwrap();
        let size = p.current.key.size;
        let pending = p.request.as_ref().is_some_and(|r| r.target.size != size)
            || p.next.as_ref().is_some_and(|n| n.key.size != size);
        ((size.0 as i32, size.1 as i32), pending)
    }

    pub(crate) fn invalidate(&self) -> ImageId {
        let mut p = self.state.lock().unwrap();
        p.valid = false;
        p.placements.clear();
        p.remove_invisible();
        self.release_decoder(&mut p);
        self.account(&mut p);
        self.id
    }

    /// A required arrival can reclaim speculative work, never an issued
    /// round claim. The existing boundary timer will retry when due.
    pub(crate) fn defer_optional(&self) {
        let mut p = self.state.lock().unwrap();
        if p.windows.values().any(|w| w.collecting) {
            return;
        }
        if p.request.as_ref().is_some_and(|r| r.optional) {
            p.request = None;
        } else if p.next.as_ref().is_some_and(|n| n.optional) {
            p.next = None;
        } else {
            return;
        }
        p.play.deferred = true;
        self.release_decoder(&mut p);
        self.account(&mut p);
    }

    pub(crate) fn has_kept_frames(&self) -> bool {
        self.state.lock().unwrap().windows.values().any(|w| w.collecting)
    }

    pub(crate) fn evict_kept_frames(&self) -> usize {
        let mut p = self.state.lock().unwrap();
        let freed = p.windows.values().map(|w| {
            w.frames.len().saturating_sub(usize::from(w.frames.contains(&p.current.key.index)))
        }).sum::<usize>().saturating_mul(pixels(p.current.key.size));
        p.clear_round();
        self.account(&mut p);
        freed
    }

    fn fixed_bytes(&self) -> usize {
        self.raw.len().saturating_add(self.count.saturating_mul(std::mem::size_of::<Duration>()))
    }

    // Each collecting window owns its own claim. Another window can play
    // without one, but cannot spend the first window's promise.
    fn finished_bytes(&self, p: &Playback) -> usize {
        let round = self.count.saturating_mul(pixels(p.current.key.size));
        p.windows.values().fold(self.fixed_bytes(), |sum, w| {
            sum.saturating_add(if w.collecting { round.max(w.bytes) } else { w.bytes })
        })
    }

    fn claim(&self, p: &mut Playback, total: usize) -> bool {
        if let Some(headroom) = self.budget.try_claim(p.kept_bytes, p.round_headroom, total) {
            p.round_headroom = headroom;
            true
        } else {
            false
        }
    }

    fn collect(&self, p: &mut Playback, window: WindowId) {
        if !p.windows.entry(window).or_default().collecting {
            p.windows.get_mut(&window).unwrap().collecting = true;
            let total = self.finished_bytes(p);
            if !self.claim(p, total) {
                p.windows.get_mut(&window).unwrap().collecting = false;
            }
        }
    }

    fn account(&self, p: &mut Playback) {
        let mut base_kept = self.fixed_bytes();
        let mut incoming = 0usize;
        let mut has_visible_atlas = false;
        for (&id, w) in &p.windows {
            base_kept = base_kept.saturating_add(w.bytes);
            if w.bytes > 0 && p.placements.iter().any(|pl| pl.window_id == id) {
                has_visible_atlas = true;
            }
            if let Some(d) = &w.delivery
                && let Some(image) = &d.frame.image
            {
                let sz = image.size(0);
                incoming = incoming.saturating_add(pixels((sz.width.0 as u32, sz.height.0 as u32)));
            }
        }
        if p.current.pixels.is_some() {
            let px = pixels(p.current.key.size);
            if has_visible_atlas {
                incoming = incoming.saturating_add(px);
            } else {
                base_kept = base_kept.saturating_add(px);
            }
        }
        if let Some(n) = &p.next {
            let px = pixels(n.key.size);
            if n.optional {
                base_kept = base_kept.saturating_add(px);
            } else {
                incoming = incoming.saturating_add(px);
            }
        }
        let mut ahead = 0usize;
        if let Some(r) = &p.request {
            let px = pixels(r.target.size);
            if r.optional {
                ahead = px;
            } else {
                incoming = incoming.saturating_add(px);
            }
        }
        let finished = self.finished_bytes(p);
        let unfilled = finished.saturating_sub(base_kept);
        let covered = incoming.min(unfilled);
        let kept = base_kept.saturating_add(covered);
        let transfer = incoming.saturating_sub(covered);
        let headroom = finished.saturating_sub(kept).max(ahead);
        let working = usize::from(p.decoder_live)
            .saturating_mul(pixels(self.natural))
            .saturating_add(p.working_scratch);
        self.budget.update_stream(
            p.kept_bytes,
            kept,
            p.round_headroom,
            headroom,
            p.working_bytes,
            working,
            (p.in_transfer, transfer),
        );
        p.in_transfer = transfer;
        p.kept_bytes = kept;
        p.round_headroom = headroom;
        p.working_bytes = working;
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


    fn begin_turn(&self) -> Option<(u64, Target)> {
        let mut p = self.state.lock().unwrap();
        if p.request.is_none() {
            p.worker_busy = false;
            p.decoder_live = false;
            p.working_scratch = 0;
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
        #[cfg(all(test, feature = "shot"))]
        let force_resize_fail = {
            let (mut hook, hook_each, fail) = {
                let mut p = self.state.lock().unwrap();
                (p.hook.take(), p.hook_each.clone(), p.force_resize_fail)
            };
            if let Some(mut h) = hook.take() {
                h();
            }
            let next = decoders.get(&self.decoder.id).map_or(0, |d| d.next_index);
            if (next == target.index || (next > target.index && target.index == 0))
                && let Some(h) = hook_each
            {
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
                },
            );
        }
        let d = decoders.get_mut(&id)?;
        let convert = |index, frame: image::Frame| -> Option<(Target, Arc<RenderImage>)> {
            #[cfg(all(test, feature = "shot"))]
            if force_resize_fail && target.size != self.natural {
                return None;
            }
            let image = frame_to_render_image(frame, target.size.0, target.size.1)?;
            Some((Target { index, ..target }, image))
        };
        let index = d.next_index;
        let Some(Ok(frame)) = d.frames.next() else {
            return Some(Outcome::Stopped);
        };
        #[cfg(all(test, feature = "shot"))]
        {
            self.state.lock().unwrap().decoded += 1;
        }
        d.next_index += 1;
        if index != target.index {
            return Some(Outcome::Progress);
        }
        let Some((key, image)) = convert(index, frame) else {
            return Some(Outcome::ResizeFailed);
        };
        Some(Outcome::Ready(key, image))
    }

    fn ensure_queued(&self, p: &mut Playback) {
        if p.worker_busy {
            return;
        }
        if self.decoder.queue.send(Work::Turn(self.weak.clone())).is_ok() {
            p.worker_busy = true;
        } else {
            if let Some(r) = &p.request {
                p.failed.insert(r.target);
            }
            p.request = None;
            p.decoder_live = false;
            p.working_scratch = 0;
        }
    }

    fn finish_turn(&self, token: u64, target: Target, outcome: Outcome) -> bool {
        let mut p = self.state.lock().unwrap();
        p.worker_busy = false;
        p.working_scratch = 0;
        if p.request.as_ref().is_none_or(|r| r.token != token) {
            p.decoder_live = false;
            if p.request.is_some() {
                self.ensure_queued(&mut p);
            }
        } else if matches!(outcome, Outcome::Progress) {
            self.ensure_queued(&mut p);
        } else {
            let request = p.request.take().unwrap();
            match outcome {
                Outcome::Ready(key, image) => match request.purpose {
                    Purpose::Forward | Purpose::Poster => {
                        p.next = Some(DecodedFrame {
                            key, image, started: Some(request.started), optional: request.optional,
                        });
                    }
                    Purpose::Repair { window, serial, version } => {
                        if version == p.current.version
                            && key.size == p.current.key.size
                            && let Some(w) = p.windows.get_mut(&window)
                        {
                            w.deliver(
                                serial,
                                key.size,
                                AnimatedImageFrame {
                                    frame_index: key.index,
                                    version,
                                    image: Some(image),
                                    image_frame_index: 0,
                                },
                            );
                        }
                        p.decoder_live = false;
                    }
                },
                Outcome::Stopped | Outcome::ResizeFailed => {
                    p.decoder_live = false;
                    p.failed.insert(target);
                    if matches!(request.purpose, Purpose::Forward) {
                        if matches!(outcome, Outcome::Stopped) {
                            p.repeat = ImageRepeat::Finite(1);
                        }
                        p.clear_round();
                    }
                }
                Outcome::Progress => unreachable!(),
            }
        }
        self.account(&mut p);
        p.decoder_live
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
            if pixels((width, height)) <= self.budget.budget() {
                return (width, height);
            }
        }
        current
    }

    fn upcoming(&self, p: &Playback) -> Target {
        Target {
            index: if p.play.reduced { 0 } else { (p.current.key.index + 1) % self.count },
            size: p.demand.unwrap_or(p.current.key.size),
        }
    }

    fn order(&self, p: &Playback, now: Duration) -> Order {
        let target = self.upcoming(p);
        let ready = p.next.is_some()
            || (!p.request.as_ref().is_some_and(|r| matches!(r.purpose, Purpose::Forward))
                && target.size == p.current.key.size && p.resident(target.index));
        let final_frame = target.index == 0 && matches!(p.repeat, ImageRepeat::Finite(n) if p.play.round.saturating_add(1) >= n);
        let blocked = final_frame || p.failed.contains(&target);
        if p.play.reduced && p.current.key != target && !p.failed.contains(&target) {
            return if ready { Order::Show } else if p.request.is_some() {
                Order::Wait(None)
            } else {
                Order::Fetch { optional: false }
            };
        }
        p.play.order(now, self.timeline.frame_delay(p.current.key.index),
            p.decode_ema.max(normalize_gif_delay(Duration::ZERO)), ready,
            p.request.is_some(), blocked)
    }

    fn delay(&self, p: &Playback, now: Duration) -> Option<Duration> {
        match self.order(p, now) {
            Order::Wait(delay) => delay,
            Order::Stop => None,
            Order::Show | Order::Fetch { .. } => Some(Duration::ZERO),
        }
    }

    fn request(&self, p: &mut Playback, purpose: Purpose, target: Target, optional: bool, now: Duration) {
        debug_assert!(p.request.is_none());
        if optional {
            let needed = p.kept_bytes.saturating_add(pixels(target.size)).max(self.finished_bytes(p));
            if !self.claim(p, needed) {
                p.play.deferred = true;
                return;
            }
        }
        p.request_gen = p.request_gen.wrapping_add(1);
        p.request = Some(Request {
            token: p.request_gen,
            purpose,
            target,
            waiters: Vec::new(),
            optional,
            started: now,
        });
        self.ensure_queued(p);
    }

    fn subscribe(p: &mut Playback) -> Option<async_channel::Receiver<()>> {
        let r = p.request.as_mut()?;
        let (tx, rx) = async_channel::bounded(1);
        r.waiters.retain(|tx| !tx.is_closed());
        r.waiters.push(tx);
        Some(rx)
    }

    fn repair(&self, p: &mut Playback, window: WindowId, index: usize) {
        if let Some(w) = p.windows.get_mut(&window) {
            w.frames.remove(&index);
        }
        if p.request.is_none() {
            let target = p.current.key;
            if p.failed.contains(&target) {
                return;
            }
            let purpose = Purpose::Repair { window, serial: p.play.serial, version: p.current.version };
            self.request(p, purpose, target, false, Duration::ZERO);
        }
    }

    fn take_step(&self, p: &mut Playback, window: WindowId, now: Duration, reduced: bool)
        -> (AnimatedImageFrame, Option<AnimatedImageFrame>, Option<Duration>, Option<async_channel::Receiver<()>>)
    {
        let wanted = self.wanted_size(p);
        p.set_demand(Some(wanted));
        if reduced != p.play.reduced {
            p.play.reduced = reduced;
            p.play.deferred = false;
            p.next = None;
            p.request = None;
            p.failed.clear();
            self.release_decoder(p);
            if !reduced {
                p.play = Play { since: now, serial: p.play.serial, ..Play::default() };
            }
        }
        if let Some(start) = p.next.as_mut().and_then(|n| n.started.take()) {
            let sample = now.saturating_sub(start);
            p.decode_ema = sample.max((p.decode_ema * 3 + sample) / 4);
        }
        let advancing = self.order(p, now) == Order::Show;
        if advancing {
            let target = self.upcoming(p);
            if let Some(pic) = p.next.take() {
                p.show(now, pic.key, Some(pic.image));
            } else {
                p.show(now, target, None);
            }
            self.account(p);
        }
        let order = self.order(p, now);
        if order == Order::Wait(None) && let Some(r) = &mut p.request {
            // At its boundary lookahead is no longer speculative.
            r.optional = false;
        }
        if order == Order::Stop {
            if p.windows.values().any(|w| w.collecting) {
                p.clear_round();
            }
            if p.request.is_none() {
                self.release_decoder(p);
            }
        } else if !reduced && wanted == p.current.key.size {
            self.collect(p, window);
        }
        if let Order::Fetch { optional } = order {
            let purpose = if reduced { Purpose::Poster } else { Purpose::Forward };
            let target = self.upcoming(p);
            self.request(p, purpose, target, optional, now);
        }
        let (frame, retain) = p.frame(window);
        let ready = if advancing && p.play.deferred && p.windows[&window].bytes != 0 {
            // The outgoing tile overlaps its replacement until the window
            // finishes uploading and pruning. Recheck once after that turn.
            // A second refusal waits for the deadline (no further advance).
            p.play.deferred = false;
            let (wake, ready) = async_channel::bounded(1);
            drop(wake);
            Some(ready)
        } else {
            Self::subscribe(p)
        };
        self.account(p);
        (frame, retain, self.delay(p, now), ready)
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

    fn is_valid(&self) -> bool {
        self.state.lock().unwrap().valid
    }

    fn display_size(&self, window_id: WindowId, placement: &Arc<Size<DevicePixels>>) {
        let mut p = self.state.lock().unwrap();
        if p.valid {
            p.placements.retain(|pl| pl.size.upgrade().is_some());
            p.placements.push(Placement { window_id, size: Arc::downgrade(placement) });
        }
    }

    fn on_placements_changed(&self, _window_id: WindowId) {
        let mut p = self.state.lock().unwrap();
        if p.remove_invisible() {
            self.release_decoder(&mut p);
        } else {
            p.release_uploaded();
        }
        self.account(&mut p);
    }

    fn step(&self, window: WindowId, now: Instant, reduced: bool,
        executor: Option<&BackgroundExecutor>) -> AnimatedImageStep {
        let mut p = self.state.lock().unwrap();
        if let Some(executor) = executor && p.valid && p.visible(window) {
            let elapsed = now.saturating_duration_since(*p.origin.get_or_insert(now));
            let (frame, retain, next_delay, ready) = self.take_step(&mut p, window, elapsed, reduced);
            AnimatedImageStep {
                frame,
                retain,
                next_delay,
                decode_ready: ready.map(|rx| executor.spawn(async move { let _ = rx.recv().await; })),
            }
        } else {
            let (frame, retain) = p.frame(window);
            AnimatedImageStep { frame, retain, next_delay: None, decode_ready: None }
        }
    }

    fn frame_uploaded(&self, window: WindowId, index: usize, version: u64, bytes: usize, shown: bool) {
        let mut p = self.state.lock().unwrap();
        let current = p.current.key.index == index && p.current.version == version;
        let serial = p.play.serial;
        let same_version = p.current.version == version;
        let w = p.windows.entry(window).or_default();
        w.bytes = bytes;
        if same_version {
            w.frames.insert(index);
        }
        let delivered = w
            .delivery
            .as_ref()
            .is_some_and(|d| d.frame.frame_index == index && d.frame.version == version)
            .then(|| w.delivery.take().unwrap().serial);
        if shown {
            if let Some(sent) = delivered {
                w.note_shown(index, version, sent);
            } else if current {
                w.note_shown(index, version, serial);
            }
        }
        let complete = w.collecting && w.frames.len() == self.count;
        p.release_uploaded();
        if complete && p.request.is_none() {
            self.release_decoder(&mut p);
        }
        self.account(&mut p);
    }

    fn frame_removed(&self, window: WindowId, index: usize) {
        let mut p = self.state.lock().unwrap();
        if let Some(w) = p.windows.get_mut(&window) {
            w.frames.remove(&index);
            if w.shown.is_some_and(|s| s.index == index) {
                w.shown = None;
            }
        }
    }

    fn atlas_bytes_changed(&self, window: WindowId, bytes: usize) {
        let mut p = self.state.lock().unwrap();
        if let Some(w) = p.windows.get_mut(&window) {
            w.bytes = bytes;
            if bytes == 0 {
                w.frames.clear();
                w.shown = None;
            }
        }
        if bytes == 0 && !p.visible(window) {
            p.windows.remove(&window);
        }
        self.account(&mut p);
    }

    fn request_pixels(&self, window: WindowId, index: usize, executor: &BackgroundExecutor)
        -> Option<gpui::Task<()>>
    {
        let mut p = self.state.lock().unwrap();
        if !p.valid || !p.visible(window) {
            return None;
        }
        let now = executor.now();
        if p.current.key.index != index || p.current.pixels.is_some()
            || p.origin.is_some_and(|start| self.order(&p, now.saturating_duration_since(start)) == Order::Show)
        {
            return Some(gpui::Task::ready(()));
        }
        self.repair(&mut p, window, index);
        let rx = Self::subscribe(&mut p)?;
        Some(executor.spawn(async move { let _ = rx.recv().await; }))
    }

    fn next_delay(&self, now: Instant) -> Option<Duration> {
        let p = self.state.lock().unwrap();
        self.delay(&p, now.saturating_duration_since(p.origin?))
    }

    fn is_frame_retained(&self, window: WindowId, index: usize, version: u64) -> bool {
        let p = self.state.lock().unwrap();
        p.current.version == version && (p.current.key.index == index
            || p.windows.get(&window).is_some_and(|w| w.collecting && w.frames.contains(&index)))
    }

    fn retention_epoch(&self, window: WindowId) -> Option<u64> {
        let p = self.state.lock().unwrap();
        p.windows.get(&window)?.collecting.then_some(p.retention_epoch)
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

    pub(crate) fn decoded_frame_count(&self) -> u64 {
        self.state.lock().unwrap().decoded
    }

    pub(crate) fn current_frame_index(&self) -> usize {
        self.state.lock().unwrap().current.key.index
    }

    pub(crate) fn kept_frame_count(&self) -> usize {
        self.state.lock().unwrap().windows.values().filter(|w| w.collecting)
            .map(|w| w.frames.len()).max().unwrap_or(0)
    }
}

#[cfg(all(test, feature = "shot"))]
impl GifAnimStream {
    pub(crate) fn repeat(&self) -> ImageRepeat {
        self.state.lock().unwrap().repeat
    }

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
            && !p.windows.values().any(|w| w.collecting || w.delivery.is_some())
    }
}

#[cfg(test)]
impl GifAnimStream {
    pub(crate) fn wait_for_decode(&self, timeout: Duration) -> bool {
        let p = self.state.lock().unwrap();
        let waited = p.request.is_some() || p.worker_busy;
        let (p, _) = self
            .idle
            .wait_timeout_while(p, timeout, |p| p.request.is_some() || p.worker_busy)
            .unwrap();
        assert!(p.request.is_none() && !p.worker_busy, "decoder did not finish");
        drop(p);
        self.wait_for_release(timeout);
        waited
    }

    fn wait_for_release(&self, timeout: Duration) {
        let (tx, rx) = mpsc::channel();
        self.decoder.queue.send(Work::Barrier(tx)).expect("queue worker barrier");
        rx.recv_timeout(timeout).expect("worker must relinquish the stream");
    }

    pub(crate) fn frame_for_test(&self, index: usize, size_px: Size<DevicePixels>, timeout: Duration) -> Arc<RenderImage> {
        let window = WindowId::from(1);
        let lease = Arc::new(size_px);
        self.display_size(window, &lease);
        let mut image = None;
        for i in 0..=index {
            let now = self.timeline.frame_start(i);
            loop {
                let (frame, _, _, ready) = self.take_step(&mut self.state.lock().unwrap(), window, now, false);
                if frame.frame_index == i {
                    image = frame.image;
                    break;
                }
                assert_eq!(frame.frame_index + 1, i);
                let rx = ready.expect("wait for next frame");
                self.wait_for_decode(timeout);
                assert!(rx.is_closed(), "frame {i} completion missing");
            }
        }
        drop(lease);
        self.on_placements_changed(window);
        image.expect("decoded pixels")
    }
}

#[cfg(test)]
#[path = "images/playback_tests.rs"]
mod playback_tests;
