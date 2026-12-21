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
# F\tframe\tstart\tdraw\tpresent
# L\tframe\tlist\titems\tcontent_gen\tscroll_top\tviewport\tlayer\tvisible_start\tvisible_end\theld_start\theld_end\tprepaint\tpaint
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
        let _ = writeln!(out, "F\t{n}\t{start}\t{}\t{}", us(frame.draw), us(frame.present));
        for row in &frame.measured {
            row_line(&mut out, n, 0, row);
        }
        for list in &frame.lists {
            let layer = match list.layer {
                ListLayerUse::None => "none",
                ListLayerUse::Repainted => "repainted",
                ListLayerUse::Extended => "extended",
            };
            let _ = writeln!(
                out,
                "L\t{n}\t{}\t{}\t{}\t{:.2}\t{:.2}\t{layer}\t{}\t{}\t{}\t{}\t{}\t{}",
                list.id,
                list.items,
                list.content_gen,
                f32::from(list.scroll_top),
                f32::from(list.viewport),
                list.visible.start,
                list.visible.end,
                list.held.start,
                list.held.end,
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
    use gpui::{Context, IntoElement, ListAlignment, ListState, ParentElement, Render, Styled, Window, div, list, px, size};

    struct Host(ListState);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let rows = list(self.0.clone(), |ix, _, _| div().h(px(40.0)).child(format!("row {ix}")).into_any_element());
            div().size_full().child(rows.size_full())
        }
    }

    #[test]
    fn a_scrolled_list_reports_its_frames_and_the_rows_it_rendered() {
        let mut cx = gpui::TestAppContext::single();
        let state = ListState::new(100, ListAlignment::Top, px(0.0)).measure_all();
        let (host, vcx) = cx.add_window_view(|_, _| Host(state.clone()));
        vcx.simulate_resize(size(px(300.0), px(400.0)));
        vcx.run_until_parked();

        let origin = std::time::Instant::now();
        gpui::scroll_trace::set_enabled(true);
        state.scroll_by(px(1200.0));
        host.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        let frames = gpui::scroll_trace::take();
        gpui::scroll_trace::set_enabled(false);

        let list = frames.iter().flat_map(|frame| &frame.lists).next().expect("the list is traced");
        assert_eq!((list.items, list.scroll_top, list.viewport), (100, px(1200.0), px(400.0)));
        assert_eq!(list.visible, 30..40);
        assert!(list.held.start <= 30 && list.held.end >= 40, "{:?}", list.held);
        for ix in 30..40 {
            let row = list.rows.iter().find(|row| row.index == ix && row.placed);
            let row = row.unwrap_or_else(|| panic!("row {ix} is traced: {list:?}"));
            assert_eq!(row.height, px(40.0));
            assert!(row.nodes_created + row.nodes_reused > 0, "{row:?}");
        }
        let rows: std::time::Duration = list.rows.iter().map(|row| row.render + row.layout + row.prepaint).sum();
        assert!(rows <= list.prepaint, "rows {rows:?} of {:?}", list.prepaint);
        assert!(frames.iter().all(|frame| frame.lists.iter().all(|list| list.prepaint + list.paint <= frame.draw)));

        let lines = super::lines(&frames, 7, origin);
        assert!(lines.starts_with("F\t7\t"), "{lines}");
        for line in lines.lines() {
            let kind = &line[..1];
            let header = super::HEADER.lines().find(|header| header[2..].starts_with(kind)).unwrap();
            assert_eq!(line.split('\t').count(), header.split('\t').count(), "{line}");
        }

        host.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(gpui::scroll_trace::take().is_empty(), "nothing is kept while off");
    }
}
