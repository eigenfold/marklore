//! Drawing a RaTeX display list with GPUI's own primitives (ARCHITECTURE.md L5):
//! glyphs through the text system with the KaTeX fonts (crisp at any scale),
//! rules as quads, paths as paths. No bitmaps.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ElementId, Font, FontId, FontStyle, FontWeight, GlyphId, Hsla, IntoElement, ParentElement,
    PathBuilder, Pixels, Point, SharedString, Styled, TextRun, Window, canvas, div, fill, point, px, size,
};
use marklore_math::{Color, DisplayItem, DisplayList, Formula, PathCommand, list_vertical_ink_bounds, tag_gap_em};

use crate::rawdraw::hscroll::TableScrollFrame;
use crate::textblock::TextStyle;

pub fn math_scale(display: bool) -> f32 {
    let serif = crate::settings::current().typeface.is_serif_pairing();
    marklore_math::scale(serif, display)
}

const MAX_PREWARM_FORMULAS: usize = 128;

type PreFormulaCache = HashMap<(String, bool), Option<std::sync::Arc<Formula>>>;

fn pre_formula_cache() -> &'static std::sync::Mutex<PreFormulaCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<PreFormulaCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Lays out a TeX formula off the UI thread and stages it in a bounded
/// hand-off cache consumed on first UI lookup.
pub(crate) fn prewarm_formula(tex: &str, display: bool) -> Option<std::sync::Arc<Formula>> {
    let key = (tex.to_string(), display);
    if let Ok(map) = pre_formula_cache().lock()
        && let Some(hit) = map.get(&key)
    {
        return hit.clone();
    }
    let val = marklore_math::layout(tex, display).ok().map(std::sync::Arc::new);
    if let Ok(mut map) = pre_formula_cache().lock() {
        if map.len() >= MAX_PREWARM_FORMULAS {
            map.clear();
        }
        map.insert(key, val.clone());
    }
    val
}

/// Consumes a pre-warmed formula layout if one was staged off-thread.
pub(crate) fn take_prewarmed_formula(tex: &str, display: bool) -> Option<Option<Rc<Formula>>> {
    let key = (tex.to_string(), display);
    pre_formula_cache().lock().ok()?.remove(&key).map(|opt| {
        opt.map(|arc| Rc::new(std::sync::Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())))
    })
}

const KATEX_FILES: &[&str] = &[
    "KaTeX_AMS-Regular.ttf",
    "KaTeX_Caligraphic-Bold.ttf",
    "KaTeX_Caligraphic-Regular.ttf",
    "KaTeX_Fraktur-Bold.ttf",
    "KaTeX_Fraktur-Regular.ttf",
    "KaTeX_Main-Bold.ttf",
    "KaTeX_Main-BoldItalic.ttf",
    "KaTeX_Main-Italic.ttf",
    "KaTeX_Main-Regular.ttf",
    "KaTeX_Math-BoldItalic.ttf",
    "KaTeX_Math-Italic.ttf",
    "KaTeX_SansSerif-Bold.ttf",
    "KaTeX_SansSerif-Italic.ttf",
    "KaTeX_SansSerif-Regular.ttf",
    "KaTeX_Script-Regular.ttf",
    "KaTeX_Size1-Regular.ttf",
    "KaTeX_Size2-Regular.ttf",
    "KaTeX_Size3-Regular.ttf",
    "KaTeX_Size4-Regular.ttf",
    "KaTeX_Typewriter-Regular.ttf",
];

/// Registers the KaTeX fonts with GPUI, in one call: each call rebuilds the
/// font collection. Returns what failed (Quiet.md needed a GPUI patch for
/// KaTeX faces without an `m` glyph: L5).
pub fn load_katex_fonts(cx: &App) -> Vec<String> {
    let _mem = crate::memprof::scope(crate::memprof::TAG_FONTS);
    let mut failed = Vec::new();
    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::with_capacity(KATEX_FILES.len());
    for name in KATEX_FILES {
        match ratex_katex_fonts::ttf_bytes(name) {
            Some(bytes) => fonts.push(bytes),
            None => failed.push(format!("{name}: not bundled")),
        }
    }
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        failed.push(format!("add_fonts: {e}"));
    }
    failed
}

/// The GPUI font for a RaTeX font id such as `Main-Regular` or `Math-Italic`.
pub(crate) fn katex_font(id: &str, cjk_family: &str) -> Font {
    let (family, rest) = id.split_once('-').unwrap_or((id, "Regular"));
    if matches!(family, "CJK" | "Emoji") {
        return gpui::font(SharedString::from(cjk_family.to_string()));
    }
    let mut font = gpui::font(SharedString::from(format!("KaTeX_{family}")));
    if rest.contains("Bold") {
        font.weight = FontWeight::BOLD;
    }
    if rest.contains("Italic") {
        font.style = FontStyle::Italic;
    }
    font
}

