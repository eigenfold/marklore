//! Demand-driven animated GIF decoding, forward worker, and shared memory budget.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use gpui::{
    AnimatedImageFrame, AnimatedImageSource, AnimatedImageStep, BackgroundExecutor, ImageId,
    ImageRepeat, Instant, RenderImage, Task, image_frame_at, normalize_gif_delay,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::imgdecode::resize_bgra_u8;

/// Shared decoded-pixel budget accounting between static images and animated streams.
///
/// The single retention rule is [`Self::may_keep_round`]: an animated picture keeps
/// decoded frames for reuse across rounds only while the entire round fits inside
/// the existing store budget alongside all other loaded pictures.
pub(crate) struct AnimBudget {
    budget: usize,
    static_bytes: AtomicUsize,
    anim_bytes: AtomicUsize,
}

impl AnimBudget {
    pub(crate) fn new(budget: usize) -> Arc<Self> {
        Arc::new(Self {
            budget,
            static_bytes: AtomicUsize::new(0),
            anim_bytes: AtomicUsize::new(0),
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

    pub(crate) fn add_anim_bytes(&self, delta: usize) {
        if delta > 0 {
            self.anim_bytes.fetch_add(delta, Ordering::Relaxed);
        }
    }

    pub(crate) fn sub_anim_bytes(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let mut cur = self.anim_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(delta);
            match self.anim_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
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
    let skip_sub_blocks = |mut p: usize| -> usize {
        while p < bytes.len() {
            let n = bytes[p] as usize;
            p += 1;
            if n == 0 {
                return p;
            }
            if p + n > bytes.len() {
                return bytes.len();
            }
            p += n;
        }
        bytes.len()
    };

    let mut repeat: Option<ImageRepeat> = None;
    let mut pending_delay: Option<Duration> = None;
    let mut delays = Vec::new();

    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break,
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
                    pos = skip_sub_blocks(pos);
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
                        if sub_len == 0 || pos + sub_len > bytes.len() {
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
                    pos = skip_sub_blocks(pos);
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
                delays.push(
                    pending_delay
                        .take()
                        .unwrap_or_else(|| normalize_gif_delay(Duration::ZERO)),
                );
                pos = skip_sub_blocks(pos + 1);
            }
            _ => break,
        }
    }

    Some(GifHeaderInfo {
        width,
        height,
        delays,
        repeat: repeat.unwrap_or(ImageRepeat::Finite(1)),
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

pub(crate) enum DecodeOutcome {
    Frame {
        index: usize,
        frame: image::Frame,
    },
    Broken {
        failed_index: usize,
        last_good: Option<(usize, image::Frame)>,
    },
    Eof {
        eof_count: usize,
        last_good: Option<(usize, image::Frame)>,
    },
}

enum WorkerCmd {
    Decode {
        stream_id: u64,
        raw_bytes: Arc<[u8]>,
        target_index: usize,
        max_alloc: u64,
        reply: mpsc::SyncSender<DecodeOutcome>,
    },
    Drop(u64),
}

static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_stream_id() -> u64 {
    NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed)
}

fn gif_worker_tx() -> Option<&'static mpsc::Sender<WorkerCmd>> {
    static TX: OnceLock<Option<mpsc::Sender<WorkerCmd>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        std::thread::Builder::new()
            .name("marklore-gif-decode".into())
            .spawn(move || gif_worker_loop(rx))
            .ok()
            .map(|_| tx)
    })
    .as_ref()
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

fn gif_worker_loop(rx: mpsc::Receiver<WorkerCmd>) {
    let mut decoders: HashMap<u64, ActiveDecoder> = HashMap::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WorkerCmd::Drop(stream_id) => {
                decoders.remove(&stream_id);
            }
            WorkerCmd::Decode {
                stream_id,
                raw_bytes,
                target_index,
                max_alloc,
                reply,
            } => {
                let needs_reopen = decoders
                    .get(&stream_id)
                    .is_none_or(|d| d.next_index > target_index);
                if needs_reopen {
                    decoders.remove(&stream_id);
                    let Some(frames) = open_gif_frames(raw_bytes, max_alloc) else {
                        let _ = reply.send(DecodeOutcome::Broken {
                            failed_index: 0,
                            last_good: None,
                        });
                        continue;
                    };
                    decoders.insert(
                        stream_id,
                        ActiveDecoder {
                            next_index: 0,
                            frames,
                        },
                    );
                }

                let Some(slot) = decoders.get_mut(&stream_id) else {
                    let _ = reply.send(DecodeOutcome::Broken {
                        failed_index: target_index,
                        last_good: None,
                    });
                    continue;
                };

                let mut last_good: Option<(usize, image::Frame)> = None;
                let mut outcome: Option<DecodeOutcome> = None;
                while slot.next_index <= target_index {
                    let idx = slot.next_index;
                    match slot.frames.next() {
                        Some(Ok(frame)) => {
                            slot.next_index += 1;
                            if idx == target_index {
                                outcome = Some(DecodeOutcome::Frame { index: idx, frame });
                                break;
                            }
                            last_good = Some((idx, frame));
                        }
                        Some(Err(_)) => {
                            outcome = Some(DecodeOutcome::Broken {
                                failed_index: idx,
                                last_good: last_good.take(),
                            });
                            break;
                        }
                        None => {
                            outcome = Some(DecodeOutcome::Eof {
                                eof_count: idx,
                                last_good: last_good.take(),
                            });
                            break;
                        }
                    }
                }
                let final_outcome = outcome.unwrap_or(DecodeOutcome::Broken {
                    failed_index: target_index,
                    last_good,
                });
                if !matches!(final_outcome, DecodeOutcome::Frame { .. }) {
                    decoders.remove(&stream_id);
                }
                let _ = reply.send(final_outcome);
            }
        }
    }
}

