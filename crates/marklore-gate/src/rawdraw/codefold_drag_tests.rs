//! Drag selection around a folded long code block (T364) and beside a code
//! card, over its margin and its toolbar (T370), with real mouse events sent
//! to a window: in Read mode and in Edit mode showing a note's
//! preview (rich editing blocked), the two places a code block folds.

use std::path::PathBuf;

use gpui::{Bounds, Entity, Modifiers, MouseButton, Pixels, Point, VisualTestContext, point, px};
use marklore_core::edit::{Caret, Step, TextPath};

use super::shot_toolbar;
use crate::editor::Editor;
use crate::modes::Mode;

const CODE: usize = 1;
const AFTER: usize = 2;
const LATER: usize = 3;

fn style() -> crate::textblock::TextStyle {
    let font = gpui::font("sans");
    crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
        page_scale: 1.0,
    }
}

/// A paragraph, a code block long enough to fold (40 lines), and two short
/// paragraphs that sit where the unfolded code would reach.
fn note() -> String {
    let code: String = (1..=40).map(|i| format!("let value_{i:02} = {i};\n")).collect();
    format!("Intro words above the block.\n\n```text\n{code}```\n\nAfter one two three four five.\n\nLater six seven eight nine.\n")
}

fn open(cx: &mut gpui::TestAppContext, mode: Mode) -> (Entity<Editor>, &mut VisualTestContext) {
    open_text(cx, mode, note())
}

fn open_text(cx: &mut gpui::TestAppContext, mode: Mode, text: String) -> (Entity<Editor>, &mut VisualTestContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (ed, vcx) = cx.add_window_view(|_, cx| {
        Editor::from_text(PathBuf::from("Note.md"), text, None, style(), "test", 18, PathBuf::new(), cx)
    });
    vcx.update(|w, cx| {
        ed.update(cx, |e, cx| {
            e.set_mode(Mode::Read, w, cx);
            if mode == Mode::Edit {
                // A note the rich editor cannot keep as it is: Edit shows its
                // preview beside the source.
                e.modes.rich_ok = false;
                e.modes.rich_blocked = true;
                e.set_mode(Mode::Edit, w, cx);
            }
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!(e.modes.mode, mode);
        assert!(!e.editable, "{mode:?}: the note is shown as a preview");
    });
    (ed, vcx)
}

fn code_state(vcx: &mut VisualTestContext, ed: &Entity<Editor>) -> (bool, Point<Pixels>) {
    vcx.update(|_, _| {
        let snap = shot_toolbar(Some(ed.entity_id()), &TextPath::top(CODE)).expect("the code toolbar is painted");
        assert!(snap.foldable, "the code block is long enough to fold");
        (snap.collapsed, snap.fold_bounds.expect("the fold button is painted").center())
    })
}

/// A click on the code block's fold button (`展开 · 40 行` / `收起`).
fn click_fold(vcx: &mut VisualTestContext, ed: &Entity<Editor>) -> bool {
    let (_, at) = code_state(vcx, ed);
    vcx.simulate_mouse_move(at, None, Modifiers::default());
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
    code_state(vcx, ed).0
}

/// The offset of `needle` in top-level block `block` (`after`: its end).
fn offset(vcx: &mut VisualTestContext, ed: &Entity<Editor>, block: usize, needle: &str, after: bool) -> usize {
    vcx.update(|_, cx| {
        let text = ed.read(cx).doc.flat(&TextPath::top(block)).expect("a text block").text.clone();
        text.find(needle).expect("the text is in the block") + if after { needle.len() } else { 0 }
    })
}

/// The window point where that offset is painted.
fn point_at(vcx: &mut VisualTestContext, ed: &Entity<Editor>, block: usize, needle: &str, after: bool) -> Point<Pixels> {
    let at = offset(vcx, ed, block, needle, after);
    vcx.update(|_, cx| {
        let (b, lay) = ed.read(cx).painted.get(&TextPath::top(block)).cloned().expect("the block is painted");
        let r = lay.caret_rect(at, false);
        b.origin + r.origin + point(px(1.0), r.size.height / 2.0)
    })
}

/// Press at `from`, move with the button held to `to` in a few steps, release.
fn drag(vcx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    let m = Modifiers::default();
    vcx.simulate_mouse_move(from, None, m);
    vcx.simulate_mouse_down(from, MouseButton::Left, m);
    vcx.run_until_parked();
    for i in 1..=4 {
        let t = i as f32 / 4.0;
        let p = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        vcx.simulate_mouse_move(p, MouseButton::Left, m);
        vcx.run_until_parked();
    }
    vcx.simulate_mouse_up(to, MouseButton::Left, m);
    vcx.run_until_parked();
}

fn selection(vcx: &mut VisualTestContext, ed: &Entity<Editor>) -> (Option<(Caret, Caret)>, Option<String>) {
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        (e.sel(), e.copied())
    })
}

