//! Link hover before the preview card (`DESIGN.md`, link hover).
//!
//! A previewable link under the pointer gets a 12 % accent tint (fading in
//! over `FAST`) and a 2 px underline that fills with accent from left to
//! right over the last part of the dwell; while its card is open the link
//! keeps the tint and a solid 2 px underline as the card's source. All of it
//! is painted over the laid-out text by one small cached view above the note
//! list: hovering never lays the note out again, and an animation frame
//! repaints only that view.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, BorderStyle, Context, ContentMask, Corners, Edges, Entity, EntityId, IntoElement,
    ListOffset, ParentElement as _, Pixels, Render, RenderOnce, StyleRefinement, Styled as _, Window,
    canvas, div, fill, point, px, quad, size,
};
use marklore_core::edit::TextPath;

use super::{BlockLayout, Draw};
use crate::editor::Editor;
use crate::shell_style::motion as m;

/// A link in the note: its text block and byte range there.
pub(crate) type HoverKey = (TextPath, Range<usize>);

impl BlockLayout {
    /// Where `range`'s underline runs on each line it covers, relative to
    /// the block: `(left, right, top)` of the text's own underline.
    pub(crate) fn link_underline_spans(&self, range: Range<usize>) -> Vec<(Pixels, Pixels, Pixels)> {
        let mut out = Vec::new();
        for (k, l) in self.lines.iter().enumerate() {
            let (a, b) = (range.start.max(l.range.start), range.end.min(l.range.end));
            if a >= b {
                continue;
            }
            let (x0, x1) = (self.x_in_line(k, a), self.x_in_line(k, b));
            let y = l
                .pieces
                .iter()
                .filter(|p| p.range.start < b && p.range.end > a)
                .find_map(|p| match &p.draw {
                    Draw::Text(s) => Some(
                        l.baseline - s.ascent
                            + p.y_offset
                            + gpui::underline_y_offset(s.ascent + s.descent, s.ascent, s.descent),
                    ),
                    _ => None,
                })
                .unwrap_or(l.bottom - px(m::LINK_HOVER_UNDERLINE_PX));
            if x1 > x0 {
                out.push((x0, x1, y));
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Dwell {
    /// The share of the underline filled at `start`.
    from: f32,
    start: Instant,
    end: Instant,
}

impl Dwell {
    fn at(&self, now: Instant) -> f32 {
        if now <= self.start {
            return self.from;
        }
        let span = self.end.saturating_duration_since(self.start).as_secs_f32();
        if span <= 0.0 {
            return 1.0;
        }
        let t = now.duration_since(self.start).as_secs_f32() / span;
        (self.from + (1.0 - self.from) * t).min(1.0)
    }
}

#[derive(Clone, Debug)]
struct Mark {
    key: HoverKey,
    href: String,
    /// The editor whose link opened the card (the source mark only).
    owner: Option<EntityId>,
    /// When the tint started to fade in.
    since: Instant,
    dwell: Option<Dwell>,
}

#[derive(Clone, Debug)]
struct Fading {
    key: HoverKey,
    from: f32,
    at: Instant,
}

/// What one link shows in a frame: tint strength (0–1 of the 12 % tint) and,
/// while hovered or the card's source, the filled share of its 2 px underline.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MarkPaint {
    pub key: HoverKey,
    pub tint: f32,
    pub underline: Option<f32>,
}

/// The link hover marks of one editor.
#[derive(Default)]
pub(crate) struct LinkHover {
    /// The link under the pointer (or keyboard focus) before its card opens.
    hover: Option<Mark>,
    /// The link whose card is open.
    source: Option<Mark>,
    fading: Vec<Fading>,
    /// The note list's scroll when the note was last painted, for the marks
    /// to follow a scroll that only moved the painted rows.
    painted_scroll: Cell<Option<(ListOffset, u64)>>,
    view: Cell<Option<EntityId>>,
}

fn ramp(since: Instant, now: Instant) -> f32 {
    (now.saturating_duration_since(since).as_secs_f32() / m::LINK_HOVER_TINT.as_secs_f32()).min(1.0)
}

impl LinkHover {
    fn fade(&mut self, mark: Mark, now: Instant) {
        let from = ramp(mark.since, now);
        self.fading.retain(|f| f.key != mark.key);
        if from > 0.0 {
            self.fading.push(Fading { key: mark.key, from, at: now });
        }
    }

    fn start(&mut self, key: HoverKey, href: &str, now: Instant) -> Mark {
        // A link still fading out fades back in from where it is.
        let since = match self.fading.iter().position(|f| f.key == key) {
            Some(i) => {
                let f = self.fading.remove(i);
                let shown = f.from * (1.0 - ramp(f.at, now));
                now.checked_sub(m::LINK_HOVER_TINT.mul_f32(shown)).unwrap_or(now)
            }
            None => now,
        };
        Mark { key, href: href.to_string(), owner: None, since, dwell: None }
    }

    /// The pointer (or keyboard focus) came onto a previewable link.
    pub(crate) fn enter(&mut self, key: HoverKey, href: &str, now: Instant) -> bool {
        if self.source.as_ref().is_some_and(|s| s.key == key) || self.hover.as_ref().is_some_and(|h| h.key == key) {
            return false;
        }
        if let Some(old) = self.hover.take() {
            self.fade(old, now);
        }
        self.hover = Some(self.start(key, href, now));
        true
    }

    /// The card opens after `delay`: the underline fills over the last
    /// `LINK_HOVER_PROGRESS` of it (over all of a shorter one).
    pub(crate) fn dwell(&mut self, key: &HoverKey, now: Instant, delay: Duration) {
        if let Some(h) = self.hover.as_mut().filter(|h| h.key == *key) {
            let end = now + delay;
            h.dwell = Some(Dwell { from: 0.0, start: end - delay.min(m::LINK_HOVER_PROGRESS), end });
        }
    }

    /// The filled share of the hovered link's underline and the dwell left.
    pub(crate) fn dwell_left(&self, now: Instant) -> Option<(f32, Duration)> {
        let d = self.hover.as_ref()?.dwell.as_ref()?;
        Some((d.at(now), d.end.saturating_duration_since(now)))
    }

    /// A shortened dwell (Ctrl went down) goes on filling from `from`.
    pub(crate) fn resume(&mut self, from: f32, now: Instant) {
        if let Some(d) = self.hover.as_mut().and_then(|h| h.dwell.as_mut()) {
            d.from = from;
            d.start = now;
        }
    }

    /// The card opened for `key`, a link of the editor `owner`: it is the
    /// source until the card closes or another editor's link takes it.
    pub(crate) fn opened(&mut self, owner: EntityId, key: HoverKey, href: &str, now: Instant) -> bool {
        if self.source.as_ref().is_some_and(|s| s.key == key && s.owner == Some(owner)) {
            return false;
        }
        if let Some(old) = self.source.take() {
            self.fade(old, now);
        }
        let mut mark = match self.hover.take() {
            Some(h) if h.key == key => h,
            other => {
                if let Some(o) = other {
                    self.fade(o, now);
                }
                self.start(key, href, now)
            }
        };
        mark.dwell = None;
        mark.href = href.to_string();
        mark.owner = Some(owner);
        self.source = Some(mark);
        true
    }

    /// The pointer left the hovered link before its card opened.
    pub(crate) fn left(&mut self, now: Instant) -> bool {
        let Some(h) = self.hover.take() else { return false };
        self.fade(h, now);
        true
    }

    /// The open card now shows `open` (the editor whose link opened it, and
    /// the href; `None`: no body-link card): a source it no longer shows
    /// fades out, also when another editor opened a card for the same href.
    pub(crate) fn sync_card(&mut self, open: Option<(EntityId, &str)>, now: Instant) -> bool {
        if self.source.as_ref().is_none_or(|s| s.owner.zip(Some(s.href.as_str())) == open) {
            return false;
        }
        if let Some(s) = self.source.take() {
            self.fade(s, now);
        }
        true
    }

    pub(crate) fn clear(&mut self, now: Instant) -> bool {
        let left = self.left(now);
        let closed = self.sync_card(None, now);
        left || closed
    }

    /// The marks to paint at `now`; with reduced motion only final states.
    pub(crate) fn frame(&mut self, now: Instant, reduce: bool) -> Vec<MarkPaint> {
        self.fading.retain(|f| !reduce && ramp(f.at, now) < 1.0);
        let mut out: Vec<MarkPaint> = self
            .fading
            .iter()
            .map(|f| MarkPaint { key: f.key.clone(), tint: f.from * (1.0 - ramp(f.at, now)), underline: None })
            .collect();
        for (mark, open) in [(&self.source, true), (&self.hover, false)] {
            let Some(mk) = mark else { continue };
            let tint = if reduce { 1.0 } else { ramp(mk.since, now) };
            let filled = match (open, reduce) {
                (true, _) => 1.0,
                // Reduced motion: the 2 px underline without its fill progress.
                (false, true) => 0.0,
                (false, false) => mk.dwell.as_ref().map_or(0.0, |d| d.at(now)),
            };
            out.push(MarkPaint { key: mk.key.clone(), tint, underline: Some(filled) });
        }
        out
    }

    /// Whether a later frame would look different.
    pub(crate) fn animating(&self, now: Instant, reduce: bool) -> bool {
        if reduce {
            return false;
        }
        !self.fading.is_empty()
            || [&self.source, &self.hover].into_iter().flatten().any(|mk| ramp(mk.since, now) < 1.0)
            || self.dwell_left(now).is_some_and(|(filled, _)| filled < 1.0)
    }

    /// Repaints the marks' view; `false` when it was never drawn.
    pub(crate) fn wake(&self, cx: &mut App) -> bool {
        let Some(view) = self.view.get() else { return false };
        cx.notify(view);
        true
    }
}

fn paint_marks(editor: &Entity<Editor>, hover: &Rc<RefCell<LinkHover>>, window: &mut Window, cx: &mut App) {
    let now = Instant::now();
    let reduce = !crate::motion::enabled(cx);
    let marks = hover.borrow_mut().frame(now, reduce);
    if marks.is_empty() {
        return;
    }
    let ed = editor.read(cx);
    let shift = hover
        .borrow()
        .painted_scroll
        .get()
        .and_then(|(top, sgen)| ed.list.scroll_delta_from(top, sgen).0)
        .unwrap_or(px(0.0));
    let p = crate::theme::palette();
    let base = crate::motion::mix_color(p.reading_paper, p.accent, m::LINK_HOVER_UNDERLINE_BASE_MIX);
    let (pad, thick) = (px(m::LINK_HOVER_TINT_PAD_PX), px(m::LINK_HOVER_UNDERLINE_PX));
    window.with_content_mask(Some(ContentMask { bounds: ed.list.viewport_bounds() }), |window| {
        for mk in &marks {
            let Some((b, lay)) = ed.painted.get(&mk.key.0) else { continue };
            let range = mk.key.1.start.min(lay.len())..mk.key.1.end.min(lay.len());
            if range.is_empty() {
                continue;
            }
            let origin = point(b.origin.x, b.origin.y - shift);
            if mk.tint > 0.0 {
                for r in lay.rects(range.clone()) {
                    window.paint_quad(quad(
                        Bounds {
                            origin: origin + point(r.origin.x - pad, r.origin.y),
                            size: size(r.size.width + pad * 2.0, r.size.height),
                        },
                        Corners::all(px(crate::shell_style::radius::SM)),
                        p.accent.opacity(m::LINK_HOVER_TINT_ALPHA * mk.tint),
                        Edges::default(),
                        gpui::transparent_black(),
                        BorderStyle::Solid,
                    ));
                }
            }
            let Some(filled) = mk.underline else { continue };
            let spans = lay.link_underline_spans(range);
            let mut solid = spans.iter().map(|(a, b, _)| f32::from(*b - *a)).sum::<f32>() * filled;
            for (x0, x1, y) in spans {
                let at = origin + point(x0, y);
                window.paint_quad(fill(Bounds { origin: at, size: size(x1 - x0, thick) }, base));
                let w = solid.min(f32::from(x1 - x0));
                if w > 0.0 {
                    window.paint_quad(fill(Bounds { origin: at, size: size(px(w), thick) }, p.accent));
                }
                solid -= w.max(0.0);
            }
        }
    });
    if hover.borrow().animating(now, reduce) {
        window.request_animation_frame();
    }
}

#[derive(Clone)]
struct MarksProps {
    editor: Entity<Editor>,
    hover: Rc<RefCell<LinkHover>>,
    theme: crate::theme::Theme,
}

impl PartialEq for MarksProps {
    fn eq(&self, other: &Self) -> bool {
        self.editor.entity_id() == other.editor.entity_id()
            && Rc::ptr_eq(&self.hover, &other.hover)
            && self.theme == other.theme
    }
}

struct LinkHoverView {
    props: Rc<RefCell<MarksProps>>,
}

impl Render for LinkHoverView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let MarksProps { editor, hover, .. } = self.props.borrow().clone();
        hover.borrow().view.set(Some(cx.entity_id()));
        canvas(|_, _, _| {}, move |_, _, window, cx| paint_marks(&editor, &hover, window, cx)).size_full()
    }
}

#[derive(IntoElement)]
struct LinkHoverElement {
    props: MarksProps,
    list: gpui::ListState,
}

impl RenderOnce for LinkHoverElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = self.props.editor.entity_id().as_u64() as usize;
        let hover = self.props.hover.clone();
        let list = self.list;
        div()
            .absolute()
            .inset_0()
            // Painted with the note: the scroll the painted rows are at.
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, _| {
                        let (_, top, sgen) = list.scroll_delta_from_untracked(ListOffset::default(), 0);
                        hover.borrow().painted_scroll.set(Some((top, sgen)));
                    },
                )
                .size_0(),
            )
            .child(
                crate::motion::keyed_view(
                    ("link-hover-marks", key).into(),
                    window,
                    cx,
                    |props| LinkHoverView { props },
                    self.props,
                )
                .cached(StyleRefinement::default().absolute().inset_0()),
            )
    }
}

