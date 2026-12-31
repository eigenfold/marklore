//! Drive the actual scheduling, completion and upload entries. Only the
//! worker queue and the atlas are replaced, so completion and take can be
//! separated without sleeping or running a window event loop.
use super::*;

fn bitmap((w, h): Dimensions) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(w, h))]))
}

fn stream_with_natural(
    budget: &Arc<AnimBudget>,
    count: usize,
    dims: Dimensions,
    natural: Dimensions,
) -> (Arc<GifAnimStream>, mpsc::Receiver<Work>) {
    let (tx, rx) = mpsc::channel();
    let gif = DecodedGif {
        decoder: Decoder::new(DecoderPool(Arc::new(tx))),
        frame0: bitmap(dims),
        raw_bytes: Arc::from([0u8; 1]),
        out_w: dims.0,
        out_h: dims.1,
        natural,
        max_alloc: budget.budget() as u64,
        repeat: ImageRepeat::Infinite,
        timeline: ImageTimeline::new((0..count).map(|_| Duration::from_millis(20))),
        pending: PendingCharge::new(budget.clone(), 0, 0),
    };
    (gif.into_stream(budget.clone()), rx)
}

fn stream(
    budget: &Arc<AnimBudget>,
    count: usize,
    dims: Dimensions,
) -> (Arc<GifAnimStream>, mpsc::Receiver<Work>) {
    stream_with_natural(budget, count, dims, dims)
}

#[derive(Clone, Copy)]
enum CompleteKind {
    Ready,
    ResizeFailed,
    Stopped,
}

fn complete(source: &GifAnimStream, queue: &mpsc::Receiver<Work>, kind: CompleteKind) {
    loop {
        match queue.try_recv().expect("scheduled turn") {
            Work::Release(_) => continue,
            Work::Turn(_) => break,
            _ => panic!("unexpected work"),
        }
    }
    let (token, key) = source.begin_turn().expect("requested frame");
    let result = match kind {
        CompleteKind::Ready => Outcome::Ready(key, bitmap(key.size)),
        CompleteKind::ResizeFailed => Outcome::ResizeFailed,
        CompleteKind::Stopped => Outcome::Stopped,
    };
    source.finish_turn(token, key, result);
}

#[derive(Default)]
struct StreamAtlas {
    frames: HashMap<usize, (u64, usize)>,
    bytes: usize,
    pruned_epoch: Option<u64>,
}

#[derive(Default)]
struct WindowAtlases(HashMap<(usize, WindowId), StreamAtlas>);

impl WindowAtlases {
    fn upload(
        &mut self,
        source: &GifAnimStream,
        stream_ix: usize,
        window: WindowId,
        frame: &AnimatedImageFrame,
        shown: bool,
    ) -> bool {
        let atlas = self.0.entry((stream_ix, window)).or_default();
        if let Some(img) = &frame.image {
            let sz = img.size(frame.image_frame_index);
            let frame_bytes = pixels((sz.width.0 as u32, sz.height.0 as u32));
            let old = atlas
                .frames
                .insert(frame.frame_index, (frame.version, frame_bytes));
            atlas.bytes = atlas
                .bytes
                .saturating_sub(old.map_or(0, |(_, b)| b))
                .saturating_add(frame_bytes);
            source.frame_uploaded(window, frame.frame_index, frame.version, atlas.bytes, shown);
            true
        } else if atlas
            .frames
            .get(&frame.frame_index)
            .is_some_and(|&(v, _)| v == frame.version)
        {
            source.frame_uploaded(window, frame.frame_index, frame.version, atlas.bytes, shown);
            true
        } else {
            false
        }
    }

