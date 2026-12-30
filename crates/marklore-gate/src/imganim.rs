//! Demand-driven animated GIF decoding, forward worker, and shared memory budget.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak, OnceLock, mpsc};
use std::time::Duration;

use gpui::{
    AnimatedImageFrame, AnimatedImageSource, AnimatedImageStep, BackgroundExecutor, ImageId,
    ImageRepeat, Instant, RenderImage, Task, ImageTimeline, normalize_gif_delay,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::imgdecode::{gif_dimensions, needs_downsampling, raster_want_dims, resize_bgra_u8};
use gpui::{DevicePixels, Size, size};

/// Shared decoded-pixel budget accounting between static images and animated streams.
///
/// The single retention rule is [`Self::may_keep_round`]: an animated picture keeps
/// decoded frames for reuse across rounds only while the entire round fits inside
/// the existing store budget alongside all other loaded pictures.
pub(crate) struct AnimBudget {
    budget: usize,
    static_bytes: AtomicUsize,
    anim_bytes: AtomicUsize,
    pressure: OnceLock<async_channel::Sender<()>>,
}

impl AnimBudget {
    pub(crate) fn new(budget: usize) -> Arc<Self> {
        Arc::new(Self {
            budget,
            static_bytes: AtomicUsize::new(0),
            anim_bytes: AtomicUsize::new(0),
            pressure: OnceLock::new(),
        })
    }

    pub(crate) fn budget(&self) -> usize {
        self.budget
    }

    pub(crate) fn anim_bytes(&self) -> usize {
        self.anim_bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn set_static_bytes(&self, bytes: usize) {
        self.static_bytes.store(bytes, Ordering::Relaxed);
    }

    pub(crate) fn pressure(&self) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.pressure.set(tx).expect("one cache per budget");
        rx
    }

    fn add_anim_bytes(&self, delta: usize) {
        if delta > 0 {
            let used = self.anim_bytes.fetch_add(delta, Ordering::Relaxed) + delta;
            if used + self.static_bytes.load(Ordering::Relaxed) > self.budget
                && let Some(tx) = self.pressure.get()
            {
                let _ = tx.try_send(());
            }
        }
    }

    fn sub_anim_bytes(&self, delta: usize) {
        self.anim_bytes.fetch_sub(delta, Ordering::Relaxed);
    }

    /// Asks the one retention question against the existing cache budget:
    /// whether a full round of `round_total_bytes` fits alongside all other pictures.
    pub(crate) fn may_keep_round(&self, self_bytes: usize, round_total_bytes: usize) -> bool {
        let other = self
            .static_bytes
            .load(Ordering::Relaxed)
            .saturating_add(self.anim_bytes.load(Ordering::Relaxed).saturating_sub(self_bytes));
        other.saturating_add(round_total_bytes) <= self.budget
    }
}

/// Logical dimensions, normalized frame delays, and repeat count parsed from a GIF
/// without decompressing any LZW image data.
pub(crate) struct GifHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) delays: Vec<Duration>,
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
    let mut delays = Vec::new();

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
                delays.push(
                    pending_delay
                        .take()
                        .unwrap_or_else(|| normalize_gif_delay(Duration::ZERO)),
                );
                pos = end;
            }
            _ => break,
        }
    }

    Some(GifHeaderInfo {
        width,
        height,
        delays,
        repeat: if complete { repeat.unwrap_or(ImageRepeat::Finite(1)) } else { ImageRepeat::Finite(1) },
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

    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(SharedBytes(raw_bytes))).ok()?;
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
    let img = Arc::new(RenderImage::new(vec![image::Frame::from_parts(
        buf, 0, 0, delay,
    )]));
    Some(img)
}

type Dimensions = (u32, u32);

fn pixels((w, h): Dimensions) -> usize {
    w as usize * h as usize * 4
}

struct Decoder {
    id: u64,
    queue: Arc<mpsc::Sender<Work>>,
}

