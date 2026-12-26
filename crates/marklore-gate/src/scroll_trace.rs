//! `MARKLORE_SCROLL_TRACE=1`: what each frame of a scrolled list cost, and
//! each row it rendered, written to `marklore-gate.scroll-trace.tsv` in the
//! data folder. Scrolling is replayed offline from it, to compare how far
//! ahead rows are best painted. It holds sizes and times, no text or paths.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::App;
use gpui::scroll_trace::{ListLayerUse, TracedFrame, TracedRow};

const FLUSH: Duration = Duration::from_secs(1);

/// What the lines hold, times in microseconds.
const HEADER: &str = "\
# F\tframe\twindow\trefresh (0: not known)\tstart\tdraw\tpresent\tstale_offset\tsweep_ns\tfreed\twidest\tdropped_requests\tcreated_total\treused_total\tviews_reused_total\tretained
# L\tframe\tlist\tnested\titems\tcontent_gen\tscroll_top\twidth\theight\tlayer\tvisible_start\tvisible_end\theld_start\theld_end\theld_rows\tkept_rows\tprepaint\tpaint
# R\tframe\tlist (0: measured outside its prepaint)\trow\theight\tplaced\thas_states\trender\tlayout\tprepaint\tpaint\tnodes_created\tnodes_reused";

/// Starts the trace, if asked for. The last second before quitting is lost.
pub(crate) fn start(cx: &mut App) {
    if !std::env::var_os("MARKLORE_SCROLL_TRACE").is_some_and(|v| v == "1") {
        return;
    }
    let path = crate::desktop::data_path("marklore-gate.scroll-trace.tsv");
    if let Err(err) = crate::open_log_file(&path, true) {
        crate::log(&format!("scroll trace: {err}"));
        return;
    }
    crate::write_log_to(&path, HEADER, false);
    gpui::scroll_trace::set_enabled(true);
    let origin = Instant::now();
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        let mut first = 0;
        loop {
            cx.background_executor().timer(FLUSH).await;
            let frames = gpui::scroll_trace::take();
            if frames.is_empty() {
                continue;
            }
            let (path, count) = (path.clone(), frames.len());
            cx.background_executor()
                .spawn(async move { crate::write_log_to(&path, lines(&frames, first, origin).trim_end(), false) })
                .await;
            first += count;
        }
    })
    .detach();
}

/// The lines of `frames`, the first of them numbered `first`.
fn lines(frames: &[TracedFrame], first: usize, origin: Instant) -> String {
    let mut out = String::new();
    for (n, frame) in (first..).zip(frames) {
        let start = us(frame.start.saturating_duration_since(origin));
        let (window, refresh) = (frame.window.as_u64(), us(frame.refresh.unwrap_or_default()));
        let _ = write!(out, "F\t{n}\t{window}\t{refresh}\t{start}\t{}\t{}", us(frame.draw), us(frame.present));
        for count in frame.probe {
            let _ = write!(out, "\t{count}");
        }
        out.push('\n');
        for row in &frame.measured {
            row_line(&mut out, n, 0, row);
        }
        for list in &frame.lists {
            let layer = match list.layer {
                ListLayerUse::None => "none",
                ListLayerUse::Repainted => "repainted",
                ListLayerUse::Renewed => "renewed",
                ListLayerUse::Extended => "extended",
            };
            let _ = writeln!(
                out,
                "L\t{n}\t{}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{:.2}\t{layer}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                list.id,
                u8::from(list.nested),
                list.items,
                list.content_gen,
                f32::from(list.scroll_top),
                f32::from(list.viewport.width),
                f32::from(list.viewport.height),
                list.visible.start,
                list.visible.end,
                list.held.start,
                list.held.end,
                list.held_rows,
                list.kept_rows,
                us(list.prepaint),
                us(list.paint),
            );
            for row in &list.rows {
                row_line(&mut out, n, list.id, row);
            }
        }
    }
    out
}

fn row_line(out: &mut String, frame: usize, list: usize, row: &TracedRow) {
    let _ = writeln!(
        out,
        "R\t{frame}\t{list}\t{}\t{:.2}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        row.index,
        f32::from(row.height),
        u8::from(row.placed),
        u8::from(row.has_states),
        us(row.render),
        us(row.layout),
        us(row.prepaint),
        us(row.paint),
        row.nodes_created,
        row.nodes_reused,
    );
}

/// Microseconds, to a tenth: a warm row takes a few.
fn us(time: Duration) -> String {
    format!("{:.1}", time.as_secs_f64() * 1e6)
}

#[cfg(all(test, feature = "shot"))]
mod tests {
    use super::{ListLayerUse, TracedFrame};
    use gpui::{
        Context, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Render, ScrollDelta,
        ScrollEvent, Styled, VisualTestContext, Window, div, list, point, px, size,
    };
    use std::time::Duration;

    const ROW: f32 = 40.0;
    /// A row with an element state, which its list drops with it.
    const STATEFUL: usize = 33;