pub(crate) fn drop_gif_worker_decoder(stream_id: u64) {
    if stream_id == 0 {
        return;
    }
    if let Some(tx) = gif_worker_tx() {
        let _ = tx.send(WorkerCmd::Drop(stream_id));
    }
}

pub(crate) fn gif_worker_decode(
    stream_id: u64,
    raw_bytes: Arc<[u8]>,
    target_index: usize,
    max_alloc: u64,
) -> DecodeOutcome {
    let Some(tx) = gif_worker_tx() else {
        return DecodeOutcome::Broken {
            failed_index: target_index,
            last_good: None,
        };
    };
    let (reply, rx) = mpsc::sync_channel(1);
    if tx
        .send(WorkerCmd::Decode {
            stream_id,
            raw_bytes,
            target_index,
            max_alloc,
            reply,
        })
        .is_err()
    {
        return DecodeOutcome::Broken {
            failed_index: target_index,
            last_good: None,
        };
    }
    rx.recv().unwrap_or(DecodeOutcome::Broken {
        failed_index: target_index,
        last_good: None,
    })
}

/// Converts a decoded RGBA frame to a straight-BGRA `RenderImage` at `(out_w, out_h)`.
pub(crate) fn frame_to_render_image(
    mut frame: image::Frame,
    out_w: u32,
    out_h: u32,
) -> Option<(Arc<RenderImage>, Duration)> {
    let delay = frame.delay();
    let norm_delay = normalize_gif_delay(Duration::from(delay));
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
    Some((img, norm_delay))
}

pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Result of decoding frame 0 of an animated GIF off the UI thread.
pub(crate) struct DecodedGif {
    pub(crate) stream_id: u64,
    pub(crate) frame0: Arc<RenderImage>,
    pub(crate) raw_bytes: Arc<[u8]>,
    pub(crate) raw_hash: u64,
    pub(crate) out_w: u32,
    pub(crate) out_h: u32,
    pub(crate) max_alloc: u64,
    pub(crate) delays: Vec<Duration>,
    pub(crate) repeat: ImageRepeat,
}