/// A click on the code block's `换行` button.
fn click_wrap(vcx: &mut VisualTestContext, ed: &Entity<Editor>) -> bool {
    let at = vcx.update(|_, _| {
        let snap = shot_toolbar(Some(ed.entity_id()), &TextPath::top(CODE)).expect("the code toolbar is painted");
        snap.wrap_bounds.expect("the wrap button is painted").center()
    });
    vcx.simulate_mouse_move(at, None, Modifiers::default());
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, _| shot_toolbar(Some(ed.entity_id()), &TextPath::top(CODE)).expect("the code toolbar is painted").wrap)
}

fn caret(vcx: &mut VisualTestContext, ed: &Entity<Editor>, block: usize, needle: &str, after: bool) -> Caret {
    Caret { path: TextPath::top(block), at: offset(vcx, ed, block, needle, after) }
}

/// Folds the block through its own button, then drags below it, across it
/// and inside it, and clicks below it; the fold button still answers.
fn check(mode: Mode, wrap: bool) {
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open(&mut cx, mode);
    let case = format!("{mode:?} wrap={wrap}");
    if !wrap {
        assert!(!click_wrap(vcx, &ed), "{case}: 换行 turns wrapping off");
    }

    // Fold the block through its own button: open it, then fold it again.
    assert!(code_state(vcx, &ed).0, "{case}: a long block starts folded");
    assert!(!click_fold(vcx, &ed), "{case}: 展开 opens the block");
    assert!(click_fold(vcx, &ed), "{case}: 收起 folds it again");

    // Within the paragraph after the block.
    let from = point_at(vcx, &ed, AFTER, "two", false);
    let to = point_at(vcx, &ed, AFTER, "four", true);
    drag(vcx, from, to);
    let (sel, copied) = selection(vcx, &ed);
    let want = (caret(vcx, &ed, AFTER, "two", false), caret(vcx, &ed, AFTER, "four", true));
    assert_eq!(sel, Some(want), "{case}: the drag selects in the paragraph under the pointer");
    assert_eq!(copied.as_deref(), Some("two three four"), "{case}");

    // From the paragraph above the block to the one below it.
    let from = point_at(vcx, &ed, 0, "words", false);
    let to = point_at(vcx, &ed, AFTER, "three", false);
    drag(vcx, from, to);
    let (sel, copied) = selection(vcx, &ed);
    let want = (caret(vcx, &ed, 0, "words", false), caret(vcx, &ed, AFTER, "three", false));
    assert_eq!(sel, Some(want), "{case}: the drag across the block ends under the pointer");
    let copied = copied.unwrap_or_default();
    assert!(copied.starts_with("words above the block."), "{case}: {copied:?}");
    assert!(copied.contains("let value_40 = 40;"), "{case}: the folded block is selected whole: {copied:?}");
    assert!(copied.ends_with("After one two "), "{case}: {copied:?}");

    // Inside the part of the folded block that shows.
    let from = point_at(vcx, &ed, CODE, "value_01", false);
    let to = point_at(vcx, &ed, CODE, "value_02", true);
    drag(vcx, from, to);
    let (sel, _) = selection(vcx, &ed);
    let want = (caret(vcx, &ed, CODE, "value_01", false), caret(vcx, &ed, CODE, "value_02", true));
    assert_eq!(sel, Some(want), "{case}: a drag in the shown code still selects code");

    // A click below the block puts the caret there.
    let at = point_at(vcx, &ed, LATER, "seven", false);
    vcx.simulate_mouse_move(at, None, Modifiers::default());
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
    let want = caret(vcx, &ed, LATER, "seven", false);
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!((e.caret.clone(), e.sel()), (want, None), "{case}: the click places the caret under the pointer");
    });

    // The block's own fold button still answers.
    assert!(!click_fold(vcx, &ed), "{case}: 展开 still opens the block");
    vcx.update(|_, cx| assert!(ed.read(cx).is_code_open(&TextPath::top(CODE)), "{case}"));
}

#[test]
fn read_mode_drags_below_a_folded_code_block_select_the_text_under_the_pointer() {
    check(Mode::Read, true);
}