    fn prune(
        &mut self,
        source: &GifAnimStream,
        stream_ix: usize,
        window: WindowId,
        displayed: Option<usize>,
    ) {
        let epoch = source.retention_epoch(window);
        let Some(atlas) = self.0.get_mut(&(stream_ix, window)) else {
            return;
        };
        if epoch.is_some_and(|ep| atlas.pruned_epoch == Some(ep)) {
            return;
        }
        let mut removed_any = false;
        atlas.frames.retain(|&fi, &mut (ver, fb)| {
            if displayed == Some(fi) || source.is_frame_retained(window, fi, ver) {
                return true;
            }
            atlas.bytes = atlas.bytes.saturating_sub(fb);
            source.frame_removed(window, fi);
            removed_any = true;
            false
        });
        atlas.pruned_epoch = epoch;
        let is_empty = atlas.frames.is_empty();
        let bytes = atlas.bytes;
        if is_empty {
            self.0.remove(&(stream_ix, window));
        }
        if removed_any {
            source.atlas_bytes_changed(window, bytes);
        }
    }

    fn lose(&mut self, source: &GifAnimStream, stream_ix: usize, window: WindowId) {
        self.0.remove(&(stream_ix, window));
        source.atlas_bytes_changed(window, 0);
    }

    fn evict_frame(
        &mut self,
        source: &GifAnimStream,
        stream_ix: usize,
        window: WindowId,
        index: usize,
    ) {
        let Some(atlas) = self.0.get_mut(&(stream_ix, window)) else {
            return;
        };
        if let Some((_, fb)) = atlas.frames.remove(&index) {
            atlas.bytes = atlas.bytes.saturating_sub(fb);
        }
        let bytes = atlas.bytes;
        if atlas.frames.is_empty() {
            self.0.remove(&(stream_ix, window));
        }
        source.frame_removed(window, index);
        source.atlas_bytes_changed(window, bytes);
    }

    fn frame_count(&self, stream_ix: usize, window: WindowId) -> usize {
        self.0
            .get(&(stream_ix, window))
            .map_or(0, |a| a.frames.len())
    }
}

fn drain_pressure(
    budget: &AnimBudget,
    pressure_rx: &async_channel::Receiver<()>,
    streams: &[&GifAnimStream],
    atlases: &mut WindowAtlases,
    windows: &[WindowId],
    last: &[[Option<usize>; 2]],
) {
    let mut signaled = false;
    while pressure_rx.try_recv().is_ok() {
        signaled = true;
    }
    if !signaled || budget.committed() <= budget.budget() {
        return;
    }
    for s in streams {
        s.defer_optional();
        if budget.committed() <= budget.budget() {
            return;
        }
    }
    while budget.committed() > budget.budget() {
        let Some((ix, s)) = streams
            .iter()
            .copied()
            .enumerate()
            .find(|(_, s)| s.has_kept_frames())
        else {
            break;
        };
        s.evict_kept_frames();
        for (wi, &w) in windows.iter().enumerate() {
            atlases.prune(s, ix, w, last[ix][wi]);
        }
    }
}