fn hsla(c: &Color, text: Hsla) -> Hsla {
    // RaTeX colours default to black; a formula takes the text colour then.
    if c.r == 0.0 && c.g == 0.0 && c.b == 0.0 {
        return text;
    }
    gpui::Rgba { r: c.r as f32, g: c.g as f32, b: c.b as f32, a: c.a as f32 }.into()
}

/// Shared `.math-error` fallback helpers used across editor, table/raw, and
/// preview formula renderers so failed TeX stays delimiter-free and consistently styled.
pub(crate) fn math_error_text(tex: &str) -> String {
    tex.to_string()
}

pub(crate) fn math_error_inline_text(tex: &str) -> String {
    tex.replace('\n', " ")
}

pub(crate) fn math_error_colors() -> (Hsla, Hsla) {
    let p = crate::theme::palette();
    (p.danger, Hsla { a: 0.06, ..p.danger })
}

pub(crate) fn render_math_error_block(tex: &str, style: &crate::textblock::TextStyle) -> AnyElement {
    let (err_ink, err_bg) = math_error_colors();
    let shown = math_error_text(tex);
    let mut err_box = div()
        .flex()
        .flex_col()
        .max_w_full()
        .font(style.mono.clone())
        .text_size(style.size)
        .line_height(px(f32::from(style.size) * style.line_height))
        .text_color(err_ink)
        .bg(err_bg)
        .p(px(8.0))
        .rounded(px(3.0));
    for line in shown.split('\n') {
        err_box = err_box.child(div().child(if line.is_empty() {
            " ".to_string()
        } else {
            line.to_string()
        }));
    }
    div().w_full().flex().flex_row().child(err_box).into_any_element()
}

fn tagged_display_layout(avail_w: f32, body_w: f32, tag_w: f32, gap: f32) -> (f32, f32, f32) {
    if avail_w <= 1.0 {
        return (0.0, body_w + gap, 1.0);
    }
    let needed = body_w + gap + tag_w;
    if needed > avail_w {
        let scale = (avail_w / needed).clamp(0.4, 1.0);
        let body_x = 0.0;
        let tag_x = (avail_w - tag_w * scale).max(body_w * scale + gap * scale);
        return (body_x, tag_x, scale);
    }
    let centered_x = ((avail_w - body_w) * 0.5).max(0.0);
    let max_body_x = (avail_w - tag_w - gap - body_w).max(0.0);
    let body_x = centered_x.min(max_body_x);
    let tag_x = (avail_w - tag_w).max(body_x + body_w + gap);
    (body_x, tag_x, 1.0)
}

#[cfg(feature = "shot")]
#[derive(Clone, Debug)]
struct FormulaTagSnapshot {
    origin_y: f32,
    col_w: f32,
    body_x: f32,
    body_w: f32,
    tag_x: f32,
    tag_w: f32,
    scale: f32,
    tag_text: String,
    tag_ys: Vec<f32>,
}

#[cfg(feature = "shot")]
thread_local! {
    static SHOT_FORMULA_TAGS: RefCell<Vec<FormulaTagSnapshot>> = const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "shot")]
fn record_formula_tag(snap: FormulaTagSnapshot) {
    SHOT_FORMULA_TAGS.with(|cell| {
        let mut list = cell.borrow_mut();
        if let Some(existing) = list.iter_mut().find(|e| (e.origin_y - snap.origin_y).abs() < 1.0 && e.tag_text == snap.tag_text) {
            *existing = snap;
        } else {
            list.push(snap);
        }
    });
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    _handle: &crate::script::ActiveWindow,
    cmd: &str,
    _arg: &str,
    _cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "formula-tag-reset" => {
            SHOT_FORMULA_TAGS.with(|cell| cell.borrow_mut().clear());
            Some(Ok(String::new()))
        }
        "formula-tag-state" => {
            let mut list = SHOT_FORMULA_TAGS.with(|cell| cell.borrow().clone());
            list.sort_by(|a, b| a.origin_y.total_cmp(&b.origin_y));
            let parts: Vec<String> = list
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let rgap = s.col_w - (s.tag_x + s.tag_w);
                    let bgap = s.tag_x - (s.body_x + s.body_w);
                    let ys: Vec<String> = s.tag_ys.iter().map(|y| format!("{y:.1}")).collect();
                    format!(
                        "#{i}:col={:.1}:bx={:.1}:bw={:.1}:tx={:.1}:tw={:.1}:scale={:.2}:rgap={rgap:.1}:bgap={bgap:.1}:tag={:?}:ys=[{}]",
                        s.col_w,
                        s.body_x,
                        s.body_w,
                        s.tag_x,
                        s.tag_w,
                        s.scale,
                        s.tag_text,
                        ys.join(",")
                    )
                })
                .collect();
            Some(Ok(parts.join(" | ")))
        }
        _ => None,
    }
}

