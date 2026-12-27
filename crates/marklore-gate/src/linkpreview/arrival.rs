//! The mark of the place a link preview was opened for (`DESIGN.md` §9,
//! arrival mark): the words or the link found, the text of a heading, or the
//! whole of a block with no text of its own.
//!
//! The place is lit and its line comes in, a frame closing in on it or an
//! underline drawn below it (`Settings::preview_mark`); then the light goes
//! and the line stays until the card closes. A small view of its own above the
//! card paints it over the rows, which are laid out no other way for being
//! marked, and again where they are by then when the list only scrolls. A frame
//! of its motion draws neither the card nor its rows, and works out no place.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Context, Corners, Edges, Entity, EntityId, IntoElement,
    Pixels, Render, Styled as _, Task, WeakEntity, Window, canvas, deferred, fill, point, px, quad, size,
};

use crate::motion::{EASE_GEOMETRY, EASE_OUT, mix_number};
use crate::settings::PreviewMark;
use crate::shell_style::{motion as m, radius, space};
use crate::textblock::BlockLayout;

use super::interact::PaintedFlat;
use super::prep::PeekHit;
use super::{NotePeek, NotePeekCardView, PreviewLoaded};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    /// Until the place is there to be seen.
    Waiting,
    Playing(Instant),
    /// The line alone, until the card closes.
    Still,
}

/// How the mark comes in, once for each place a card goes to: a new one is made
/// for each, and what only changes the card (its size, a pin, the note read
/// again) leaves it.
pub(super) struct Arrival {
    not_before: Instant,
    pub(super) phase: Cell<Phase>,
    wake: RefCell<Option<Task<()>>>,
}

/// The mark at one moment, all of it 0–1: how far the line has come in, how
/// strong the ground is, and how far the line has thinned to what stays.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    closing: f32,
    ground: f32,
    rested: f32,
}

const AT_REST: Look = Look { closing: 1.0, ground: 0.0, rested: 1.0 };

/// When the mark has to be painted again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    Frame,
    After(Duration),
    Never,
}

impl Arrival {
    /// A card goes to a place. One that was not `open` fades in first.
    pub(super) fn at_place(open: bool) -> Rc<Self> {
        let now = Instant::now();
        Self::new(if open { now } else { now + m::LINK_PREVIEW_CARD_IN }, Phase::Waiting)
    }

    /// The place is only marked, not shown coming in.
    pub(super) fn settled() -> Rc<Self> {
        Self::new(Instant::now(), Phase::Still)
    }

    fn new(not_before: Instant, phase: Phase) -> Rc<Self> {
        Rc::new(Self { not_before, phase: Cell::new(phase), wake: RefCell::new(None) })
    }

    /// The mark at `now`, with its place in view (`here`) or not. A reader who
    /// `scrolled` before it came in finds it at rest, as with reduced motion.
    fn step(&self, now: Instant, here: bool, scrolled: bool, reduce: bool) -> (Option<Look>, Next) {
        if reduce || (scrolled && self.phase.get() == Phase::Waiting) {
            self.phase.set(Phase::Still);
        }
        let since = match self.phase.get() {
            Phase::Still => return (Some(AT_REST), Next::Never),
            Phase::Waiting if !here => return (None, Next::Never),
            Phase::Waiting if now < self.not_before => {
                return (None, Next::After(self.not_before.duration_since(now)));
            }
            Phase::Waiting => {
                self.phase.set(Phase::Playing(now));
                Duration::ZERO
            }
            Phase::Playing(at) => now.saturating_duration_since(at),
        };
        let ms = since.as_millis() as u64;
        if ms >= m::LOCATE_TOTAL_MS {
            self.phase.set(Phase::Still);
            return (Some(AT_REST), Next::Never);
        }
        let t = (since.as_secs_f32() / m::ARRIVAL_IN.as_secs_f32()).min(1.0);
        let lit = crate::editsplit::location_highlight_alpha(ms, false);
        let look = Look { closing: EASE_GEOMETRY(t), ground: EASE_OUT(t) * lit, rested: 1.0 - lit };
        let next = if t < 1.0 || ms >= m::LOCATE_HOLD_MS {
            Next::Frame
        } else {
            Next::After(Duration::from_millis(m::LOCATE_HOLD_MS) - since)
        };
        (Some(look), next)
    }

    fn wake_after(&self, delay: Duration, view: EntityId, cx: &App) {
        *self.wake.borrow_mut() = Some(cx.spawn(async move |cx| {
            cx.background_executor().timer(delay).await;
            cx.update(|cx| cx.notify(view));
        }));
    }
}