#[test]
fn edit_mode_preview_drags_below_a_folded_code_block_select_the_text_under_the_pointer() {
    check(Mode::Edit, true);
}

#[test]
fn drags_below_a_folded_unwrapped_code_block_select_the_text_under_the_pointer() {
    check(Mode::Read, false);
}

/// Where `needle` in the text block at `path` is, in the note and on screen.
fn spot(vcx: &mut VisualTestContext, ed: &Entity<Editor>, path: &TextPath, needle: &str, after: bool) -> (Caret, Point<Pixels>) {
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        let text = e.doc.flat(path).expect("a text block").text.clone();
        let at = text.find(needle).expect("the text is in the block") + if after { needle.len() } else { 0 };
        let (b, lay) = e.painted.get(path).expect("the block is painted");
        let r = lay.caret_rect(at, false);
        (Caret { path: path.clone(), at }, b.origin + r.origin + point(px(1.0), r.size.height / 2.0))
    })
}

fn wrap_button(vcx: &mut VisualTestContext, ed: &Entity<Editor>, code: &TextPath) -> (bool, Bounds<Pixels>) {
    vcx.update(|_, _| {
        let snap = shot_toolbar(Some(ed.entity_id()), code).expect("the code toolbar is painted");
        (snap.wrap, snap.wrap_bounds.expect("the wrap button is painted"))
    })
}

/// The part of the code card its text shows in.
fn frame(vcx: &mut VisualTestContext, ed: &Entity<Editor>, code: &TextPath) -> Bounds<Pixels> {
    vcx.update(|_, cx| ed.read(cx).code_clip(code).expect("the code body is recorded").bounds())
}

fn press_wrap(vcx: &mut VisualTestContext, ed: &Entity<Editor>, code: &TextPath) -> bool {
    let at = wrap_button(vcx, ed, code).1.center();
    vcx.simulate_mouse_move(at, None, Modifiers::default());
    vcx.simulate_click(at, Modifiers::default());
    vcx.run_until_parked();
    wrap_button(vcx, ed, code).0
}

/// Drops the selection, and the bar shown over it, before the next press.
fn deselect(vcx: &mut VisualTestContext, ed: &Entity<Editor>) {
    vcx.update(|_, cx| {
        ed.update(cx, |e, cx| {
            let caret = e.caret.clone();
            e.move_to_opts(caret, false, false, false, cx);
        })
    });
    vcx.run_until_parked();
    assert_eq!(selection(vcx, ed).0, None);
}

/// Drags that end in the card's left margin and over its toolbar take the
/// code line beside the pointer and the start of the code, wrapped or not.
/// `line_a` and `line_b` each start a line of the code, `line_a` first.
fn check_beside(case: &str, text: &str, above: &TextPath, code: &TextPath, [line_a, line_b]: [&str; 2], wrap: bool) {
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_text(&mut cx, Mode::Read, text.to_string());
    let case = format!("{case} wrap={wrap}");
    if !wrap {
        assert!(!press_wrap(vcx, &ed, code), "{case}: 换行 turns wrapping off");
    }
    let margin = frame(vcx, &ed, code).left() - px(8.0);
    let (words, words_at) = spot(vcx, &ed, above, "words", false);
    let (a_start, a_at) = spot(vcx, &ed, code, line_a, false);
    let (b_start, b_at) = spot(vcx, &ed, code, line_b, false);
    let (b_end, b_end_at) = spot(vcx, &ed, code, line_b, true);

    // Low on the button, where the code is nearer than the text above it.
    let button = wrap_button(vcx, &ed, code).1;
    let toolbar = point(button.center().x, button.bottom() - px(1.0));
    let code_start = Caret { path: code.clone(), at: 0 };

    drag(vcx, words_at, point(margin, b_at.y));
    assert_eq!(selection(vcx, &ed).0, Some((words.clone(), b_start)), "{case}: from above into the left margin");
    deselect(vcx, &ed);

    drag(vcx, b_end_at, point(margin, a_at.y));
    assert_eq!(selection(vcx, &ed).0, Some((a_start, b_end.clone())), "{case}: from the code into the left margin");
    deselect(vcx, &ed);

    drag(vcx, words_at, toolbar);
    assert_eq!(selection(vcx, &ed).0, Some((words, code_start.clone())), "{case}: from above over the toolbar");
    deselect(vcx, &ed);

    drag(vcx, b_end_at, toolbar);
    assert_eq!(selection(vcx, &ed).0, Some((code_start, b_end)), "{case}: from the code over the toolbar");
    deselect(vcx, &ed);

    assert_eq!(wrap_button(vcx, &ed, code).0, wrap, "{case}: a drag that ends on 换行 does not press it");
    assert_eq!(press_wrap(vcx, &ed, code), !wrap, "{case}: 换行 still answers a click");
}