#[test]
fn playback_scenes() {
    let table = include_str!("../../../marklore-core/tests/fixtures/rules/gif-playback.tsv");
    for line in table.lines().filter(|l| !l.starts_with('#')) {
        let mut columns = line.split('\t');
        let name = columns.next().unwrap();
        let events = columns.next().unwrap();
        let expected = columns.next().unwrap();
        let pair = name == "two-896x512x8";
        let budget = AnimBudget::new(crate::images::DECODED_BUDGET_BYTES);
        let pressure_rx = budget.pressure();
        let (count, full) = if pair { (8, (896, 512)) } else { (3, (400, 100)) };
        let first = stream(&budget, count, full);
        let second = pair.then(|| stream(&budget, count, full));
        let mut leases = HashMap::new();
        let mut atlases = WindowAtlases::default();
        let mut shown = Vec::new();
        let mut dims = full;
        let mut last = [[None; 2]; 2];
        let mut saw_b = false;
        let (a, b) = (WindowId::from(1), WindowId::from(2));
        for event in events.split_whitespace() {
            let (ms, action) = event.split_once(':').unwrap();
            let now = Duration::from_millis(ms.parse().unwrap());
            let is_b = action == "B";
            let w = if is_b { b } else { a };
            let source_ix = usize::from(pair && is_b);
            let (source, _) = if source_ix == 1 {
                second.as_ref().unwrap()
            } else {
                &first
            };
            let lease = |(x, y): Dimensions| Arc::new(size(DevicePixels(x as i32), DevicePixels(y as i32)));
            match action {
                "joinB" => {
                    let place = lease(dims);
                    source.display_size(b, &place);
                    leases.insert(b, place);
                }
                "small" | "large" => {
                    dims = if action == "small" { (160, 40) } else { full };
                    if let Some(place) = leases.get_mut(&a) {
                        *place = lease(dims);
                        source.display_size(a, place);
                        source.on_placements_changed(a);
                    }
                }
                "hideA" | "closeA" => {
                    leases.remove(&a);
                    source.on_placements_changed(a);
                    if action == "closeA" {
                        atlases.lose(source, source_ix, a);
                    }
                    let p = source.state.lock().unwrap();
                    assert_eq!((p.round_headroom, p.working_bytes), (0, 0), "{name} {event}");
                    assert!(p.request.is_none() && p.next.is_none(), "{name} {event}");
                    if action == "closeA" {
                        assert!(p.windows.is_empty(), "{name} {event} left window entry");
                    }
                }
                "loseB" | "evictB0" => {
                    if action == "loseB" {
                        atlases.lose(source, 0, b);
                    } else {
                        atlases.evict_frame(source, 0, b, 0);
                    }
                    last[0][1] = None;
                }
                "done" | "doneB" | "fail" | "stop" => {
                    let (s, queue) = if action == "doneB" {
                        second.as_ref().unwrap()
                    } else {
                        &first
                    };
                    let kind = match action {
                        "fail" => CompleteKind::ResizeFailed,
                        "stop" => CompleteKind::Stopped,
                        _ => CompleteKind::Ready,
                    };
                    complete(s, queue, kind);
                }
                "A" | "B" => {
                    if is_b {
                        saw_b = true;
                    }
                    leases.entry(w).or_insert_with(|| {
                        let place = lease(dims);
                        source.display_size(w, &place);
                        place
                    });
                    let mut p = source.state.lock().unwrap();
                    let (frame, retain, delay, _) = source.take_step(&mut p, w, now, false);
                    assert_eq!(source.delay(&p, now), delay, "{name} {event}");
                    drop(p);
                    if let Some(retain_frame) = &retain {
                        assert!(
                            atlases.upload(source, source_ix, w, retain_frame, false),
                            "{name} {event} retain upload failed"
                        );
                    }
                    let slot = &mut last[source_ix][usize::from(is_b)];
                    if atlases.upload(source, source_ix, w, &frame, true) {
                        *slot = Some(frame.frame_index);
                    } else {
                        let mut p = source.state.lock().unwrap();
                        source.repair(&mut p, w, frame.frame_index);
                    }
                    let displayed = *slot;
                    atlases.prune(source, source_ix, w, displayed);
                    shown.push(format!(
                        "{action}{}",
                        displayed.map_or_else(|| "-".into(), |i| i.to_string())
                    ));
                    let p = source.state.lock().unwrap();
                    if pair && is_b && now.is_zero() {
                        assert!(p.request.is_none() && p.play.deferred, "{name} {event}");
                        assert!(first.0.has_kept_frames(), "{name} {event}");
                    }
                    if name == "slow-resize" && ms != "0" {
                        assert_eq!(p.current.key.size, if ms == "40" { full } else { dims });
                    }
                    if !p.failed.is_empty() {
                        assert!(p.request.is_none(), "{name} {event}");
                    }
                }
                _ => panic!("unknown event {event}"),
            }
            if let Some((sec, _)) = &second {
                drain_pressure(
                    &budget,
                    &pressure_rx,
                    &[first.0.as_ref(), sec.as_ref()],
                    &mut atlases,
                    &[a, b],
                    &last,
                );
            } else {
                drain_pressure(
                    &budget,
                    &pressure_rx,
                    &[first.0.as_ref()],
                    &mut atlases,
                    &[a, b],
                    &last,
                );
            }
            if pair {
                assert!(
                    budget.committed() <= budget.budget(),
                    "{name} {event} committed={} budget={}",
                    budget.committed(),
                    budget.budget()
                );
                if saw_b {
                    assert!(first.0.has_kept_frames(), "{name} {event} first lost round");
                    assert!(!second.as_ref().unwrap().0.has_kept_frames(), "{name} {event} second kept round");
                }
            }
        }
        assert_eq!(shown.join(" "), expected, "{name}");
        if name == "slow-refill" || name == "partial-loss" {
            let p = first.0.state.lock().unwrap();
            assert!(p.request.is_none(), "{name} pending request at end");
            drop(p);
            while let Ok(work) = first.1.try_recv() {
                assert!(matches!(work, Work::Release(_)), "{name} unexpected queued work");
            }
        }
        if name == "last-good" {
            let p = first.0.state.lock().unwrap();
            assert_eq!(p.repeat, ImageRepeat::Finite(1), "{name} repeat");
            drop(p);
            assert!(!first.0.has_kept_frames(), "{name} still collecting");
        }
        if pair {
            assert_eq!(atlases.frame_count(0, a), 4, "{name} first frames");
            assert_eq!(atlases.frame_count(1, b), 1, "{name} second frames");
        }
    }
}