/// A place to mark, where it is in the window and what it shows within.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
    pub(super) at: Bounds<Pixels>,
    shown: Bounds<Pixels>,
    /// Words in a code box, on its dark ground.
    pub(super) code: bool,
    /// All of a block or of its text, marked as one.
    whole: bool,
}

/// What is marked, and what it was worked out for: the texts as painted
/// (`PaintedFlats::rev`), the block the card was opened for and the list.
pub(super) type Marked = ((u64, Option<Bounds<Pixels>>, Bounds<Pixels>), Rc<[Place]>);

/// What a test counts to see that a frame of the mark leaves it alone.
#[cfg(test)]
pub(super) mod worked {
    use std::cell::Cell;

    thread_local! {
        /// The rows of the card's list drawn.
        pub static ROWS: Cell<usize> = const { Cell::new(0) };
        /// The hits looked for and their places worked out.
        pub static HITS: Cell<usize> = const { Cell::new(0) };
    }
}

/// The place of text on lines at `lines`, `line` the height of one: the settled
/// frame keeps its distance from the text beside it, above and below too.
fn text_place(lines: Bounds<Pixels>, line: Pixels) -> Bounds<Pixels> {
    let inset = lines.size.height.min(line) * m::ARRIVAL_INSET_OF_LINE;
    Bounds {
        origin: point(lines.origin.x, lines.origin.y + inset),
        size: size(lines.size.width, lines.size.height - inset * 2.0),
    }
}

/// Whether a scroll of the card can bring `at` in sight: not where the box that
/// clips it ends before it, `block` (a code box folded over it) or `shown` (a
/// table or code box scrolled sideways).
fn in_reach(at: &Bounds<Pixels>, shown: &Bounds<Pixels>, block: &Bounds<Pixels>) -> bool {
    let beside = at.left() < shown.right() && at.right() > shown.left();
    beside && at.top() < block.bottom() && at.bottom() > block.top()
}

/// The first line of `hit` where `flats` has it, and what it shows within.
fn first_line(hit: &PeekHit, flats: &[PaintedFlat]) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    let (_, bounds, lay, shown) = flats.iter().rev().find(|(path, ..)| *path == hit.path)?;
    let line = lay.rects(hit.range.clone()).into_iter().next()?;
    Some((text_place(line, lay.line_height_px) + bounds.origin, *shown))
}

/// The bytes of the lines of `lay`, laid out from `top` down, that are in `near`.
fn bytes_near(lay: &BlockLayout, top: Pixels, near: &Bounds<Pixels>) -> Range<usize> {
    let from = lay.lines.partition_point(|l| top + l.bottom < near.top());
    let to = lay.lines.partition_point(|l| top + l.top <= near.bottom());
    match lay.lines.get(from..to) {
        Some([first, .., last]) => first.range.start..last.range.end,
        Some([line]) => line.range.clone(),
        _ => 0..0,
    }
}

impl PreviewLoaded {
    /// What the card, showing `view`, has at its top for the block at `block`:
    /// the block, or the hit it was opened for where that would be out of sight
    /// then (far down in a long table or paragraph).
    pub(super) fn place_top(&self, block: Bounds<Pixels>, view: Bounds<Pixels>) -> Pixels {
        let flats = self.painted_flats.borrow();
        self.hit
            .as_ref()
            .and_then(|hit| first_line(hit, &flats.laid))
            .filter(|(at, shown)| in_reach(at, shown, &block))
            .filter(|(at, _)| at.bottom() - block.top() > view.size.height - px(space::S4))
            .map_or(block.top(), |(at, _)| at.top())
    }

    /// What to mark of the rows painted, and in sight: each line of the words or
    /// the link found, or the outline of a heading's or a paragraph's text; and
    /// the whole block with no such text laid out (a picture, a formula, a
    /// diagram, code, a list), or with the hit the card was opened for behind
    /// the edge of its box. Worked out again when what it depends on changes.
    pub(super) fn places_to_mark(&self) -> Rc<[Place]> {
        let (block, view) = (self.target_bounds.get(), self.list.viewport_bounds());
        let now = (self.painted_flats.borrow().rev, block, view);
        let mut marked = self.marked.borrow_mut();
        if let Some((of, places)) = marked.as_ref()
            && *of == now
        {
            return Rc::clone(places);
        }
        let places: Rc<[Place]> = self.places_in(block, view).into();
        *marked = Some((now, Rc::clone(&places)));
        places
    }