/// Three lines of code, the second far wider than its card.
fn wide_code() -> String {
    format!("let first = 1;\nlet second = {};\nlet third = 3;", "x".repeat(400))
}

fn wide_note() -> String {
    format!("Intro words above.\n\n```text\n{}\n```\n\nAfter one two three.\n", wide_code())
}

/// The same code block at the top level, in a quote, in a list item, and
/// long enough to start folded.
fn check_beside_everywhere(wrap: bool) {
    let nested = |lead: &str, rest: &str| {
        let body = format!("Intro words above.\n\n```text\n{}\n```", wide_code());
        let body = body.replace('\n', &format!("\n{rest}"));
        format!("{lead}{body}\n\nAfter one two three.\n")
    };
    let inside = |step: Step| TextPath { block: 0, steps: vec![step], cell: None };
    let lines = ["let first", "let second"];
    let top = TextPath::top;
    check_beside("top level", &wide_note(), &top(0), &top(CODE), lines, wrap);
    check_beside("quote", &nested("> ", "> "), &inside(Step::Quote(0)), &inside(Step::Quote(1)), lines, wrap);
    check_beside("list", &nested("- ", "  "), &inside(Step::List(0, 0)), &inside(Step::List(0, 1)), lines, wrap);
    check_beside("folded", &note(), &top(0), &top(CODE), ["let value_02", "let value_04"], wrap);
}

#[test]
fn drags_beside_an_unwrapped_code_block_select_its_nearest_line() {
    check_beside_everywhere(false);
}

#[test]
fn drags_beside_a_wrapped_code_block_select_its_nearest_line() {
    check_beside_everywhere(true);
}

/// 换行 stays as it was set while the block is out of view and in the other
/// mode, as the open or folded state of a long block does.
#[test]
fn the_wrap_switch_outlasts_scrolling_away_and_changing_the_mode() {
    let mut cx = gpui::TestAppContext::single();
    let text = format!("{}{}", wide_note(), "\nOne more paragraph.\n".repeat(300));
    let (ed, vcx) = open_text(&mut cx, Mode::Read, text);
    let code = TextPath::top(CODE);
    let show = |vcx: &mut VisualTestContext, item_ix: usize| {
        vcx.update(|_, cx| ed.update(cx, |e, cx| {
            e.list.scroll_to(gpui::ListOffset { item_ix, offset_in_item: px(0.0) });
            cx.notify();
        }));
        // What a frame does not draw is forgotten with the next one.
        for _ in 0..3 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        vcx.update(|_, cx| assert_eq!(ed.read(cx).list.logical_scroll_top().item_ix, item_ix));
    };
    for wrap in [false, true] {
        assert_eq!(press_wrap(vcx, &ed, &code), wrap);
        show(vcx, 100);
        show(vcx, 0);
        assert_eq!(wrap_button(vcx, &ed, &code).0, wrap, "after scrolling away and back");
        for mode in [Mode::Edit, Mode::Read] {
            vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
            vcx.run_until_parked();
            assert_eq!(wrap_button(vcx, &ed, &code).0, wrap, "in {mode:?}");
        }
    }
}