    struct Host(ListState);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let rows = list(self.0.clone(), |ix, _, _| {
                let row = div().h(px(ROW)).child(format!("row {ix}"));
                if ix == STATEFUL { row.id("stateful").into_any_element() } else { row.into_any_element() }
            });
            div().size_full().child(rows.size_full())
        }
    }

    /// Turns the trace off however the test ends.
    struct Traced;

    impl Traced {
        fn start() -> Self {
            gpui::scroll_trace::set_enabled(true);
            Self
        }
    }

    impl Drop for Traced {
        fn drop(&mut self) {
            gpui::scroll_trace::set_enabled(false);
        }
    }

    fn wheel_one_row(vcx: &mut VisualTestContext) {
        vcx.simulate_event(ScrollEvent {
            position: point(px(20.0), px(20.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-ROW))),
            ..Default::default()
        });
        vcx.run_until_parked();
    }

    fn assert_times_add_up(frames: &[TracedFrame]) {
        for frame in frames {
            let lists: Duration = frame.lists.iter().map(|list| list.prepaint + list.paint).sum();
            assert!(lists <= frame.draw, "lists {lists:?} of {:?}", frame.draw);
            for list in &frame.lists {
                let prepaint: Duration = list.rows.iter().map(|row| row.render + row.layout + row.prepaint).sum();
                let paint: Duration = list.rows.iter().map(|row| row.paint).sum();
                assert!(prepaint <= list.prepaint, "rows {prepaint:?} of {:?}", list.prepaint);
                assert!(paint <= list.paint, "rows {paint:?} of {:?}", list.paint);
            }
        }
    }

    #[test]
    fn a_scrolled_list_reports_its_layer_and_only_the_rows_it_rendered() {
        let mut cx = gpui::TestAppContext::single();
        let state = ListState::new(100, ListAlignment::Top, px(0.0)).measure_all();
        let (host, vcx) = cx.add_window_view(|_, _| Host(state.clone()));
        vcx.simulate_resize(size(px(300.0), px(400.0)));
        state.scroll_by(px(30.0 * ROW));
        // The width changed: every row is measured again before the trace.
        for _ in 0..3 {
            host.update(vcx, |_, cx| cx.notify());
            vcx.run_until_parked();
        }

        let origin = std::time::Instant::now();
        let traced = Traced::start();
        for _ in 0..4 {
            wheel_one_row(vcx);
        }
        let frames = gpui::scroll_trace::take();
        drop(traced);
        assert_times_add_up(&frames);

        let lists: Vec<_> = frames.iter().flat_map(|frame| &frame.lists).collect();
        let last = lists.last().expect("the list is traced");
        assert_eq!((last.items, last.scroll_top, last.visible.clone()), (100, px(34.0 * ROW), 34..44));
        assert_eq!((last.viewport, last.nested), (size(px(300.0), px(400.0)), false));

        let mut layers: Vec<_> = lists.iter().map(|list| list.layer).collect();
        layers.dedup();
        assert_eq!(layers, [ListLayerUse::None, ListLayerUse::Repainted, ListLayerUse::Extended]);
        for list in &lists {
            let placed = |ix: usize| list.rows.iter().any(|row| row.index == ix && row.placed);
            match list.layer {
                ListLayerUse::None => {
                    assert_eq!((list.held_rows, list.kept_rows), (0, 0));
                    assert!(list.visible.clone().all(placed), "{list:?}");
                }
                ListLayerUse::Extended => {
                    assert!(list.kept_rows > 0 && list.kept_rows <= list.held_rows, "{list:?}");
                    assert!(list.held_rows <= list.held.len(), "{list:?}");
                    let middle = list.visible.start + 5;
                    assert!(!placed(middle), "row {middle} was kept: {list:?}");
                }
                _ => {
                    assert_eq!(list.kept_rows, 0);
                    assert!(list.held_rows >= list.visible.len(), "{list:?}");
                    assert!(list.visible.clone().all(placed), "{list:?}");
                }
            }
            for row in list.rows.iter().filter(|row| row.placed) {
                assert_eq!((row.height, row.has_states), (px(ROW), row.index == STATEFUL), "{row:?}");
                assert!(row.nodes_created + row.nodes_reused > 0, "{row:?}");
            }
        }
        // The first frame lays out rows shown right before: they are warm.
        let warm = lists[0].rows.iter().find(|row| row.index == 35).expect("row 35 is shown");
        assert_eq!(warm.nodes_created, 0, "{warm:?}");

        let lines = super::lines(&frames, 7, origin);
        assert!(lines.starts_with("F\t7\t"), "{lines}");
        for line in lines.lines() {
            let header = super::HEADER.lines().find(|header| header[2..].starts_with(&line[..1])).unwrap();
            assert_eq!(line.split('\t').count(), header.split('\t').count(), "{line}");
        }

        wheel_one_row(vcx);
        assert!(gpui::scroll_trace::take().is_empty(), "nothing is kept while off");
    }
}