/// A formula as a standalone element of `body_px` text. Display formulas are
/// framed to their tight vertical ink bounds so top/bottom air stays uniform.
/// When a display formula carries a `\tag{…}`, it spans the available width,
/// keeping the formula centred and the tag baseline-aligned on the right edge.
pub fn formula_element(
    f: Rc<Formula>,
    body_px: f32,
    display: bool,
    color: Hsla,
    cjk_family: SharedString,
) -> AnyElement {
    let em = body_px * math_scale(display);
    if display && let Some(tag) = &f.tag {
        let (b_top, b_bot) = f.vertical_ink_bounds();
        let (t_top, t_bot) = list_vertical_ink_bounds(tag);
        let top = (b_top - f.height()).min(t_top - tag.height);
        let bot = (b_bot - f.height()).max(t_bot - tag.height);
        let h = ((bot - top) as f32 * em).max(1.0);
        let body_y_em = (-top - f.height()) as f32;
        let tag_y_em = (-top - tag.height) as f32;
        let body_w = (f.width() as f32 * em).max(1.0);
        let tag_w = (tag.width as f32 * em).max(1.0);
        let gap = tag_gap_em(tag) as f32 * em;
        return canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
                let tag = f.tag.as_ref().expect("checked above");
                let col_w = f32::from(bounds.size.width);
                let (bx, tx, scale) = tagged_display_layout(col_w, body_w, tag_w, gap);
                let eff_em = em * scale;
                let eff_body_px = body_px * scale;
                let y_pad = ((f32::from(bounds.size.height) - h * scale) * 0.5).max(0.0);
                let body_y_shift = px(y_pad + body_y_em * eff_em);
                let tag_y_shift = px(y_pad + tag_y_em * eff_em);
                paint_display_list(&f.list, eff_body_px, eff_em, point(bounds.origin.x + px(bx), bounds.origin.y + body_y_shift), color, &cjk_family, window, cx);
                paint_display_list(tag, eff_body_px, eff_em, point(bounds.origin.x + px(tx), bounds.origin.y + tag_y_shift), color, &cjk_family, window, cx);
                #[cfg(feature = "shot")]
                {
                    let tag_text = Formula { list: tag.clone(), tag: None }.plain_text();
                    let mut tag_ys: Vec<f32> = Vec::new();
                    for item in &tag.items {
                        if let DisplayItem::GlyphPath { y, .. } = item {
                            let wy = f32::from(bounds.origin.y + tag_y_shift) + (*y as f32 * eff_em);
                            if tag_ys.iter().all(|prev| (prev - wy).abs() > 1.5) {
                                tag_ys.push(wy);
                            }
                        }
                    }
                    tag_ys.sort_by(f32::total_cmp);
                    record_formula_tag(FormulaTagSnapshot {
                        origin_y: f32::from(bounds.origin.y),
                        col_w,
                        body_x: bx,
                        body_w: body_w * scale,
                        tag_x: tx,
                        tag_w: tag_w * scale,
                        scale,
                        tag_text,
                        tag_ys,
                    });
                }
            },
        )
        .w_full()
        .h(px(h))
        .into_any_element();
    }
    let w = (f.width() as f32 * em).max(1.0);
    let (ink_top, ink_bot) = if display {
        f.vertical_ink_bounds()
    } else {
        (0.0, f.height() + f.depth())
    };
    let h = ((ink_bot - ink_top) as f32 * em).max(1.0);
    let y_shift = px(-(ink_top as f32 * em));
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
            paint_formula(&f, body_px, em, point(bounds.origin.x, bounds.origin.y + y_shift), color, &cjk_family, window, cx);
        },
    )
    .w(px(w))
    .h(px(h))
    .into_any_element()
}

/// The width a display formula takes at body size `size` when a column
/// `max_width` wide cannot hold it. A `\tag{…}` formula fits any column
/// (`tagged_display_layout`).
fn display_overflow(f: &Formula, size: Pixels, max_width: Pixels) -> Option<Pixels> {
    let w = size * (f.width() as f32 * math_scale(true));
    (f.tag.is_none() && w > max_width + px(0.5)).then_some(w)
}