impl DecodedGif {
    pub(crate) fn open(
        raw_bytes: Arc<[u8]>,
        out_w: u32,
        out_h: u32,
        max_alloc: u64,
        mut delays: Vec<Duration>,
        repeat: ImageRepeat,
    ) -> Option<Self> {
        let stream_id = alloc_stream_id();
        let DecodeOutcome::Frame { index: 0, frame } =
            gif_worker_decode(stream_id, Arc::clone(&raw_bytes), 0, max_alloc)
        else {
            drop_gif_worker_decoder(stream_id);
            return None;
        };
        let Some((frame0, delay0)) = frame_to_render_image(frame, out_w, out_h) else {
            drop_gif_worker_decoder(stream_id);
            return None;
        };
        if let Some(first) = delays.first_mut() {
            *first = delay0;
        } else {
            delays.push(delay0);
        }
        let raw_hash = hash_bytes(&raw_bytes);
        Some(Self {
            stream_id,
            frame0,
            raw_bytes,
            raw_hash,
            out_w,
            out_h,
            max_alloc,
            delays,
            repeat,
        })
    }

    pub(crate) fn frame_bytes(&self) -> usize {
        (self.out_w as usize)
            .saturating_mul(self.out_h as usize)
            .saturating_mul(4)
    }

    pub(crate) fn round_total_bytes(&self) -> usize {
        self.raw_bytes
            .len()
            .saturating_add(self.delays.len().saturating_mul(self.frame_bytes()))
    }

    pub(crate) fn into_stream(mut self, budget: Arc<AnimBudget>) -> Arc<GifAnimStream> {
        let stream_id = self.stream_id;
        self.stream_id = 0;
        let frame_bytes = self.frame_bytes();
        let raw_len = self.raw_bytes.len();
        let initial_bytes = raw_len.saturating_add(frame_bytes);
        let round_bytes = raw_len.saturating_add(self.delays.len().saturating_mul(frame_bytes));
        let image_id = self.frame0.id;
        let retaining_round = budget.may_keep_round(0, round_bytes);
        budget.add_anim_bytes(initial_bytes);
        let inner = AnimInner {
            current: FrameEntry {
                index: 0,
                image: Arc::clone(&self.frame0),
            },
            next: None,
            next_is_fresh: false,
            kept: HashMap::new(),
            retaining_round,
            all_kept: false,
            delays: std::mem::take(&mut self.delays),
            repeat: self.repeat,
            broken_at: None,
            started_at: None,
            in_flight: false,
            dropped: false,
            reported_bytes: initial_bytes,
            out_w: self.out_w,
            out_h: self.out_h,
            frame_bytes,
            decoded_frames: 1,
        };
        Arc::new(GifAnimStream {
            stream_id,
            image_id,
            raw_bytes: Arc::clone(&self.raw_bytes),
            raw_hash: self.raw_hash,
            max_alloc: self.max_alloc,
            budget,
            inner: Arc::new(Mutex::new(inner)),
        })
    }
}

impl Drop for DecodedGif {
    fn drop(&mut self) {
        if self.stream_id != 0 {
            drop_gif_worker_decoder(self.stream_id);
        }
    }
}

/// Why a decode gave no frame at the place asked for.
enum Stop {
    /// The file holds this many frames.
    End(usize),
    /// This frame cannot be read.
    Broken(usize),
}

struct FrameEntry {
    index: usize,
    image: Arc<RenderImage>,
}

struct AnimInner {
    current: FrameEntry,
    next: Option<FrameEntry>,
    next_is_fresh: bool,
    kept: HashMap<usize, Arc<RenderImage>>,
    retaining_round: bool,
    all_kept: bool,
    delays: Vec<Duration>,
    repeat: ImageRepeat,
    broken_at: Option<usize>,
    started_at: Option<Instant>,
    in_flight: bool,
    dropped: bool,
    reported_bytes: usize,
    out_w: u32,
    out_h: u32,
    frame_bytes: usize,
    decoded_frames: u64,
}