/// The link hover marks above `ed`'s note list.
pub(crate) fn overlay(ed: &Editor, this: &Entity<Editor>) -> gpui::AnyElement {
    LinkHoverElement {
        props: MarksProps {
            editor: this.clone(),
            hover: ed.prose_peek.mark.clone(),
            theme: crate::theme::current(),
        },
        list: ed.list.clone(),
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(at: usize) -> HoverKey {
        (TextPath::top(0), at..at + 4)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The editor these marks belong to.
    fn ed() -> EntityId {
        EntityId::from(1u64)
    }

    fn one(h: &mut LinkHover, now: Instant) -> MarkPaint {
        let marks = h.frame(now, false);
        assert_eq!(marks.len(), 1, "{marks:?}");
        marks[0].clone()
    }

    #[test]
    fn enter_fades_the_tint_in_over_fast() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        assert!(h.enter(key(0), "a.md", t0));
        assert!(!h.enter(key(0), "a.md", t0 + ms(30)), "the same link again changes nothing");
        assert_eq!(one(&mut h, t0).tint, 0.0);
        assert!((one(&mut h, t0 + ms(50)).tint - 0.5).abs() < 0.01);
        let m = one(&mut h, t0 + ms(100));
        assert_eq!((m.tint, m.underline), (1.0, Some(0.0)), "2 px underline, nothing filled yet");
    }

    #[test]
    fn dwell_fills_the_underline_over_its_last_450_ms() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, ms(m::LINK_PREVIEW_REST_MS));
        assert_eq!(one(&mut h, t0 + ms(250)).underline, Some(0.0));
        let half = one(&mut h, t0 + ms(475)).underline.unwrap();
        assert!((half - 0.5).abs() < 0.01, "{half}");
        assert_eq!(one(&mut h, t0 + ms(700)).underline, Some(1.0));
        assert!(h.animating(t0 + ms(200), false), "waiting for the fill to start");
        assert!(!h.animating(t0 + ms(700), false));
    }

    #[test]
    fn ctrl_dwell_fills_from_the_start_and_shortening_keeps_the_fill() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, m::LINK_PREVIEW_CTRL);
        let quarter = one(&mut h, t0 + ms(62)).underline.unwrap();
        assert!((quarter - 0.25).abs() < 0.02, "Ctrl: 0–250 ms, {quarter}");

        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, ms(m::LINK_PREVIEW_REST_MS));
        let now = t0 + ms(475);
        let (from, left) = h.dwell_left(now).unwrap();
        assert!((from - 0.5).abs() < 0.01 && left == ms(225));
        // Ctrl down: the card opens after min(left, 250 ms), the fill goes on.
        h.dwell(&key(0), now, left.min(m::LINK_PREVIEW_CTRL));
        h.resume(from, now);
        assert!((one(&mut h, now).underline.unwrap() - 0.5).abs() < 0.01);
        assert_eq!(one(&mut h, now + ms(225)).underline, Some(1.0));
    }

    #[test]
    fn open_card_keeps_the_source_marked_until_it_closes() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, ms(700));
        assert!(h.opened(ed(), key(0), "a.md", t0 + ms(700)));
        // The pointer goes to the card: the source stays.
        assert!(!h.left(t0 + ms(800)));
        let m = one(&mut h, t0 + ms(900));
        assert_eq!((m.tint, m.underline), (1.0, Some(1.0)));
        assert!(!h.sync_card(Some((ed(), "a.md")), t0 + ms(900)));
        // The card closes: the tint fades out over 100 ms, the underline is back to 1 px at once.
        assert!(h.sync_card(None, t0 + ms(1000)));
        let m = one(&mut h, t0 + ms(1050));
        assert!((m.tint - 0.5).abs() < 0.01 && m.underline.is_none());
        assert!(h.frame(t0 + ms(1100), false).is_empty());
    }

    #[test]
    fn the_other_split_opening_the_same_href_takes_the_source_mark() {
        let t0 = Instant::now();
        let other = EntityId::from(2u64);
        // Two splits of one note: each editor keeps its own marks.
        let (mut a, mut b) = (LinkHover::default(), LinkHover::default());
        assert!(a.opened(ed(), key(0), "a.md", t0));
        assert!(b.opened(other, key(0), "a.md", t0 + ms(500)));
        // The card now belongs to `other`: the first split's source fades out.
        let card = Some((other, "a.md"));
        assert!(a.sync_card(card, t0 + ms(500)));
        assert!(!b.sync_card(card, t0 + ms(500)));
        assert!(a.frame(t0 + ms(600), false).is_empty());
        assert_eq!(one(&mut b, t0 + ms(600)).underline, Some(1.0));
        // A card opened by no editor's body link keeps nothing.
        assert!(b.sync_card(None, t0 + ms(700)));
    }

    #[test]
    fn leaving_before_the_card_fades_out_and_switching_cross_fades() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, ms(700));
        h.enter(key(10), "b.md", t0 + ms(200));
        let marks = h.frame(t0 + ms(250), false);
        assert_eq!(marks.len(), 2);
        assert_eq!((marks[0].key.clone(), marks[0].underline), (key(0), None));
        assert!((marks[0].tint - 0.5).abs() < 0.01 && (marks[1].tint - 0.5).abs() < 0.01);
        assert!(h.left(t0 + ms(300)));
        assert!(h.frame(t0 + ms(400), false).is_empty());
        // Back onto a link still fading: it fades in from where it was.
        h.enter(key(0), "a.md", t0 + ms(500));
        h.left(t0 + ms(600));
        h.enter(key(0), "a.md", t0 + ms(650));
        assert!((one(&mut h, t0 + ms(650)).tint - 0.5).abs() < 0.01);
    }

    #[test]
    fn a_brushed_link_does_not_take_the_open_cards_mark() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.opened(ed(), key(0), "a.md", t0);
        h.enter(key(10), "b.md", t0 + ms(200));
        assert_eq!(h.frame(t0 + ms(400), false).len(), 2);
        // The card switches to the brushed link: the old source fades.
        h.opened(ed(), key(10), "b.md", t0 + ms(900));
        let marks = h.frame(t0 + ms(950), false);
        assert_eq!(marks[0].key, key(0));
        assert_eq!((marks[1].key.clone(), marks[1].underline), (key(10), Some(1.0)));
    }

    #[test]
    fn reduced_motion_shows_final_states_only() {
        let t0 = Instant::now();
        let mut h = LinkHover::default();
        h.enter(key(0), "a.md", t0);
        h.dwell(&key(0), t0, ms(700));
        let m = h.frame(t0 + ms(600), true).pop().unwrap();
        assert_eq!((m.tint, m.underline), (1.0, Some(0.0)), "tint at once, no fill progress");
        assert!(!h.animating(t0, true));
        h.opened(ed(), key(0), "a.md", t0 + ms(700));
        let m = h.frame(t0 + ms(700), true).pop().unwrap();
        assert_eq!((m.tint, m.underline), (1.0, Some(1.0)), "the open card's source");
        h.sync_card(None, t0 + ms(800));
        assert!(h.frame(t0 + ms(800), true).is_empty(), "no fade-out");
        h.enter(key(0), "a.md", t0);
        h.left(t0);
        assert!(h.frame(t0, true).is_empty(), "no fade-out");
    }
}