/// A display formula in a column `max_width` wide: centred, or, when it is
/// wider than the column, scrolled sideways in the frame wide tables use. `id`
/// names the formula in its view, and keeps its scroll position.
pub(crate) fn display_formula(f: Rc<Formula>, style: &TextStyle, max_width: Pixels, id: String) -> gpui::Div {
    let wide = display_overflow(&f, style.size, max_width);
    let el = formula_element(f, f32::from(style.size), true, style.color, style.cjk.clone());
    let row = div().w_full();
    let Some(w) = wide else {
        return row.flex().justify_center().child(el);
    };
    // Air inside the frame, which cuts at its edges: glyphs reach a little
    // past the box a formula is laid out in.
    let pad = style.size * 0.125;
    let inner_w = w + pad * 2.0;
    row.child(TableScrollFrame {
        scroll_id: ElementId::from(format!("math-scroll:{id}")),
        shot_key: id,
        inner_w,
        inner: div().w(inner_w).flex_none().p(pad).child(el).into_any_element(),
        ink: crate::theme::palette().reading_ink,
        page_scale: style.page_scale,
        clip: None,
    })
}

pub fn paint_formula(
    f: &Formula,
    body_px: f32,
    em: f32,
    origin: Point<Pixels>,
    color: Hsla,
    cjk: &str,
    window: &mut Window,
    cx: &mut App,
) {
    paint_display_list(&f.list, body_px, em, origin, color, cjk, window, cx);
}