#[test]
fn reduce_motion_resize_and_window_close_cleanup() {
    let a = WindowId::from(1);
    let lease = |(x, y): Dimensions| Arc::new(size(DevicePixels(x as i32), DevicePixels(y as i32)));

    // Rare 1: reduced motion still re-decodes frame 0 when demand grows.
    {
        let budget = AnimBudget::new(crate::images::DECODED_BUDGET_BYTES);
        let (source, queue) = stream_with_natural(&budget, 3, (160, 40), (400, 100));
        let place = lease((400, 100));
        source.display_size(a, &place);
        let mut atlases = WindowAtlases::default();
        let (frame, _, _, _) =
            source.take_step(&mut source.state.lock().unwrap(), a, Duration::ZERO, true);
        assert!(atlases.upload(&source, 0, a, &frame, true));
        {
            let p = source.state.lock().unwrap();
            assert_eq!(
                p.request.as_ref().map(|r| (matches!(r.purpose, Purpose::Poster), r.target)),
                Some((true, Target { index: 0, size: (400, 100) }))
            );
        }
        complete(&source, &queue, CompleteKind::Ready);
        let (frame, _, _, _) = source.take_step(
            &mut source.state.lock().unwrap(),
            a,
            Duration::from_millis(1),
            true,
        );
        assert!(atlases.upload(&source, 0, a, &frame, true));
        let p = source.state.lock().unwrap();
        assert_eq!(p.current.key, Target { index: 0, size: (400, 100) });
        assert!(p.request.is_none());
        assert_eq!(source.order(&p, Duration::from_millis(2)), Order::Stop);
    }

    // Rare 2: an optional prefetch crossing its deadline keeps budget reserved in_transfer.
    {
        let budget = AnimBudget::new(crate::images::DECODED_BUDGET_BYTES);
        let (source, _queue) = stream(&budget, 10, (896, 512));
        let place = lease((896, 512));
        source.display_size(a, &place);
        let mut atlases = WindowAtlases::default();
        let (frame, _, _, _) =
            source.take_step(&mut source.state.lock().unwrap(), a, Duration::ZERO, false);
        assert!(atlases.upload(&source, 0, a, &frame, true));
        assert!(source.state.lock().unwrap().request.as_ref().is_some_and(|r| r.optional));
        let _ = source.take_step(
            &mut source.state.lock().unwrap(),
            a,
            Duration::from_millis(20),
            false,
        );
        let p = source.state.lock().unwrap();
        assert!(p.request.as_ref().is_some_and(|r| !r.optional));
        assert_eq!(p.in_transfer, pixels((896, 512)));
        drop(p);
        assert!(budget.try_claim(0, 0, 8 * pixels((896, 512))).is_none());
    }

    // Rare 3: atlas_bytes_changed(w, 0) before on_placements_changed(w) leaves no empty entry.
    {
        let budget = AnimBudget::new(crate::images::DECODED_BUDGET_BYTES);
        let (source, _queue) = stream(&budget, 3, (400, 100));
        let place = lease((400, 100));
        source.display_size(a, &place);
        let mut atlases = WindowAtlases::default();
        let (frame, _, _, _) =
            source.take_step(&mut source.state.lock().unwrap(), a, Duration::ZERO, false);
        assert!(atlases.upload(&source, 0, a, &frame, true));
        atlases.lose(&source, 0, a);
        drop(place);
        source.on_placements_changed(a);
        assert!(source.state.lock().unwrap().windows.is_empty());
    }
}