impl AnimInner {
    fn effective_repeat(&self) -> ImageRepeat {
        if self.broken_at.is_some() {
            ImageRepeat::Finite(1)
        } else {
            self.repeat
        }
    }

    fn round_total_bytes(&self, raw_len: usize) -> usize {
        raw_len.saturating_add(self.delays.len().saturating_mul(self.frame_bytes))
    }

    fn distinct_frame_count(&self) -> usize {
        let mut count = self.kept.len();
        if !self.kept.contains_key(&self.current.index) {
            count += 1;
        }
        if let Some(ref next) = self.next
            && next.index != self.current.index
            && !self.kept.contains_key(&next.index)
        {
            count += 1;
        }
        count
    }

    fn frame_at_index(&self, index: usize) -> Option<Arc<RenderImage>> {
        if self.current.index == index {
            return Some(Arc::clone(&self.current.image));
        }
        if let Some(ref next) = self.next
            && next.index == index
        {
            return Some(Arc::clone(&next.image));
        }
        self.kept.get(&index).cloned()
    }
}

fn sync_reported_bytes(budget: &AnimBudget, raw_len: usize, inner: &mut AnimInner) {
    if inner.dropped {
        return;
    }
    let new_bytes = raw_len.saturating_add(inner.distinct_frame_count().saturating_mul(inner.frame_bytes));
    if new_bytes > inner.reported_bytes {
        budget.add_anim_bytes(new_bytes - inner.reported_bytes);
    } else if new_bytes < inner.reported_bytes {
        budget.sub_anim_bytes(inner.reported_bytes - new_bytes);
    }
    inner.reported_bytes = new_bytes;
}

struct InFlightGuard {
    inner: Arc<Mutex<AnimInner>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.in_flight = false;
    }
}

/// Demand-driven animated GIF stream implementing [`AnimatedImageSource`].
pub(crate) struct GifAnimStream {
    stream_id: u64,
    image_id: ImageId,
    raw_bytes: Arc<[u8]>,
    raw_hash: u64,
    max_alloc: u64,
    budget: Arc<AnimBudget>,
    inner: Arc<Mutex<AnimInner>>,
}

impl Drop for GifAnimStream {
    fn drop(&mut self) {
        let released = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.dropped = true;
            let bytes = inner.reported_bytes;
            inner.reported_bytes = 0;
            inner.kept.clear();
            inner.next = None;
            bytes
        };
        self.budget.sub_anim_bytes(released);
        drop_gif_worker_decoder(self.stream_id);
    }
}

impl GifAnimStream {
    pub(crate) fn image_id(&self) -> ImageId {
        self.image_id
    }

    pub(crate) fn raw_hash(&self) -> u64 {
        self.raw_hash
    }