    fn places_in(&self, block: Option<Bounds<Pixels>>, view: Bounds<Pixels>) -> Vec<Place> {
        #[cfg(test)]
        worked::HITS.with(|n| n.set(n.get() + 1));
        let flats = self.painted_flats.borrow();
        // The frame comes in from outside its place.
        let outside = px(m::ARRIVAL_FROM_PX);
        let hidden = self
            .hit
            .as_ref()
            .and_then(|hit| first_line(hit, &flats.rows))
            .is_some_and(|(at, shown)| block.is_some_and(|block| !in_reach(&at, &shown, &block)));
        let whole = self.hit_highlight.is_none();
        let mut out = Vec::new();
        let mut in_text = false;
        for (path, bounds, lay, shown) in &flats.rows {
            let Some(ranges) = self.hits.get(path) else { continue };
            in_text |= !lay.lines.is_empty();
            let shown = shown.intersect(&view);
            let near = bytes_near(lay, bounds.top(), &shown.dilate(outside));
            let rects = ranges
                .iter()
                .filter(|r| r.start < near.end && r.end > near.start)
                .flat_map(|r| lay.rects(r.clone()));
            let lines: Vec<Bounds<Pixels>> =
                if whole { rects.reduce(|a, b| a.union(&b)).into_iter().collect() } else { rects.collect() };
            let code = self.doc.code_at(path).is_some();
            out.extend(lines.into_iter().map(|line| Place {
                at: text_place(line, lay.line_height_px) + bounds.origin,
                shown,
                code,
                whole,
            }));
        }
        if (hidden || !in_text) && let Some(at) = block {
            out.push(Place { at, shown: view, code: false, whole: true });
        }
        out.retain(|p| p.at.dilate(outside).intersects(&p.shown));
        out
    }
}

/// The frame around `at`, and the width of its line.
fn frame_at(at: Bounds<Pixels>, look: Look) -> (Bounds<Pixels>, Pixels) {
    (
        at.dilate(px(mix_number(m::ARRIVAL_FROM_PX, m::ARRIVAL_PAD_PX, look.closing))),
        px(mix_number(m::ARRIVAL_LINE_PX, m::ARRIVAL_REST_LINE_PX, look.rested)),
    )
}

/// The underline below `at`, as far as it is drawn.
fn underline_at(at: Bounds<Pixels>, look: Look) -> Bounds<Pixels> {
    Bounds {
        origin: point(at.origin.x, at.bottom()),
        size: size(at.size.width * look.closing, px(m::ARRIVAL_LINE_PX)),
    }
}

/// What the underline is drawn below: the place, and of a whole block in sight
/// that goes on below the card the part in sight.
fn underlined(place: &Place) -> Bounds<Pixels> {
    let edge = place.shown.bottom() - px(m::ARRIVAL_LINE_PX);
    let at = place.at;
    if place.whole && at.top() < place.shown.bottom() && at.bottom() > edge {
        Bounds { origin: at.origin, size: size(at.size.width, edge - at.top()) }
    } else {
        at
    }
}

fn paint_place(place: &Place, look: Look, mark: PreviewMark, window: &mut Window) {
    let p = crate::theme::palette();
    let ink = if place.code { p.code_ink } else { p.accent };
    let corners = Corners::all(px(radius::SM));
    if look.ground > 0.0 {
        let ground = ink.opacity(m::LOCATE_GROUND_ALPHA * look.ground);
        window.paint_quad(fill(place.at.dilate(px(m::ARRIVAL_PAD_PX)), ground).corner_radii(corners));
    }
    match mark {
        PreviewMark::Frame => {
            let (frame, line) = frame_at(place.at, look);
            window.paint_quad(quad(
                frame,
                corners,
                gpui::transparent_black(),
                Edges::all(line),
                ink.opacity(look.closing),
                BorderStyle::Solid,
            ));
        }
        PreviewMark::Underline => window.paint_quad(fill(underline_at(underlined(place), look), ink)),
    }
}

fn paint_mark(peek: &WeakEntity<NotePeek>, view: EntityId, window: &mut Window, cx: &mut App) {
    let Some(peek) = peek.upgrade() else { return };
    let pk = peek.read(cx);
    let Some(loaded) = &pk.loaded else { return };
    // Read here, the list's place has a frame that only scrolls paint the mark
    // again, where the rows are by then.
    let (was, generation) = loaded.flats_top.get();
    loaded.list.scroll_delta_from(was, generation);
    loaded.sync_flats();
    let places = loaded.places_to_mark();
    let here = !loaded.align_pending.get() && places.iter().any(|p| p.at.intersects(&p.shown));
    let reduce = !crate::motion::enabled(cx);
    let (look, next) = pk.arrival.step(Instant::now(), here, loaded.user_scrolled.get(), reduce);
    match next {
        Next::Frame => window.request_animation_frame(),
        Next::After(delay) => pk.arrival.wake_after(delay, view, cx),
        Next::Never => {}
    }
    let Some(look) = look else { return };
    let mark = crate::settings::current().preview_mark;
    for place in places.iter() {
        window.with_content_mask(Some(ContentMask { bounds: place.shown }), |window| {
            paint_place(place, look, mark, window);
        });
    }
}