impl Decoder {
    fn new() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        // The last stream releases the sender. A later load starts a fresh thread.
        static THREAD: Mutex<Weak<mpsc::Sender<Work>>> = Mutex::new(Weak::new());
        let mut slot = THREAD.lock().unwrap();
        let queue = if let Some(queue) = slot.upgrade() {
            queue
        } else {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new().name("marklore-gif-decode".into())
                .spawn(move || worker(rx)).ok()?;
            let tx = Arc::new(tx);
            *slot = Arc::downgrade(&tx);
            tx
        };
        Some(Self { id: NEXT.fetch_add(1, Ordering::Relaxed), queue })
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
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let mut decoders = HashMap::new();
    while let Ok(work) = rx.recv() {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        match work {
            Work::Open { id, raw, max_alloc, size, reply } => {
                if reply.is_closed() {
                    continue;
                }
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let mut frames = open_gif_frames(raw, max_alloc)?;
                    let first = frame_to_render_image(frames.next()?.ok()?, size.0, size.1)?;
                    Some((first, ActiveDecoder { frames, next_index: 1, last_good: None }))
                }));
                if let Ok(Some((first, decoder))) = result
                    && reply.try_send(first).is_ok()
                {
                    decoders.insert(id, decoder);
                }
            }
            Work::Release(id) => { decoders.remove(&id); }
            Work::Turn(stream) => {
                let Some(stream) = stream.upgrade() else { continue };
                let id = stream.decoder.id;
                let Some(target) = stream.begin_turn() else {
                    if let Some(decoder) = decoders.get_mut(&id) {
                        decoder.last_good = None;
                    }
                    continue;
                };
                let result = catch_unwind(AssertUnwindSafe(|| {
                    stream.decode_one(&mut decoders, target)
                }));
                let outcome = result.ok().flatten().unwrap_or(Outcome::Stopped(None));
                if matches!(outcome, Outcome::Stopped(_)) {
                    decoders.remove(&id);
                }
                stream.finish_turn(outcome);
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
    pub(crate) delays: Vec<Duration>,
    pub(crate) repeat: ImageRepeat,
    timeline: ImageTimeline,
}

impl DecodedGif {
    pub(crate) async fn open(
        raw_bytes: Arc<[u8]>,
        out_w: u32,
        out_h: u32,
        max_alloc: u64,
        header: GifHeaderInfo,
    ) -> Option<Self> {
        let decoder = Decoder::new()?;
        let (reply, rx) = async_channel::bounded(1);
        decoder.queue.send(Work::Open {
            id: decoder.id,
            raw: raw_bytes.clone(),
            size: (out_w, out_h),
            max_alloc,
            reply,
        }).ok()?;
        let frame0 = rx.recv().await.ok()?;
        let timeline = ImageTimeline::new(header.delays.iter().copied());
        Some(Self {
            decoder, frame0, raw_bytes, out_w, out_h, max_alloc, timeline,
            natural: (header.width, header.height),
            delays: header.delays,
            repeat: header.repeat,
        })
    }