#[allow(clippy::too_many_arguments)]
fn paint_display_list(
    list: &DisplayList,
    body_px: f32,
    em: f32,
    origin: Point<Pixels>,
    color: Hsla,
    cjk: &str,
    window: &mut Window,
    _cx: &mut App,
) {
    const GLYPH_CACHE_MAX: usize = 4096;
    thread_local! {
        static GLYPH_CACHE: RefCell<(usize, HashMap<String, HashMap<u32, (FontId, GlyphId)>>)> =
            RefCell::new((0, HashMap::new()));
    }
    let t_paint = crate::trace::begin();
    let at = |x: f64, y: f64| point(origin.x + px(x as f32 * em), origin.y + px(y as f32 * em));
    for item in &list.items {
        match item {
            DisplayItem::GlyphPath { x, y, scale, font, char_code, color: c } => {
                let Some(ch) = char::from_u32(*char_code) else { continue };
                let is_cjk = matches!(font.split_once('-').map_or(font.as_str(), |(fam, _)| fam), "CJK" | "Emoji");
                let size = px(*scale as f32 * if is_cjk { body_px } else { em });
                let cached = if is_cjk {
                    None
                } else {
                    GLYPH_CACHE.with(|cache| {
                        cache.borrow().1.get(font.as_str()).and_then(|chars| chars.get(char_code).copied())
                    })
                };
                let (font_id, glyph_id) = if let Some(hit) = cached {
                    hit
                } else {
                    let text: SharedString = ch.to_string().into();
                    let run = TextRun {
                        len: text.len(),
                        font: katex_font(font, cjk),
                        color: hsla(c, color),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = window.text_system().shape_line(text, size, &[run], None);
                    let Some(shaped) = line.runs.first() else { continue };
                    let Some(glyph) = shaped.glyphs.first() else { continue };
                    let resolved = (shaped.font_id, glyph.id);
                    if !is_cjk && line.runs.len() == 1 && shaped.glyphs.len() == 1 {
                        GLYPH_CACHE.with(|cache| {
                            let mut guard = cache.borrow_mut();
                            if guard.0 >= GLYPH_CACHE_MAX {
                                guard.0 = 0;
                                guard.1.clear();
                            }
                            let font_name = font.to_string();
                            let prev_len = guard.1.get(font_name.as_str()).map_or(0, HashMap::len);
                            let inner = guard.1.entry(font_name).or_default();
                            inner.insert(*char_code, resolved);
                            if inner.len() > prev_len {
                                guard.0 += 1;
                            }
                        });
                    }
                    resolved
                };
                let _ = window.paint_glyph(at(*x, *y), font_id, glyph_id, size, hsla(c, color));
            }
            DisplayItem::Line { x, y, width, thickness, color: c, .. } => {
                let t = (*thickness as f32 * em).max(1.0 / window.scale_factor());
                let o = at(*x, *y);
                window.paint_quad(fill(
                    Bounds { origin: point(o.x, o.y - px(t / 2.0)), size: size(px(*width as f32 * em), px(t)) },
                    hsla(c, color),
                ));
            }
            DisplayItem::Rect { x, y, width, height, color: c } => {
                window.paint_quad(fill(
                    Bounds { origin: at(*x, *y), size: size(px(*width as f32 * em), px(*height as f32 * em)) },
                    hsla(c, color),
                ));
            }
            DisplayItem::Path { x, y, commands, fill: filled, color: c } => {
                // RaTeX builds stretchy delimiters from overlapping contours
                // meant for the non-zero rule (as a canvas fills them); GPUI
                // fills even-odd by default, which cancels the overlap and
                // left `\left\|` as broken hairlines.
                let mut b = if *filled {
                    PathBuilder::fill().with_style(gpui::PathStyle::Fill(gpui::FillOptions { fill_rule: gpui::FillRule::NonZero }))
                } else {
                    PathBuilder::stroke(px(1.0))
                };
                let p = |px_: f64, py_: f64| at(*x + px_, *y + py_);
                for cmd in commands {
                    match cmd {
                        PathCommand::MoveTo { x, y } => b.move_to(p(*x, *y)),
                        PathCommand::LineTo { x, y } => b.line_to(p(*x, *y)),
                        PathCommand::CubicTo { x1, y1, x2, y2, x, y } => b.cubic_bezier_to(p(*x, *y), p(*x1, *y1), p(*x2, *y2)),
                        PathCommand::QuadTo { x1, y1, x, y } => b.curve_to(p(*x, *y), p(*x1, *y1)),
                        PathCommand::Close => b.close(),
                    }
                }
                if let Ok(path) = b.build() {
                    window.paint_path(path, hsla(c, color));
                }
            }
        }
    }
    crate::trace::end(t_paint, "formula_paint", "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_error_helpers_stay_delimiter_free() {
        assert_eq!(math_error_text("\\badcommand{x}\ny"), "\\badcommand{x}\ny");
        assert!(!math_error_text("\\bad").starts_with('$'));
        assert!(!math_error_text("\\bad").ends_with('$'));
        assert_eq!(math_error_inline_text("\\bad\ny"), "\\bad y");
        assert!(!math_error_inline_text("\\bad").contains('$'));
    }

    #[test]
    fn only_a_formula_wider_than_its_column_and_without_a_tag_scrolls() {
        let size = px(16.0);
        let long = vec!["a"; 60].join("+");
        let f = marklore_math::layout(&long, true).unwrap();
        let w = size * (f.width() as f32 * math_scale(true));
        assert!(w > px(300.0));
        assert_eq!(display_overflow(&f, size, px(300.0)), Some(w));
        assert_eq!(display_overflow(&f, size, w), None);
        assert_eq!(display_overflow(&f, size, w + px(100.0)), None);
        let tagged = marklore_math::layout(&format!("{long}\\tag{{1}}"), true).unwrap();
        assert!(tagged.tag.is_some());
        assert_eq!(display_overflow(&tagged, size, px(300.0)), None);
    }

    #[test]
    fn tagged_display_layout_handles_wide_tight_and_narrow_columns() {
        // Wide column: body stays centred, scale is 1.0, and tag sits at the right edge.
        let (bx, tx, sc) = tagged_display_layout(680.0, 220.0, 20.0, 18.0);
        assert!((sc - 1.0).abs() < 1e-4);
        assert!((bx - 230.0).abs() < 1e-4);
        assert!((tx - 660.0).abs() < 1e-4);

        // Tight column: body shifts left so at least `gap` stays before the tag.
        let (bx2, tx2, sc2) = tagged_display_layout(400.0, 340.0, 25.0, 18.0);
        assert!((sc2 - 1.0).abs() < 1e-4);
        assert!((bx2 - 17.0).abs() < 1e-4);
        assert!((tx2 - 375.0).abs() < 1e-4);
        assert!(tx2 - (bx2 + 340.0) >= 18.0 - 1e-4);

        // Narrow column: uniform shrink keeps body + gap + tag inside the column without overlap.
        let (bx3, tx3, sc3) = tagged_display_layout(320.0, 400.0, 40.0, 20.0);
        assert!((bx3 - 0.0).abs() < 1e-4);
        assert!(sc3 < 1.0 && sc3 >= 0.4);
        assert!(tx3 >= 400.0 * sc3 + 20.0 * sc3 - 1e-3);
        assert!((tx3 + 40.0 * sc3 - 320.0).abs() < 1e-2);
    }
}