    pub(crate) fn current_size(&self) -> gpui::Size<gpui::DevicePixels> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        gpui::size(
            gpui::DevicePixels(inner.out_w as i32),
            gpui::DevicePixels(inner.out_h as i32),
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn current_render_image(&self) -> Arc<RenderImage> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&inner.current.image)
    }

    pub(crate) fn has_kept_frames(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !inner.kept.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn reported_bytes(&self) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.reported_bytes
    }

    pub(crate) fn evict_kept_frames(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let had = !inner.kept.is_empty();
        inner.kept.clear();
        inner.retaining_round = false;
        inner.all_kept = false;
        sync_reported_bytes(&self.budget, self.raw_bytes.len(), &mut inner);
        had
    }

    pub(crate) fn copy_playback_clock_from(&self, old: &GifAnimStream) {
        let started_at = old.inner.lock().unwrap_or_else(|e| e.into_inner()).started_at;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.started_at = started_at;
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn decoded_frame_count(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).decoded_frames
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn current_frame_index(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).current.index
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn kept_frame_count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).kept.len()
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn repeat(&self) -> ImageRepeat {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).effective_repeat()
    }

    fn finish_leaving_frame(&self, inner: &mut AnimInner, prev: FrameEntry) {
        let raw_len = self.raw_bytes.len();
        if inner.retaining_round {
            let round = inner.round_total_bytes(raw_len);
            if self.budget.may_keep_round(inner.reported_bytes, round) {
                inner.kept.insert(prev.index, prev.image);
                if inner.delays.len() > 1 && inner.kept.len() >= inner.delays.len() {
                    inner.all_kept = true;
                    drop_gif_worker_decoder(self.stream_id);
                }
            } else {
                inner.kept.clear();
                inner.retaining_round = false;
                inner.all_kept = false;
            }
        }
        sync_reported_bytes(&self.budget, raw_len, inner);
    }

    fn spawn_decode(
        &self,
        inner: &mut AnimInner,
        target_index: usize,
        executor: &BackgroundExecutor,
    ) -> Task<()> {
        inner.in_flight = true;
        let inner_arc = Arc::clone(&self.inner);
        let budget = Arc::clone(&self.budget);
        let raw_bytes = Arc::clone(&self.raw_bytes);
        let stream_id = self.stream_id;
        let max_alloc = self.max_alloc;
        let out_w = inner.out_w;
        let out_h = inner.out_h;
        let guard = InFlightGuard {
            inner: Arc::clone(&inner_arc),
        };
        executor.spawn(async move {
            let _guard = guard;
            {
                let inner = inner_arc.lock().unwrap_or_else(|e| e.into_inner());
                if inner.dropped {
                    return;
                }
            }
            let outcome = gif_worker_decode(stream_id, raw_bytes.clone(), target_index, max_alloc);
            let converted = match outcome {
                DecodeOutcome::Frame { index, frame } => {
                    frame_to_render_image(frame, out_w, out_h)
                        .map(|(img, delay)| (Some((index, img, delay)), None, None))
                }
                DecodeOutcome::Broken {
                    failed_index,
                    last_good,
                } => {
                    let lg = last_good
                        .and_then(|(i, f)| frame_to_render_image(f, out_w, out_h).map(|(img, d)| (i, img, d)));
                    Some((None, Some(Stop::Broken(failed_index)), lg))
                }
                DecodeOutcome::Eof {
                    eof_count,
                    last_good,
                } => {
                    let lg = last_good
                        .and_then(|(i, f)| frame_to_render_image(f, out_w, out_h).map(|(img, d)| (i, img, d)));
                    Some((None, Some(Stop::End(eof_count)), lg))
                }
            };
            let mut inner = inner_arc.lock().unwrap_or_else(|e| e.into_inner());
            if inner.dropped {
                drop_gif_worker_decoder(stream_id);
                return;
            }
            let Some((frame_res, stop, last_good)) = converted else {
                inner.broken_at = Some(inner.current.index);
                let stop_len = inner.current.index.saturating_add(1).min(inner.delays.len());
                inner.delays.truncate(stop_len.max(1));
                drop_gif_worker_decoder(stream_id);
                sync_reported_bytes(&budget, raw_bytes.len(), &mut inner);
                return;
            };
            if let Some((index, image, delay)) = frame_res {
                if index < inner.delays.len() {
                    inner.delays[index] = delay;
                }
                inner.next = Some(FrameEntry { index, image });
                inner.next_is_fresh = true;
                inner.decoded_frames = inner.decoded_frames.saturating_add(1);
                sync_reported_bytes(&budget, raw_bytes.len(), &mut inner);
            } else if let Some(stop) = stop {
                if let Some((lg_idx, lg_img, lg_delay)) = last_good {
                    if lg_idx < inner.delays.len() {
                        inner.delays[lg_idx] = lg_delay;
                    }
                    if inner.current.index < lg_idx {
                        inner.next = Some(FrameEntry {
                            index: lg_idx,
                            image: lg_img,
                        });
                        inner.next_is_fresh = true;
                        inner.decoded_frames = inner.decoded_frames.saturating_add(1);
                    }
                }
                match stop {
                    Stop::End(count) => {
                        inner.delays.truncate(count.max(1));
                        if inner.delays.len() > 1 && inner.kept.len() >= inner.delays.len() {
                            inner.all_kept = true;
                            drop_gif_worker_decoder(stream_id);
                        }
                    }
                    Stop::Broken(failed_index) => {
                        let stop_at = failed_index.saturating_sub(1);
                        inner.broken_at = Some(stop_at);
                        inner.delays.truncate(stop_at + 1);
                        drop_gif_worker_decoder(stream_id);
                    }
                }
                sync_reported_bytes(&budget, raw_bytes.len(), &mut inner);
            }
        })
    }

    fn current_animated_frame(inner: &AnimInner) -> AnimatedImageFrame {
        AnimatedImageFrame {
            frame_index: inner.current.index,
            image: Arc::clone(&inner.current.image),
            image_frame_index: 0,
        }
    }
}