/// Beside a card scrolled sideways a drag ends where the line meets the
/// card's edge, not in the text scrolled out of view.
#[test]
fn drags_beside_a_scrolled_code_block_stop_at_the_text_shown() {
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_text(&mut cx, Mode::Read, wide_note());
    let code = TextPath::top(CODE);
    assert!(!press_wrap(vcx, &ed, &code));
    let frame = frame(vcx, &ed, &code);
    let from = spot(vcx, &ed, &TextPath::top(0), "words", false).1;
    let first_y = spot(vcx, &ed, &code, "let first", false).1.y;
    let second_y = spot(vcx, &ed, &code, "let second", false).1.y;
    let head = |vcx: &mut VisualTestContext| {
        let (_, end) = selection(vcx, &ed).0.expect("the drag selects");
        assert_eq!(end.path, code);
        vcx.update(|_, cx| {
            let (b, lay) = ed.read(cx).painted.get(&code).cloned().expect("the code is painted");
            (end.at, b.left() + lay.caret_rect(end.at, false).left())
        })
    };
    let near = |x: Pixels, edge: Pixels| f32::from(x - edge).abs() <= 12.0;

    drag(vcx, from, point(frame.right() + px(8.0), second_y));
    let (_, x) = head(vcx);
    assert!(near(x, frame.right()), "right of the card: {x:?}, its edge {:?}", frame.right());
    deselect(vcx, &ed);

    // Scroll the code to its right end by its own scroll bar.
    let bar = || {
        let key = shot_toolbar(Some(ed.entity_id()), &code).expect("the code toolbar is painted").hscroll_key;
        crate::rawdraw::hscroll::snapshot(&key).expect("the scroll bar is painted")
    };
    let thumb = bar().thumb.expect("the code is wider than its card").center();
    drag(vcx, thumb, point(thumb.x + px(3000.0), thumb.y));
    assert!(bar().offset_x > 200.0, "the code is scrolled: {:?}", bar());

    drag(vcx, from, point(frame.left() - px(8.0), second_y));
    let (_, x) = head(vcx);
    assert!(near(x, frame.left()), "left of the card: {x:?}, its edge {:?}", frame.left());
    deselect(vcx, &ed);

    // A line scrolled out of view whole: its end is nearest.
    drag(vcx, from, point(frame.left() - px(8.0), first_y));
    assert_eq!(head(vcx).0, "let first = 1;".len());
}

/// An intro paragraph followed by a code block long enough to fold as the
/// last block of the note.
fn trailing_folded_note() -> String {
    let code: String = (1..=40).map(|i| format!("let value_{i:02} = {i};\n")).collect();
    format!("Intro words above the block.\n\n```text\n{code}```\n")
}

/// Dragging below a trailing folded code block keeps the selection's end on
/// its last visible line, at the pointer's column, and never enters a hidden
/// line. A plain click below the note still behaves as today.
fn check_drag_below_trailing_folded(wrap: bool) {
    let mut cx = gpui::TestAppContext::single();
    let (ed, vcx) = open_text(&mut cx, Mode::Read, trailing_folded_note());
    let code = TextPath::top(CODE);
    let intro = TextPath::top(0);
    let case = format!("trailing folded wrap={wrap}");
    assert!(code_state(vcx, &ed).0, "{case}: a long block starts folded");
    if !wrap {
        assert!(!press_wrap(vcx, &ed, &code), "{case}: 换行 turns wrapping off");
    }

    let card_frame = frame(vcx, &ed, &code);
    let clamp_y = (card_frame.bottom() - px(1.0)).max(
        vcx.update(|_, cx| ed.read(cx).painted.get(&code).expect("the code is painted").0.top()),
    );
    let (last_vis_range, first_hidden_start, col_a, at_a, col_b, at_b) = vcx.update(|_, cx| {
        let e = ed.read(cx);
        let (text_bounds, lay) = e.painted.get(&code).expect("the code is painted");
        let text = &e.doc.flat(&code).expect("a text block").text;
        let last_vis = lay
            .lines
            .iter()
            .rfind(|l| text_bounds.top() + l.top <= clamp_y)
            .expect("at least one line is visible");
        let first_hidden_start = lay
            .lines
            .iter()
            .find(|l| text_bounds.top() + l.top >= card_frame.bottom())
            .expect("at least one line is hidden")
            .range
            .start;
        let vis_text = &text[last_vis.range.clone()];
        let at_a = last_vis.range.start + vis_text.find("value").expect("value on last visible line");
        let at_b = last_vis.range.start + vis_text.find('=').expect("'=' on last visible line");
        let col_a = text_bounds.left() + lay.caret_rect(at_a, false).left() + px(1.0);
        let col_b = text_bounds.left() + lay.caret_rect(at_b, false).left() + px(1.0);
        (last_vis.range.clone(), first_hidden_start, col_a, at_a, col_b, at_b)
    });

    let below_y = card_frame.bottom() + px(40.0);
    vcx.update(|_, cx| {
        let vp = ed.read(cx).list.viewport_bounds();
        assert!(vp.bottom() > below_y, "{case}: below_y {below_y:?} is inside viewport {vp:?}");
    });

    let (_, start_code_at) = spot(vcx, &ed, &code, "value_01", false);
    let (start_intro, start_intro_at) = spot(vcx, &ed, &intro, "words", false);

    drag(vcx, start_code_at, point(col_a, below_y));
    let end_a = selection(vcx, &ed).0.expect("the drag selects").1;
    assert_eq!(end_a, Caret { path: code.clone(), at: at_a }, "{case}: stays on last visible line at col_a");
    assert!(last_vis_range.contains(&end_a.at) && end_a.at < first_hidden_start, "{case}: {end_a:?}");
    deselect(vcx, &ed);

    drag(vcx, start_code_at, point(col_b, below_y));
    let end_b = selection(vcx, &ed).0.expect("the drag selects").1;
    assert_eq!(end_b, Caret { path: code.clone(), at: at_b }, "{case}: tracks pointer column col_b");
    assert!(end_a.at < end_b.at && end_b.at < first_hidden_start, "{case}: {end_a:?} vs {end_b:?}");
    deselect(vcx, &ed);

    drag(vcx, start_code_at, point(card_frame.right() + px(20.0), below_y));
    let end_right = selection(vcx, &ed).0.expect("the drag selects").1;
    assert_eq!(
        end_right,
        Caret { path: code.clone(), at: last_vis_range.end },
        "{case}: past right edge stops at end of last visible line"
    );
    assert!(end_right.at < first_hidden_start, "{case}: never enters a hidden line: {end_right:?}");
    deselect(vcx, &ed);

    drag(vcx, start_intro_at, point(col_a, below_y));
    assert_eq!(
        selection(vcx, &ed).0,
        Some((start_intro, Caret { path: code, at: at_a })),
        "{case}: drag from above below trailing folded card ends on last visible line"
    );
    deselect(vcx, &ed);

    // Plain click below the note keeps existing behavior (does not enter the
    // trailing folded card via `keep_folded_below`).
    let want_click = caret(vcx, &ed, 0, "block.", true);
    let click_at = point(col_a, below_y);
    vcx.simulate_mouse_move(click_at, None, Modifiers::default());
    vcx.simulate_click(click_at, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = ed.read(cx);
        assert_eq!((e.caret.clone(), e.sel()), (want_click, None), "{case}: plain click below note");
    });
}

