//! Opt-in image caption layout and painting (`![alt](src "caption")` / `<img title="...">`).
//! Uses the note reading typeface (`style.font`), 0.88x body size, 1.5 line height,
//! muted colour, 8 px gap below the image, and never falls back to `alt`.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Hsla, Pixels, Point, TextAlign, TextRun, Window, WrappedLine, canvas,
    fill, point, px, size,
};
use marklore_core::images::ImageAlign;
use marklore_core::rawview::Align;

use crate::textblock::TextStyle;

pub(crate) const CAPTION_GAP_PX: f32 = 8.0;
pub(crate) const CAPTION_SCALE: f32 = 0.88;
pub(crate) const CAPTION_LINE_HEIGHT: f32 = 1.5;
pub(crate) const CAPTION_MIN_WRAP_PX: f32 = 240.0;

pub(crate) struct CaptionLayout {
    pub text: String,
    pub lines: Vec<WrappedLine>,
    pub line_height: Pixels,
    pub width: f32,
    pub height: f32,
    pub align: TextAlign,
}

impl CaptionLayout {
    pub(crate) fn approx_bytes(&self) -> usize {
        self.text.len() + self.lines.len() * 128 + std::mem::size_of::<Self>()
    }
}

pub(crate) fn normalize_caption(title: Option<&str>) -> Option<String> {
    let raw = title?;
    let mut out = String::with_capacity(raw.len());
    let mut prev_cr = false;
    for ch in raw.chars() {
        match ch {
            '\r' => {
                out.push(' ');
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    out.push(' ');
                }
                prev_cr = false;
            }
            _ => {
                prev_cr = false;
                out.push(ch);
            }
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn lone_caption_wrap_width(image_w: f32, col_w: f32) -> f32 {
    let col = col_w.max(0.0);
    let min_w = CAPTION_MIN_WRAP_PX.min(col);
    image_w.clamp(min_w, col)
}

pub(crate) fn image_align_to_text_align(align: ImageAlign) -> TextAlign {
    match align {
        ImageAlign::Left => TextAlign::Left,
        ImageAlign::Center => TextAlign::Center,
        ImageAlign::Right => TextAlign::Right,
    }
}

pub(crate) fn html_align_to_text_align(align: Align) -> TextAlign {
    match align {
        Align::Left => TextAlign::Left,
        Align::Right => TextAlign::Right,
        Align::Center | Align::None => TextAlign::Center,
    }
}

pub(crate) fn caption_box_x(img_x: f32, img_w: f32, cap_w: f32, col_w: f32, align: TextAlign) -> f32 {
    let max_x = (col_w - cap_w).max(0.0);
    match align {
        TextAlign::Left => img_x.clamp(0.0, max_x),
        TextAlign::Right => (img_x + img_w - cap_w).clamp(0.0, max_x),
        TextAlign::Center => (img_x + (img_w - cap_w) / 2.0).clamp(0.0, max_x),
    }
}

pub(crate) fn caption_bounds_in_block(
    origin: Point<Pixels>,
    img_x: Pixels,
    img_w: Pixels,
    img_top: Pixels,
    img_h: Pixels,
    col_w: Pixels,
    cap: &CaptionLayout,
) -> Bounds<Pixels> {
    let rel_x = caption_box_x(
        f32::from(img_x),
        f32::from(img_w),
        cap.width,
        f32::from(col_w),
        cap.align,
    );
    Bounds {
        origin: point(origin.x + px(rel_x), origin.y + img_top + img_h + px(CAPTION_GAP_PX)),
        size: size(px(cap.width), px(cap.height)),
    }
}

pub(crate) fn build_caption(
    title: Option<&str>,
    wrap_w: f32,
    align: TextAlign,
    style: &TextStyle,
    window: &Window,
) -> Option<CaptionLayout> {
    let text = normalize_caption(title)?;
    if wrap_w <= 1.0 {
        return None;
    }
    let font_size = px(f32::from(style.size) * CAPTION_SCALE);
    let line_height = px(f32::from(font_size) * CAPTION_LINE_HEIGHT);
    let run = TextRun {
        len: text.len(),
        font: style.font.clone(),
        color: style.muted,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let lines: Vec<WrappedLine> = window
        .text_system()
        .shape_text(text.clone().into(), font_size, &[run], Some(px(wrap_w)), None)
        .ok()?
        .into_iter()
        .collect();
    if lines.is_empty() {
        return None;
    }
    let height: f32 = lines
        .iter()
        .map(|l| f32::from(l.size(line_height).height))
        .sum();
    Some(CaptionLayout {
        text,
        lines,
        line_height,
        width: wrap_w,
        height: height.max(f32::from(line_height)),
        align,
    })
}

pub(crate) fn paint_caption(cap: &CaptionLayout, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let mut y = origin.y;
    for line in &cap.lines {
        let _ = line.paint(point(origin.x, y), cap.line_height, cap.align, None, window, cx);
        y += line.size(cap.line_height).height;
    }
}

/// `wash` is what a found text puts behind the caption.
pub(crate) fn render_caption_canvas(cap: CaptionLayout, wash: Option<Hsla>) -> AnyElement {
    let w = px(cap.width);
    let h = px(cap.height);
    let cap = Rc::new(cap);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            if let Some(wash) = wash {
                window.paint_quad(fill(bounds, wash));
            }
            paint_caption(&cap, bounds.origin, window, cx);
        },
    )
    .w(w)
    .h(h)
    .mt(px(CAPTION_GAP_PX))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_wrap_width_clamps_between_240_and_column() {
        assert_eq!(lone_caption_wrap_width(120.0, 680.0), 240.0);
        assert_eq!(lone_caption_wrap_width(400.0, 680.0), 400.0);
        assert_eq!(lone_caption_wrap_width(800.0, 680.0), 680.0);
        assert_eq!(lone_caption_wrap_width(120.0, 180.0), 180.0);
        assert_eq!(lone_caption_wrap_width(220.0, 180.0), 180.0);
    }

    #[test]
    fn normalize_caption_strips_newlines_and_ignores_blank() {
        assert_eq!(normalize_caption(None), None);
        assert_eq!(normalize_caption(Some("   \r\n\t  ")), None);
        assert_eq!(normalize_caption(Some("  图一\r\n说明  ")), Some("图一 说明".to_string()));
        assert_eq!(normalize_caption(Some("a\nb")), Some("a b".to_string()));
    }

    #[test]
    fn alignment_and_box_x_stay_inside_column() {
        assert_eq!(image_align_to_text_align(ImageAlign::Left), TextAlign::Left);
        assert_eq!(image_align_to_text_align(ImageAlign::Center), TextAlign::Center);
        assert_eq!(image_align_to_text_align(ImageAlign::Right), TextAlign::Right);
        assert_eq!(html_align_to_text_align(Align::None), TextAlign::Center);
        assert_eq!(caption_box_x(280.0, 120.0, 240.0, 680.0, TextAlign::Center), 220.0);
        assert_eq!(caption_box_x(0.0, 120.0, 240.0, 680.0, TextAlign::Left), 0.0);
        assert_eq!(caption_box_x(560.0, 120.0, 240.0, 680.0, TextAlign::Right), 440.0);
    }
}