/// The mark above the card of `peek`, drawn beside the card's own view so that a
/// frame of the mark leaves that alone (`render_peek_card`).
pub(super) struct ArrivalView {
    peek: WeakEntity<NotePeek>,
}

impl ArrivalView {
    /// A card drawn again has painted its rows anew: the mark is painted anew too.
    pub(super) fn new(peek: WeakEntity<NotePeek>, card: &Entity<NotePeekCardView>, cx: &mut Context<Self>) -> Self {
        cx.observe(card, |_, _, cx| cx.notify()).detach();
        Self { peek }
    }
}

impl Render for ArrivalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity_id();
        let peek = self.peek.clone();
        let priority = peek.upgrade().map_or(0, |pk| pk.read(cx).card_priority());
        // As high as the card and after it: on it, and below its menus.
        deferred(canvas(|_, _, _| {}, move |_, _, window, cx| paint_mark(&peek, view, window, cx)).size_0())
            .with_priority(priority)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(since: Instant, ms: u64) -> Instant {
        since + Duration::from_millis(ms)
    }

    #[test]
    fn the_mark_comes_in_is_lit_and_rests_as_a_thin_line() {
        let arrival = Arrival::at_place(true);
        let start = at(arrival.not_before, 5);
        let step = |ms| arrival.step(at(start, ms), true, false, false);

        assert_eq!(step(0), (Some(Look { closing: 0.0, ground: 0.0, rested: 0.0 }), Next::Frame));
        let (look, next) = step(60);
        let look = look.unwrap();
        assert!(look.closing > 0.0 && look.closing < 1.0 && look.ground > 0.0 && look.ground < 1.0, "{look:?}");
        assert_eq!((look.rested, next), (0.0, Next::Frame));

        // In place and lit, nothing is painted until the light starts to go.
        let came_in = m::ARRIVAL_IN.as_millis() as u64;
        let lit = Look { closing: 1.0, ground: 1.0, rested: 0.0 };
        let left = Duration::from_millis(m::LOCATE_HOLD_MS - came_in);
        assert_eq!(step(came_in), (Some(lit), Next::After(left)));

        let (look, next) = step(m::LOCATE_HOLD_MS + m::LOCATE_FADE_MS / 2);
        let look = look.unwrap();
        assert!(look.ground > 0.0 && look.ground < 1.0, "{look:?}");
        assert_eq!((look.closing, look.rested, next), (1.0, 1.0 - look.ground, Next::Frame));

        assert_eq!(step(m::LOCATE_TOTAL_MS), (Some(AT_REST), Next::Never));
        assert_eq!(arrival.phase.get(), Phase::Still);
        assert_eq!(step(0), (Some(AT_REST), Next::Never), "it does not come in again");
    }

    #[test]
    fn the_mark_waits_for_the_card_and_the_place() {
        let arrival = Arrival::at_place(false);
        let shown = arrival.not_before;
        let early = shown - m::LINK_PREVIEW_CARD_IN / 2;
        assert_eq!(arrival.step(early, true, false, false), (None, Next::After(m::LINK_PREVIEW_CARD_IN / 2)));
        assert_eq!(arrival.step(at(shown, 900), false, false, false), (None, Next::Never), "not there yet");
        assert_eq!(arrival.phase.get(), Phase::Waiting);
        let (look, _) = arrival.step(at(shown, 1000), true, false, false);
        assert_eq!(look.map(|l| l.closing), Some(0.0), "it starts when the place is there");
        assert_eq!(arrival.phase.get(), Phase::Playing(at(shown, 1000)));
    }

    #[test]
    fn reduced_motion_a_scroll_by_hand_and_going_back_show_the_line_alone() {
        let rest = (Some(AT_REST), Next::Never);
        let (reduced, scrolled) = (Arrival::at_place(true), Arrival::at_place(true));
        let now = reduced.not_before;
        assert_eq!(reduced.step(now, true, false, true), rest);
        assert_eq!(scrolled.step(now, false, true, false), rest);
        assert_eq!(Arrival::settled().step(now, true, false, false), rest);

        // A scroll while the mark comes in does not cut it short.
        let playing = Arrival::at_place(true);
        let start = playing.not_before;
        playing.step(start, true, false, false);
        assert_ne!(playing.step(at(start, 60), true, true, false), rest);
    }

    #[test]
    fn the_frame_closes_in_and_the_underline_is_drawn_from_the_left() {
        let place = Bounds { origin: point(px(100.0), px(40.0)), size: size(px(60.0), px(20.0)) };
        let (from, lit) = (Look { closing: 0.0, ground: 0.0, rested: 0.0 }, Look { rested: 0.0, ..AT_REST });

        assert_eq!(frame_at(place, from), (place.dilate(px(m::ARRIVAL_FROM_PX)), px(m::ARRIVAL_LINE_PX)));
        assert_eq!(frame_at(place, lit), (place.dilate(px(m::ARRIVAL_PAD_PX)), px(m::ARRIVAL_LINE_PX)));
        assert_eq!(frame_at(place, AT_REST), (place.dilate(px(m::ARRIVAL_PAD_PX)), px(m::ARRIVAL_REST_LINE_PX)));

        assert_eq!(underline_at(place, from).size.width, px(0.0));
        let half = underline_at(place, Look { closing: 0.5, ..lit });
        assert_eq!((half.origin, half.size), (point(px(100.0), px(60.0)), size(px(30.0), px(m::ARRIVAL_LINE_PX))));
        assert_eq!(underline_at(place, AT_REST).size, size(px(60.0), px(m::ARRIVAL_LINE_PX)));
    }

    #[test]
    fn the_settled_frame_stays_within_the_line_of_its_words() {
        let line = Bounds { origin: point(px(10.0), px(100.0)), size: size(px(50.0), px(26.0)) };
        let (frame, _) = frame_at(text_place(line, line.size.height), AT_REST);
        assert!(frame.top() >= line.top() && frame.bottom() <= line.bottom(), "{frame:?}");

        // The lines of the smallest text still have a place to mark, and lines
        // marked as one are inset as one line is.
        let small = Bounds { size: size(px(50.0), px(6.0)), ..line };
        assert!(text_place(small, small.size.height).size.height > px(0.0));
        let three = Bounds { size: size(px(50.0), line.size.height * 3.0), ..line };
        assert_eq!(text_place(three, line.size.height).top(), text_place(line, line.size.height).top());
    }

    #[test]
    fn a_place_its_box_hides_is_not_gone_to() {
        let bounds = |x: f32, y: f32, w: f32, h: f32| Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) };
        let view = bounds(0.0, 0.0, 400.0, 300.0);
        let far = bounds(20.0, 900.0, 40.0, 20.0);
        let long = bounds(0.0, 20.0, 400.0, 2000.0);
        assert!(in_reach(&far, &view, &long), "further down in the note");
        assert!(!in_reach(&far, &bounds(0.0, 20.0, 400.0, 200.0), &bounds(0.0, 20.0, 400.0, 200.0)), "in the folded part of a box");
        assert!(!in_reach(&far, &view, &bounds(0.0, 20.0, 400.0, 600.0)), "nor where the folded box is taller than the card");
        assert!(!in_reach(&bounds(500.0, 40.0, 40.0, 20.0), &view, &long), "in a column out of sight");
    }

    #[test]
    fn the_line_under_a_block_taller_than_the_card_is_at_the_edge_in_sight() {
        let bounds = |y: f32, h: f32| Bounds { origin: point(px(0.0), px(y)), size: size(px(400.0), px(h)) };
        let shown = bounds(0.0, 300.0);
        let line = |at, whole| underline_at(underlined(&Place { at, shown, code: false, whole }), AT_REST);

        let under = line(bounds(16.0, 900.0), true);
        assert_eq!((under.bottom(), under.size.width), (shown.bottom(), px(400.0)));
        assert_eq!(line(bounds(-200.0, 900.0), true).bottom(), shown.bottom(), "scrolled into the block");
        // One that ends in sight has it below its end, and so has a line of words.
        assert_eq!(line(bounds(16.0, 100.0), true).top(), px(116.0));
        assert_eq!(line(bounds(290.0, 20.0), false).top(), px(310.0));
    }

    #[test]
    fn a_block_just_below_the_card_has_no_line_in_it() {
        let bounds = |y: f32, h: f32| Bounds { origin: point(px(0.0), px(y)), size: size(px(400.0), px(h)) };
        let shown = bounds(0.0, 300.0);
        for (top, drawn) in [(296.0, true), (300.0, false), (304.0, false)] {
            let place = Place { at: bounds(top, 900.0), shown, code: false, whole: true };
            assert_eq!(underline_at(underlined(&place), AT_REST).intersects(&shown), drawn, "a block at {top}");
        }
    }
}