#[test]
fn drags_below_a_trailing_folded_wrapped_code_block_stay_on_its_last_visible_line() {
    check_drag_below_trailing_folded(true);
}

#[test]
fn drags_below_a_trailing_folded_unwrapped_code_block_stay_on_its_last_visible_line() {
    check_drag_below_trailing_folded(false);
}

/// When a paragraph follows a folded code block, that paragraph still wins
/// both its own band and the gap between the card and the paragraph.
#[test]
fn drags_below_a_folded_code_block_followed_by_a_paragraph_keep_the_paragraph() {
    for wrap in [true, false] {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = open(&mut cx, Mode::Read);
        let code = TextPath::top(CODE);
        let after = TextPath::top(AFTER);
        let intro = TextPath::top(0);
        let case = format!("followed folded wrap={wrap}");
        assert!(code_state(vcx, &ed).0, "{case}: a long block starts folded");
        if !wrap {
            assert!(!press_wrap(vcx, &ed, &code), "{case}: 换行 turns wrapping off");
        }

        let card_frame = frame(vcx, &ed, &code);
        let after_bounds = vcx.update(|_, cx| {
            ed.read(cx).painted.get(&after).expect("the following paragraph is painted").0
        });
        assert!(
            after_bounds.top() > card_frame.bottom() + px(2.0),
            "{case}: gap exists between {:?} and {:?}",
            card_frame.bottom(),
            after_bounds.top()
        );

        let gap_y = card_frame.bottom() + px(1.0);
        let gap_pos = point(after_bounds.left() + px(40.0), gap_y);
        let (start_code, start_code_at) = spot(vcx, &ed, &code, "value_01", false);
        let (start_intro, start_intro_at) = spot(vcx, &ed, &intro, "words", false);
        let (want_three, three_at) = spot(vcx, &ed, &after, "three", false);
        let after_start = Caret { path: after, at: 0 };

        drag(vcx, start_code_at, gap_pos);
        assert_eq!(
            selection(vcx, &ed).0,
            Some((start_code.clone(), after_start.clone())),
            "{case}: gap from code still resolves to following paragraph start"
        );
        deselect(vcx, &ed);

        drag(vcx, start_intro_at, gap_pos);
        assert_eq!(
            selection(vcx, &ed).0,
            Some((start_intro, after_start)),
            "{case}: gap from intro still resolves to following paragraph start"
        );
        deselect(vcx, &ed);

        drag(vcx, start_code_at, three_at);
        assert_eq!(
            selection(vcx, &ed).0,
            Some((start_code, want_three)),
            "{case}: following paragraph wins its own band"
        );
    }
}