#[cfg(feature = "shot")]
mod window_tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::prelude::*;
    use gpui::{
        AnyWindowHandle, Bounds, Context, ScrollHandle, Size, UniformListScrollHandle,
        WeakEntity, Window, WindowVisibility, canvas, div, point, px, size, uniform_list,
    };

    use crate::images::tests::suite::{
        GifSizedView, drain_anim_tasks, load_gif_into_store, make_compact_solid_gif,
        make_gif_paint, make_test_gif,
    };
    use crate::images::{DECODED_BUDGET_BYTES, ImagePaint, ImageStore};

    struct StackedGifView(Vec<(Rc<ImagePaint>, Size<gpui::Pixels>)>);

    impl Render for StackedGifView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let items = self.0.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, w, cx| {
                    for (ix, (paint, sz)) in items.iter().enumerate() {
                        paint.paint(
                            Bounds {
                                origin: point(bounds.origin.x, bounds.origin.y + px(ix as f32 * 4.0)),
                                size: *sz,
                            },
                            w,
                            cx,
                        );
                    }
                },
            )
            .w(px(460.0))
            .h(px(270.0))
        }
    }

    #[test]
    fn still_picture_and_new_file_respect_promised_round() {
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // 8 frames x 896x512 = 14 MiB; 500 cs delay holds headroom without prefetching yet.
        let frames: Vec<(u16, u8)> = (0..8).map(|i| (500, (i & 1) as u8)).collect();
        let gif = make_compact_solid_gif(896, 512, &frames, Some(0), 0, b'p');
        let stream = load_gif_into_store(&mut cx, &store, 2700, gif);
        let paint = make_gif_paint(&store, 2700);
        let window = cx.add_window(|w, _| {
            w.activate_window();
            GifSizedView(vec![(paint, size(px(448.0), px(256.0)))])
        });
        window.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
        AnyWindowHandle::from(window)
            .update(&mut cx, |_, w, cx| w.draw(cx).clear(cx))
            .unwrap();
        drain_anim_tasks(&mut cx);
        assert!(stream.has_kept_frames(), "initial round must be promised");

        // (a) New still load evicts off-screen still, not the promised round.
        store.update(&mut cx, |s, cx| {
            s.test_load_still(2701, 1024, 256, false, cx); // 1 MiB unpinned
            s.test_advance_frames_and_evict(&[], 0, cx);
            s.test_load_still(2702, 512, 512, true, cx); // 1 MiB pinned -> 14+1+1+hdr > 16 MiB
            assert!(s.test_is_unloaded(2701), "off-screen still must yield first");
            assert!(s.test_is_loaded(2702), "new still must stay");
            assert!(stream.has_kept_frames(), "new still must not evict promised round");
        });

        // (b) Still upgrade evicts off-screen still, not the promised round.
        store.update(&mut cx, |s, cx| {
            s.test_advance_frames_and_evict(&[], 0, cx); // unpin 2702 (1 MiB)
            s.test_load_still(2703, 512, 256, true, cx); // 0.5 MiB pinned
            assert!(s.test_upgrade_still(2703, 1024, 384, true, cx)); // 1.5 MiB pinned
            assert!(s.test_is_unloaded(2702), "unpinned still must yield to upgrade");
            assert!(stream.has_kept_frames(), "upgrade must not evict promised round");
        });

        // (c) New GIF file load evicts off-screen still, not the promised round.
        store.update(&mut cx, |s, cx| {
            s.test_advance_frames_and_evict(&[], 0, cx); // unpin 2703 (1.5 MiB)
        });
        let small_gif = make_compact_solid_gif(896, 512, &[(10, 0), (10, 1)], Some(0), 0, b'q');
        let _second = load_gif_into_store(&mut cx, &store, 2704, small_gif);
        store.update(&mut cx, |s, _| {
            assert!(s.test_is_unloaded(2703), "off-screen still must yield to new gif");
            assert!(stream.has_kept_frames(), "new gif must not evict promised round");
        });

        // (d) A pinned 9 MiB still forces the promised round to yield.
        store.update(&mut cx, |s, cx| {
            s.test_load_still(2705, 1536, 1536, true, cx);
            assert!(s.test_is_loaded(2705), "pinned 9 MiB still must load");
        });
        drain_anim_tasks(&mut cx);
        assert!(!stream.has_kept_frames(), "pinned 9 MiB still must reclaim promised round");
    }

    #[test]
    fn two_windows_under_tight_budget_keep_collected_round() {
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // A: 7x896x512 = 12.25 MiB in w1; B: 4x896x512 (1.75 MiB/frame) in w1 + w2 = 3.50 MiB.
        let gif_a = make_compact_solid_gif(
            896,
            512,
            &(0..7).map(|i| (10, (i & 1) as u8)).collect::<Vec<_>>(),
            Some(0),
            0,
            b'a',
        );
        let gif_b = make_compact_solid_gif(
            896,
            512,
            &(0..4).map(|i| (10, (i & 1) as u8)).collect::<Vec<_>>(),
            Some(0),
            0,
            b'b',
        );
        let a = load_gif_into_store(&mut cx, &store, 2710, gif_a);
        let b = load_gif_into_store(&mut cx, &store, 2711, gif_b);
        let pa = make_gif_paint(&store, 2710);
        let pb1 = make_gif_paint(&store, 2711);
        let pb2 = make_gif_paint(&store, 2711);
        let sz = size(px(448.0), px(256.0));
        let w1 = cx.add_window(|w, _| {
            w.activate_window();
            StackedGifView(vec![(pa, sz), (pb1, sz)])
        });
        let w2 = cx.add_window(|w, _| {
            w.activate_window();
            StackedGifView(vec![(pb2, sz)])
        });
        for win in [w1, w2] {
            win.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
            AnyWindowHandle::from(win)
                .update(&mut cx, |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
        }
        drain_anim_tasks(&mut cx);
        assert!(a.has_kept_frames(), "A must claim the 7-frame round");
        assert!(!b.has_kept_frames(), "B must not claim a second round");
        for step in 1..=14 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(a.kept_frame_count(), (step + 1).min(7), "step {step}");
            assert!(!b.has_kept_frames(), "step {step} B must stay streaming");
        }
        let a_decodes = a.decoded_frame_count();
        w1.update(&mut cx, |_, w, _| w.fail_next_anim_upload()).unwrap();
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(a.kept_frame_count(), 7, "upload failure must keep A round");
        cx.executor().advance_clock(Duration::from_millis(250));
        drain_anim_tasks(&mut cx);
        assert_eq!(a.kept_frame_count(), 7, "retry must keep A round");
        assert_eq!(a.decoded_frame_count(), a_decodes, "A must not re-decode");
    }

    #[test]
    fn hiding_large_window_frees_its_round_and_small_window_collects() {
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_compact_solid_gif(
            896,
            512,
            &(0..8).map(|i| (10, (i & 1) as u8)).collect::<Vec<_>>(),
            Some(0),
            0,
            b'h',
        );
        let stream = load_gif_into_store(&mut cx, &store, 2715, gif);
        let id = stream.image_id();
        let p_large = make_gif_paint(&store, 2715);
        let p_small = make_gif_paint(&store, 2715);
        let w_large = cx.add_window(|w, _| {
            w.activate_window();
            GifSizedView(vec![(p_large, size(px(448.0), px(256.0)))])
        });
        let w_small = cx.add_window(|w, _| {
            w.activate_window();
            GifSizedView(vec![(p_small, size(px(112.0), px(64.0)))])
        });
        for win in [w_large, w_small] {
            win.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
            AnyWindowHandle::from(win)
                .update(&mut cx, |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
        }
        drain_anim_tasks(&mut cx);
        for _ in 0..2 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
        }
        assert!(stream.has_kept_frames(), "w_large must collect at 896x512");
        cx.simulate_window_visibility_change(w_large.into(), WindowVisibility::Hidden);
        drain_anim_tasks(&mut cx);
        assert!(
            !w_large
                .update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(id, 0))
                .unwrap(),
            "hidden large window must prune extra frame 0"
        );
        assert!(!stream.has_kept_frames(), "hiding large window must release round");
        assert!(
            store.update(&mut cx, |s, _| s.test_committed_bytes()) < 4 * 1024 * 1024,
            "committed bytes must drop after hiding large window"
        );
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
        }
        assert_eq!(stream.current_size(), (224, 128), "small window must resize down");
        assert_eq!(stream.kept_frame_count(), 8, "small window must collect all 8 frames");
        let decodes = stream.decoded_frame_count();
        for _ in 0..8 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
        }
        assert_eq!(stream.decoded_frame_count(), decodes, "small window round must play with 0 decodes");
    }

    #[test]
    fn dropped_picture_in_plain_scroll_layer_reenters_image_lookup() {
        struct PlainScrollView(Rc<ImagePaint>, ScrollHandle);
        impl Render for PlainScrollView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let picture = self.0.clone();
                div()
                    .id("plain-scroll")
                    .overflow_y_scroll()
                    .track_scroll(&self.1)
                    .w(px(32.0))
                    .h(px(64.0))
                    .bg(gpui::white())
                    .child(
                        div().h(px(256.0)).child(
                            canvas(|_, _, _| (), move |bounds, _, w, cx| {
                                picture.paint(bounds, w, cx);
                            })
                            .size(px(32.0)),
                        ),
                    )
            }
        }
        for animated in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let key_id = 2718;
            let id = if animated {
                let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
                load_gif_into_store(&mut cx, &store, key_id, gif).image_id()
            } else {
                store.update(&mut cx, |s, cx| s.test_load_still(key_id, 64, 64, true, cx))
            };
            let handle = ScrollHandle::new();
            let window = cx.add_window(|w, _| {
                w.activate_window();
                w.set_view_retention(true);
                w.set_scroll_layers(true);
                w.record_picture_rows_for_test(false);
                PlainScrollView(make_gif_paint(&store, key_id), handle)
            });
            let draw = |cx: &mut gpui::TestAppContext| {
                AnyWindowHandle::from(window)
                    .update(cx, |_, w, cx| w.draw(cx).clear(cx))
                    .unwrap();
                drain_anim_tasks(cx);
            };
            window.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
            draw(&mut cx);
            assert!(
                window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap(),
                "recorded {animated}"
            );
            window
                .update(&mut cx, |view, w, cx| {
                    w.record_picture_rows_for_test(true);
                    view.1.set_offset(point(px(0.0), px(-64.0)));
                    cx.notify();
                })
                .unwrap();
            draw(&mut cx);
            assert!(
                window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap(),
                "composited {animated}"
            );
            store.update(&mut cx, |s, cx| {
                s.test_advance_frames_and_evict(&[], DECODED_BUDGET_BYTES, cx);
                assert!(s.test_is_unloaded(key_id), "evicted {animated}");
            });
            cx.run_until_parked();
            assert!(
                !window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap(),
                "dropped plain layer must forget picture {animated}"
            );
            window
                .update(&mut cx, |view, w, cx| {
                    w.record_picture_rows_for_test(true);
                    view.1.set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                })
                .unwrap();
            draw(&mut cx);
            assert!(
                store.update(&mut cx, |s, _| !s.test_is_unloaded(key_id)),
                "scrolling back must re-enter lookup {animated}"
            );
        }
    }

    #[test]
    fn dropping_one_picture_in_list_keeps_other_rows() {
        struct TwoPicRows(
            Rc<ImagePaint>,
            Rc<ImagePaint>,
            UniformListScrollHandle,
            Rc<Cell<usize>>,
        );
        impl Render for TwoPicRows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let p0 = self.0.clone();
                let p1 = self.1.clone();
                let paints1 = self.3.clone();
                div().size_full().bg(gpui::white()).child(
                    uniform_list("two-pic-rows", 32, move |range, _, _| {
                        range
                            .map(|i| {
                                let p0 = p0.clone();
                                let p1 = p1.clone();
                                let paints1 = paints1.clone();
                                canvas(|_, _, _| (), move |bounds, _, w, cx| {
                                    if i == 0 {
                                        p0.paint(bounds, w, cx);
                                    } else if i == 1 {
                                        paints1.set(paints1.get() + 1);
                                        p1.paint(bounds, w, cx);
                                    }
                                })
                                .size(px(32.0))
                            })
                            .collect()
                    })
                    .track_scroll(&self.2)
                    .w(px(32.0))
                    .h(px(64.0)),
                )
            }
        }
        for animated in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let (k0, k1) = (2720, 2721);
            let load = |cx: &mut gpui::TestAppContext, key_id: u64| {
                if animated {
                    let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
                    load_gif_into_store(cx, &store, key_id, gif).image_id()
                } else {
                    store.update(cx, |s, cx| s.test_load_still(key_id, 64, 64, true, cx))
                }
            };
            let id0 = load(&mut cx, k0);
            let id1 = load(&mut cx, k1);
            let row1_paints = Rc::new(Cell::new(0usize));
            let paints1 = row1_paints.clone();
            let window = cx.add_window(|w, _| {
                w.activate_window();
                w.set_view_retention(true);
                w.set_scroll_layers(true);
                w.record_picture_rows_for_test(false);
                TwoPicRows(
                    make_gif_paint(&store, k0),
                    make_gif_paint(&store, k1),
                    UniformListScrollHandle::new(),
                    paints1,
                )
            });
            let draw = |cx: &mut gpui::TestAppContext| {
                AnyWindowHandle::from(window)
                    .update(cx, |_, w, cx| w.draw(cx).clear(cx))
                    .unwrap();
                drain_anim_tasks(cx);
            };
            window.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
            draw(&mut cx);
            assert!(window.update(&mut cx, |_, w, _| w.has_picture_row(id0)).unwrap());
            assert!(window.update(&mut cx, |_, w, _| w.has_picture_row(id1)).unwrap());

            window
                .update(&mut cx, |rows, w, cx| {
                    w.record_picture_rows_for_test(true);
                    rows.2.scroll_to_item(1, gpui::ScrollStrategy::Top);
                    cx.notify();
                })
                .unwrap();
            draw(&mut cx);
            store.update(&mut cx, |s, cx| {
                s.test_advance_frames_and_evict(&[k1], DECODED_BUDGET_BYTES, cx);
                assert!(s.test_is_unloaded(k0), "row 0 picture must be evicted {animated}");
                assert!(s.test_is_loaded(k1), "row 1 picture must stay {animated}");
            });
            cx.run_until_parked();
            assert!(!window.update(&mut cx, |_, w, _| w.has_picture_row(id0)).unwrap());
            assert!(
                window.update(&mut cx, |_, w, _| w.has_picture_row(id1)).unwrap(),
                "untouched row 1 must stay kept {animated}"
            );
            let r1_before = row1_paints.get();
            window
                .update(&mut cx, |rows, w, cx| {
                    w.record_picture_rows_for_test(true);
                    rows.2.scroll_to_item(0, gpui::ScrollStrategy::Top);
                    cx.notify();
                })
                .unwrap();
            draw(&mut cx);
            assert!(
                store.update(&mut cx, |s, _| !s.test_is_unloaded(k0)),
                "row 0 must re-enter lookup {animated}"
            );
            assert_eq!(
                row1_paints.get(),
                r1_before,
                "untouched row 1 must not repaint {animated}"
            );
        }
    }
}