    pub(crate) fn into_stream(self, budget: Arc<AnimBudget>) -> Arc<GifAnimStream> {
        let current = Picture {
            key: Target { index: 0, size: (self.out_w, self.out_h) },
            image: self.frame0,
        };
        let count = self.delays.len();
        let stream = Arc::new_cyclic(|weak| GifAnimStream {
            weak: weak.clone(),
            id: current.image.id,
            decoder: self.decoder,
            raw: self.raw_bytes,
            natural: self.natural,
            max_alloc: self.max_alloc,
            timeline: self.timeline,
            count,
            budget,
            #[cfg(all(test, feature = "shot"))]
            idle: std::sync::Condvar::new(),
            state: Mutex::new(Playback {
                current,
                repeat: self.repeat,
                decoder_live: true,
                started: None,
                stopped: None,
                next: None,
                kept: HashMap::new(),
                placements: Vec::new(),
                request: None,
                scratch: 0,
                bytes: 0,
                decoded: 1,
                #[cfg(all(test, feature = "shot"))]
                hook: None,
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
struct Picture {
    key: Target,
    image: Arc<RenderImage>,
}

enum Outcome {
    Progress,
    Ready(Picture),
    Stopped(Option<Picture>),
}

struct Request {
    target: Target,
    waiters: Vec<async_channel::Sender<()>>,
}

impl Request {
    fn wanted(&mut self) -> bool {
        self.waiters.retain(|tx| !tx.is_closed());
        !self.waiters.is_empty()
    }
}

struct Playback {
    current: Picture,
    next: Option<Picture>,
    kept: HashMap<usize, Arc<RenderImage>>,
    started: Option<Instant>,
    repeat: ImageRepeat,
    stopped: Option<usize>,
    placements: Vec<Weak<Size<DevicePixels>>>,
    request: Option<Request>,
    decoder_live: bool,
    scratch: usize,
    bytes: usize,
    decoded: u64,
    #[cfg(all(test, feature = "shot"))]
    hook: Option<Box<dyn FnOnce() + Send>>,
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
    #[cfg(all(test, feature = "shot"))]
    idle: std::sync::Condvar,
    state: Mutex<Playback>,
}

impl Drop for GifAnimStream {
    fn drop(&mut self) {
        self.budget.sub_anim_bytes(self.state.get_mut().unwrap().bytes);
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
    pub(crate) fn current_render_image(&self) -> Arc<RenderImage> {
        self.state.lock().unwrap().current.image.clone()
    }

    pub(crate) fn has_kept_frames(&self) -> bool {
        !self.state.lock().unwrap().kept.is_empty()
    }

    pub(crate) fn evict_kept_frames(&self) -> bool {
        let mut p = self.state.lock().unwrap();
        let had = !p.kept.is_empty();
        p.kept.clear();
        self.account(&mut p);
        had
    }

    fn fixed_bytes(&self) -> usize {
        self.raw.len() + self.count * std::mem::size_of::<Duration>()
    }

    // Reserve both copies of displayed pictures (CPU and atlas). The fetched
    // frame has no atlas allocation until it replaces the displayed frame.
    fn account(&self, p: &mut Playback) {
        let current = p.current.key;
        let history = p.kept.len() - usize::from(p.kept.contains_key(&current.index));
        let fetched = p.next.as_ref().map(|n| n.key)
            .or_else(|| p.request.as_ref().map(|r| r.target));
        let bytes = self.fixed_bytes()
            + (1 + history) * pixels(current.size) * 2
            + fetched.map_or(0, |target| pixels(target.size))
            + usize::from(p.decoder_live) * pixels(self.natural)
            + p.scratch;
        if bytes > p.bytes {
            self.budget.add_anim_bytes(bytes - p.bytes);
        } else {
            self.budget.sub_anim_bytes(p.bytes - bytes);
        }
        p.bytes = bytes;
        #[cfg(all(test, feature = "shot"))]
        if p.request.is_none() {
            self.idle.notify_all();
        }
    }

    fn release_decoder(&self, p: &mut Playback) {
        if p.decoder_live {
            self.decoder.release();
            p.decoder_live = false;
        }
    }

    fn begin_turn(&self) -> Option<Target> {
        let mut p = self.state.lock().unwrap();
        if !p.request.as_mut().is_some_and(Request::wanted) {
            p.request = None;
            if p.scratch != 0 {
                self.release_decoder(&mut p);
            }
            p.scratch = 0;
            self.account(&mut p);
            return None;
        }
        let target = p.request.as_ref()?.target;
        // The compositing canvas is charged for the decoder's lifetime.
        // During next() allow for the local rectangle and the full output,
        // in addition to a skipped frame held until the next one succeeds.
        p.decoder_live = true;
        p.scratch += 2 * pixels(self.natural);
        self.account(&mut p);
        Some(target)
    }

    fn decode_one(
        &self,
        decoders: &mut HashMap<u64, ActiveDecoder>,
        target: Target,
    ) -> Option<Outcome> {
        #[cfg(all(test, feature = "shot"))]
        {
            let hook = self.state.lock().unwrap().hook.take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let id = self.decoder.id;
        if decoders.get(&id).is_none_or(|d| d.next_index > target.index) {
            decoders.remove(&id);
            decoders.insert(id, ActiveDecoder {
                frames: open_gif_frames(self.raw.clone(), self.max_alloc)?,
                next_index: 0,
                last_good: None,
            });
        }
        let d = decoders.get_mut(&id)?;
        let convert = |index, frame| {
            Some(Picture {
                key: Target { index, ..target },
                image: frame_to_render_image(frame, target.size.0, target.size.1)?,
            })
        };
        let index = d.next_index;
        let Some(Ok(frame)) = d.frames.next() else {
            return Some(Outcome::Stopped(d.last_good.take().and_then(|(i, f)| convert(i, f))));
        };
        d.next_index += 1;
        if index == target.index {
            d.last_good = None;
            Some(Outcome::Ready(convert(index, frame)?))
        } else {
            d.last_good = Some((index, frame));
            Some(Outcome::Progress)
        }
    }

    fn enqueue(&self, p: &mut Playback) {
        if self.decoder.queue.send(Work::Turn(self.weak.clone())).is_err() {
            p.stopped = Some(p.current.key.index);
            p.request = None;
            p.decoder_live = false;
        }
    }

    fn finish_turn(&self, outcome: Outcome) {
        let mut p = self.state.lock().unwrap();
        p.scratch = 0;
        match outcome {
            Outcome::Stopped(last) => {
                p.decoder_live = false;
                p.stopped = Some(last.as_ref().map_or(p.current.key.index, |pic| pic.key.index));
                p.repeat = ImageRepeat::Finite(1);
                p.next = last;
                p.kept.clear();
                p.request = None;
            }
            Outcome::Ready(pic) => {
                p.decoded += 1;
                if p.request.as_ref().is_some_and(|r| r.target == pic.key) {
                    p.next = Some(pic);
                    // Dropping all senders notifies every window, including a
                    // window which joined while this frame was being decoded.
                    p.request = None;
                } else if p.request.is_some() {
                    self.enqueue(&mut p);
                }
            }
            Outcome::Progress => {
                p.decoded += 1;
                if p.request.is_some() {
                    p.scratch = pixels(self.natural);
                    self.enqueue(&mut p);
                }
            }
        }
        self.account(&mut p);
    }

    fn subscribe(&self, p: &mut Playback, target: Target, executor: &BackgroundExecutor) -> Task<()> {
        let (tx, rx) = async_channel::bounded(1);
        if let Some(r) = &mut p.request {
            r.target = target;
            r.waiters.retain(|t| !t.is_closed());
            r.waiters.push(tx);
        } else {
            p.request = Some(Request { target, waiters: vec![tx] });
            self.enqueue(p);
        }
        executor.spawn(async move { let _ = rx.recv().await; })
    }

    fn wanted_size(&self, p: &Playback) -> Dimensions {
        let current = p.current.key.size;
        let mut largest = Size::<DevicePixels>::default();
        for placement in p.placements.iter().filter_map(Weak::upgrade) {
            largest.width.0 = largest.width.0.max(placement.width.0);
            largest.height.0 = largest.height.0.max(placement.height.0);
        }
        let (w, h) = self.natural;
        let (x, y, dim) = raster_want_dims(largest, w, h);
        let old = size(DevicePixels(current.0 as i32), DevicePixels(current.1 as i32));
        if old.width.0 + 1 < x || old.height.0 + 1 < y || needs_downsampling(old, largest) {
            let (width, height, _) = gif_dimensions(w, h, dim);
            if pixels((width, height)) <= self.budget.budget() {
                return (width, height);
            }
        }
        current
    }

    fn due(&self, p: &Playback, now: Instant) -> (usize, Option<Duration>) {
        if let Some(last) = p.stopped {
            return (last, None);
        }
        let Some(start) = p.started else { return (0, None) };
        self.timeline.at(p.repeat, now.saturating_duration_since(start))
    }

    fn show(&self, p: &mut Playback, target: Target) {
        if p.current.key == target {
            return;
        }
        let image = if p.next.as_ref().is_some_and(|pic| pic.key == target) {
            p.next.take().map(|pic| pic.image)
        } else if p.current.key.size == target.size {
            p.kept.get(&target.index).cloned()
        } else {
            None
        };
        let Some(image) = image else { return };
        let previous = std::mem::replace(&mut p.current, Picture { key: target, image });
        let round = self.fixed_bytes() + 2 * self.count * pixels(target.size)
            + usize::from(p.decoder_live) * pixels(self.natural);
        if previous.key.size == target.size && self.budget.may_keep_round(p.bytes, round) {
            p.kept.insert(previous.key.index, previous.image);
            p.kept.insert(target.index, p.current.image.clone());
            if p.kept.len() == self.count {
                self.release_decoder(p);
            }
        } else {
            p.kept.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn reported_bytes(&self) -> usize {
        self.state.lock().unwrap().bytes
    }
}

impl AnimatedImageSource for GifAnimStream {
    fn image_id(&self) -> ImageId {
        self.id
    }

    fn display_size(&self, placement: &Arc<Size<DevicePixels>>) {
        let mut p = self.state.lock().unwrap();
        p.placements.retain(|size| size.strong_count() != 0);
        p.placements.push(Arc::downgrade(placement));
    }

    fn step(
        &self,
        now: Instant,
        reduce_motion: bool,
        executor: Option<&BackgroundExecutor>,
    ) -> AnimatedImageStep {
        let mut p = self.state.lock().unwrap();
        if !reduce_motion && executor.is_some() {
            p.started.get_or_insert(now);
        }
        let (index, next_delay) = if reduce_motion { (0, None) } else { self.due(&p, now) };
        let target = Target { index, size: self.wanted_size(&p) };
        let mut decode_ready = None;
        if let Some(executor) = executor {
            self.show(&mut p, target);
            let fetch = if p.current.key != target {
                Some(target)
            } else if next_delay.is_some() {
                let upcoming = (index + 1) % self.count;
                (!p.kept.contains_key(&upcoming)).then_some(Target { index: upcoming, ..target })
            } else {
                p.kept.clear();
                p.request = None;
                self.release_decoder(&mut p);
                None
            };
            if p.next.as_ref().is_some_and(|next| Some(next.key) != fetch) {
                p.next = None;
            }
            if let Some(fetch) = fetch
                && p.next.is_none()
            {
                decode_ready = Some(self.subscribe(&mut p, fetch, executor));
            }
            self.account(&mut p);
        }
        AnimatedImageStep {
            frame: AnimatedImageFrame {
                frame_index: p.current.key.index,
                image: p.current.image.clone(),
                image_frame_index: 0,
            },
            next_delay,
            decode_ready,
        }
    }

    fn next_delay(&self, now: Instant) -> Option<Duration> {
        let p = self.state.lock().unwrap();
        let (target, delay) = self.due(&p, now);
        if target != p.current.key.index && p.request.is_none() {
            Some(Duration::ZERO)
        } else {
            delay
        }
    }

    fn is_frame_retained(&self, frame_index: usize) -> bool {
        let p = self.state.lock().unwrap();
        p.current.key.index == frame_index || p.kept.contains_key(&frame_index)
    }
}

#[cfg(all(test, feature = "shot"))]
impl GifAnimStream {
    pub(crate) fn on_decode(&self, hook: impl FnOnce() + Send + 'static) {
        self.state.lock().unwrap().hook = Some(Box::new(hook));
    }

    pub(crate) fn wait_for_decode(&self, timeout: Duration) -> bool {
        let p = self.state.lock().unwrap();
        let waited = p.request.is_some();
        let (p, _) = self.idle.wait_timeout_while(p, timeout,
            |p| p.request.is_some()).unwrap();
        assert!(p.request.is_none(), "decoder did not finish");
        waited
    }

    pub(crate) fn decoded_frame_count(&self) -> u64 {
        self.state.lock().unwrap().decoded
    }

    pub(crate) fn current_frame_index(&self) -> usize {
        self.state.lock().unwrap().current.key.index
    }

    pub(crate) fn kept_frame_count(&self) -> usize {
        self.state.lock().unwrap().kept.len()
    }

    pub(crate) fn repeat(&self) -> ImageRepeat {
        self.state.lock().unwrap().repeat
    }

    pub(crate) fn only_current(&self) -> bool {
        let p = self.state.lock().unwrap();
        p.request.is_none() && !p.decoder_live && p.next.is_none() && p.kept.is_empty()
    }
}