impl AnimatedImageSource for GifAnimStream {
    fn image_id(&self) -> ImageId {
        self.image_id
    }

    fn step(
        &self,
        now: Instant,
        reduce_motion: bool,
        executor: Option<&BackgroundExecutor>,
    ) -> AnimatedImageStep {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if reduce_motion {
            if inner.current.index != 0 {
                if let Some(frame0) = inner.frame_at_index(0) {
                    inner.current = FrameEntry {
                        index: 0,
                        image: frame0,
                    };
                    inner.next = None;
                    inner.next_is_fresh = false;
                    sync_reported_bytes(&self.budget, self.raw_bytes.len(), &mut inner);
                } else {
                    let (out_w, out_h) = (inner.out_w, inner.out_h);
                    let outcome = gif_worker_decode(
                        self.stream_id,
                        Arc::clone(&self.raw_bytes),
                        0,
                        self.max_alloc,
                    );
                    if let DecodeOutcome::Frame { index: 0, frame } = outcome
                        && let Some((frame0, delay0)) = frame_to_render_image(frame, out_w, out_h)
                    {
                        if let Some(first) = inner.delays.first_mut() {
                            *first = delay0;
                        }
                        inner.current = FrameEntry {
                            index: 0,
                            image: frame0,
                        };
                        inner.next = None;
                        inner.next_is_fresh = false;
                        inner.decoded_frames = inner.decoded_frames.saturating_add(1);
                        sync_reported_bytes(&self.budget, self.raw_bytes.len(), &mut inner);
                    }
                }
            }
            return AnimatedImageStep {
                frame: Self::current_animated_frame(&inner),
                next_delay: None,
                decode_ready: None,
            };
        }

        let Some(started_at) = inner.started_at.or_else(|| {
            if executor.is_some() {
                inner.started_at = Some(now);
                Some(now)
            } else {
                None
            }
        }) else {
            return AnimatedImageStep {
                frame: Self::current_animated_frame(&inner),
                next_delay: None,
                decode_ready: None,
            };
        };

        if let Some(stop_at) = inner.broken_at
            && inner.current.index == stop_at
        {
            return AnimatedImageStep {
                frame: Self::current_animated_frame(&inner),
                next_delay: None,
                decode_ready: None,
            };
        }

        let elapsed = now.saturating_duration_since(started_at);
        let repeat = inner.effective_repeat();
        let (target, rem) = image_frame_at(&inner.delays, repeat, elapsed);
        let total_frames = inner.delays.len().max(1);
        let target = target.min(total_frames - 1);
        let mut decode_ready = None;
        let mut next_delay = rem;

        if target == inner.current.index {
            if let Some(executor) = executor
                && rem.is_some()
                && !inner.in_flight
                && total_frames > 1
            {
                let upcoming = (inner.current.index + 1) % total_frames;
                let have_upcoming = inner.kept.contains_key(&upcoming)
                    || inner.next.as_ref().is_some_and(|n| n.index == upcoming);
                if !have_upcoming {
                    decode_ready = Some(self.spawn_decode(&mut inner, upcoming, executor));
                }
            }
        } else if let Some(img) = inner.kept.get(&target).cloned() {
            let prev = std::mem::replace(
                &mut inner.current,
                FrameEntry {
                    index: target,
                    image: img,
                },
            );
            inner.next_is_fresh = false;
            let wrapped = target == 0 && prev.index > 0;
            self.finish_leaving_frame(&mut inner, prev);
            if wrapped && !inner.all_kept {
                let round = inner.round_total_bytes(self.raw_bytes.len());
                inner.retaining_round = self.budget.may_keep_round(inner.reported_bytes, round);
            }
            if let Some(executor) = executor
                && rem.is_some()
                && !inner.in_flight
                && total_frames > 1
            {
                let upcoming = (target + 1) % total_frames;
                let have_upcoming = inner.kept.contains_key(&upcoming)
                    || inner.next.as_ref().is_some_and(|n| n.index == upcoming);
                if !have_upcoming {
                    decode_ready = Some(self.spawn_decode(&mut inner, upcoming, executor));
                }
            }
        } else if inner
            .next
            .as_ref()
            .is_some_and(|n| n.index == target || inner.next_is_fresh)
        {
            let next_entry = inner.next.take().unwrap();
            let landed_on_target = next_entry.index == target;
            let landed_index = next_entry.index;
            let prev = std::mem::replace(&mut inner.current, next_entry);
            inner.next_is_fresh = false;
            let wrapped = landed_index == 0 && prev.index > 0;
            self.finish_leaving_frame(&mut inner, prev);
            if wrapped && !inner.all_kept {
                let round = inner.round_total_bytes(self.raw_bytes.len());
                inner.retaining_round = self.budget.may_keep_round(inner.reported_bytes, round);
            }
            if let Some(executor) = executor
                && !inner.in_flight
                && total_frames > 1
            {
                if landed_on_target {
                    if rem.is_some() && inner.broken_at != Some(landed_index) {
                        let upcoming = (landed_index + 1) % total_frames;
                        if !inner.kept.contains_key(&upcoming) {
                            decode_ready = Some(self.spawn_decode(&mut inner, upcoming, executor));
                        }
                    }
                } else {
                    decode_ready = Some(self.spawn_decode(&mut inner, target, executor));
                    next_delay = None;
                }
            } else if !landed_on_target {
                next_delay = None;
            }
        } else {
            if inner.next.take().is_some() {
                inner.next_is_fresh = false;
                sync_reported_bytes(&self.budget, self.raw_bytes.len(), &mut inner);
            }
            next_delay = None;
            if let Some(executor) = executor
                && !inner.in_flight
            {
                decode_ready = Some(self.spawn_decode(&mut inner, target, executor));
            }
        }

        AnimatedImageStep {
            frame: Self::current_animated_frame(&inner),
            next_delay,
            decode_ready,
        }
    }

    fn next_delay(&self, now: Instant) -> Option<Duration> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let started_at = inner.started_at?;
        if let Some(stop_at) = inner.broken_at
            && inner.current.index == stop_at
        {
            return None;
        }
        let elapsed = now.saturating_duration_since(started_at);
        let repeat = inner.effective_repeat();
        let (target, rem) = image_frame_at(&inner.delays, repeat, elapsed);
        let target = target.min(inner.delays.len().saturating_sub(1));
        if target != inner.current.index {
            let ready = inner.kept.contains_key(&target)
                || inner
                    .next
                    .as_ref()
                    .is_some_and(|n| n.index == target || inner.next_is_fresh);
            if ready {
                Some(Duration::ZERO)
            } else if inner.in_flight {
                None
            } else {
                Some(Duration::ZERO)
            }
        } else {
            rem
        }
    }

    fn is_frame_retained(&self, frame_index: usize) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.current.index == frame_index || inner.kept.contains_key(&frame_index)
    }
}
