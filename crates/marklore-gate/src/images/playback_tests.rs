//! Drive the actual scheduling, completion and upload entries. Only the
//! worker queue and the atlas are replaced, so completion and take can be
//! separated without sleeping or running a window event loop.
use super::*;

fn bitmap((w, h): Dimensions) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(w, h))]))
}

fn stream(budget: &Arc<AnimBudget>, count: usize, dims: Dimensions)
    -> (Arc<GifAnimStream>, mpsc::Receiver<Work>)
{
    let (tx, rx) = mpsc::channel();
    let gif = DecodedGif {
        decoder: Decoder::new(DecoderPool(Arc::new(tx))),
        frame0: bitmap(dims),
        raw_bytes: Arc::from([0u8; 1]),
        out_w: dims.0,
        out_h: dims.1,
        natural: dims,
        max_alloc: budget.budget() as u64,
        repeat: ImageRepeat::Infinite,
        timeline: ImageTimeline::new((0..count).map(|_| Duration::from_millis(20))),
        pending: PendingCharge::new(budget.clone(), 0, 0),
    };
    (gif.into_stream(budget.clone()), rx)
}

fn complete(source: &GifAnimStream, queue: &mpsc::Receiver<Work>, fail: bool) {
    loop {
        match queue.try_recv().expect("scheduled turn") {
            Work::Release(_) => continue,
            Work::Turn(_) => break,
            _ => panic!("unexpected work"),
        }
    }
    let (token, key) = source.begin_turn().expect("requested frame");
    let result = if fail { Outcome::ResizeFailed } else { Outcome::Ready(key, bitmap(key.size)) };
    source.finish_turn(token, key, result);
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
        let (count, full) = if pair { (8, (896, 512)) } else { (3, (400, 100)) };
        let first = stream(&budget, count, full);
        let second = pair.then(|| stream(&budget, count, full));
        let mut leases = HashMap::new();
        let mut shown = Vec::new();
        let mut dims = full;
        let mut last = [None; 2];
        let (a, b) = (WindowId::from(1), WindowId::from(2));
        for event in events.split_whitespace() {
            let (ms, action) = event.split_once(':').unwrap();
            let now = Duration::from_millis(ms.parse().unwrap());
            let is_b = action == "B";
            let w = if is_b { b } else { a };
            let (source, _) = if is_b { second.as_ref().unwrap_or(&first) } else { &first };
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
                        source.atlas_bytes_changed(a, 0);
                    }
                    let p = source.state.lock().unwrap();
                    assert_eq!((p.round_headroom, p.working_bytes), (0, 0), "{name} {event}");
                    assert!(p.request.is_none() && p.next.is_none());
                }
                "loseB" | "evictB0" => {
                    if action == "loseB" {
                        source.atlas_bytes_changed(b, 0);
                    } else {
                        source.frame_removed(b, 0);
                        source.atlas_bytes_changed(b, 2 * pixels(dims));
                    }
                    last[1] = None;
                }
                "done" | "fail" => {
                    let (s, queue) = if pair && ms == "21" { second.as_ref().unwrap() } else { &first };
                    complete(s, queue, action == "fail");
                }
                "A" | "B" => {
                    leases.entry(w).or_insert_with(|| {
                        let place = lease(dims);
                        source.display_size(w, &place);
                        place
                    });
                    let mut p = source.state.lock().unwrap();
                    let (frame, delay, _) = source.take_step(&mut p, w, now, false);
                    assert_eq!(source.delay(&p, now), delay);
                    let index = frame.frame_index;
                    let slot = &mut last[usize::from(is_b)];
                    if frame.image.is_some() || p.windows[&w].frames.contains(&index) {
                        let mut held = p.windows[&w].frames.clone();
                        held.insert(index);
                        let bytes = held.len() * pixels(p.current.key.size);
                        drop(p);
                        source.frame_uploaded(w, index, frame.version, bytes);
                        *slot = Some(index);
                    } else {
                        source.repair(&mut p, w, index);
                        drop(p);
                    }
                    shown.push(format!("{action}{}", slot.map_or_else(|| "-".into(), |i| i.to_string())));
                    let p = source.state.lock().unwrap();
                    if pair && is_b && now.is_zero() {
                        assert!(p.request.is_none() && p.play.deferred);
                        assert!(first.0.has_kept_frames());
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
        }
        assert_eq!(shown.join(" "), expected, "{name}");
    }
}
