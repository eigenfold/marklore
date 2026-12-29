//! Resolves paired inline HTML marks (`<span style="color: …">`, `<mark>`,
//! `<u>`, `<ins>`, `<sub>`, `<sup>`, `<small>`, `<kbd>`, `<b>`, `<i>`, `<s>`,
//! `<del>`, `<font>`, `<code>`, `<a href>`) into GPUI rendering styles,
//! matching Electron `src/rich/markdown.js`, `src/text-colors.js`,
//! `src/editing.css`, and `src/style.css`.

use gpui::{Hsla, Rgba};
use marklore_core::htmlmark::{
    HtmlMark, Rgba8, is_href_anchor, map_dark_highlight_color, map_dark_text_color, parse_safe_style,
};

use crate::textblock::TextStyle;

const DEFAULT_MARK_LIGHT_BG: Rgba8 = Rgba8::rgb(0xf2, 0xd8, 0x78);
const DEFAULT_MARK_LIGHT_INK: Rgba8 = Rgba8::rgb(0x00, 0x00, 0x00);
const DEFAULT_MARK_DARK_BG: Rgba8 = Rgba8::rgb(0x65, 0x56, 0x28);
const DEFAULT_MARK_DARK_INK: Rgba8 = Rgba8::rgb(0xff, 0xff, 0xff);

/// Resolved visual properties for a sequence of nested `HtmlMark`s (outer to inner).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedHtmlStyle {
    pub color: Option<Hsla>,
    pub bg: Option<Hsla>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strike: Option<bool>,
    pub mono: bool,
    pub kbd: bool,
    pub size_scale: f32,
    pub y_offset_em: f32,
}

impl Default for ResolvedHtmlStyle {
    fn default() -> Self {
        Self {
            color: None,
            bg: None,
            bold: None,
            italic: None,
            underline: None,
            strike: None,
            mono: false,
            kbd: false,
            size_scale: 1.0,
            y_offset_em: 0.0,
        }
    }
}

pub fn rgba8_to_hsla(c: Rgba8) -> Hsla {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
    .into()
}

/// Keycap background and border for `<kbd>` in light and dark themes.
pub fn kbd_colors(dark: bool) -> (Hsla, Hsla) {
    let p = crate::theme::palette();
    if dark {
        (gpui::rgb(0x2d3330).into(), p.line)
    } else {
        (p.panel, p.line)
    }
}

/// Resolves outer-to-inner `marks` into text color, background, font/decoration
/// overrides, size scale, and vertical offset.
pub fn resolve_html_marks(marks: &[HtmlMark], style: &TextStyle, dark: bool) -> ResolvedHtmlStyle {
    let mut out = ResolvedHtmlStyle::default();
    if marks.is_empty() {
        return out;
    }

    let mut outer_span_color = false;
    for m in marks {
        match m.tag.as_str() {
            "b" | "strong" => out.bold = Some(true),
            "i" | "em" => out.italic = Some(true),
            "u" | "ins" => out.underline = Some(true),
            "s" | "del" => out.strike = Some(true),
            "code" => {
                out.mono = true;
                if out.bg.is_none() {
                    out.bg = Some(style.code_bg);
                }
            }
            "kbd" => {
                out.mono = true;
                out.kbd = true;
                out.size_scale *= 0.85;
            }
            "small" => {
                out.size_scale *= 0.833;
            }
            "sub" => {
                out.size_scale *= 0.75;
                out.y_offset_em += 0.20;
            }
            "sup" => {
                out.size_scale *= 0.75;
                out.y_offset_em -= 0.35;
            }
            "a" if is_href_anchor(&m.open) => {
                out.color = Some(style.link);
                out.underline = Some(true);
            }
            "mark" => {
                let safe = parse_safe_style(&m.open);
                let mut mapped_dark_ink = false;
                if let Some(bg_rgba) = safe.bg {
                    if bg_rgba.a > 0 {
                        if dark {
                            if let Some((dbg, dink)) = map_dark_highlight_color(bg_rgba) {
                                out.bg = Some(rgba8_to_hsla(dbg));
                                mapped_dark_ink = true;
                                if !outer_span_color {
                                    out.color = Some(rgba8_to_hsla(dink));
                                }
                            } else {
                                out.bg = Some(rgba8_to_hsla(bg_rgba));
                            }
                        } else {
                            out.bg = Some(rgba8_to_hsla(bg_rgba));
                        }
                    }
                } else {
                    let (bg, ink) = if dark {
                        (DEFAULT_MARK_DARK_BG, DEFAULT_MARK_DARK_INK)
                    } else {
                        (DEFAULT_MARK_LIGHT_BG, DEFAULT_MARK_LIGHT_INK)
                    };
                    out.bg = Some(rgba8_to_hsla(bg));
                    mapped_dark_ink = true;
                    if !outer_span_color {
                        out.color = Some(rgba8_to_hsla(ink));
                    }
                }
                let mut mark_safe = safe;
                mark_safe.bg = None;
                if outer_span_color || mapped_dark_ink {
                    mark_safe.color = None;
                }
                apply_safe_text_decor(&mark_safe, &mut out, dark, false, &mut outer_span_color);
                continue;
            }
            _ => {}
        }

        let safe = parse_safe_style(&m.open);
        let is_span = m.tag == "span";
        apply_safe_text_decor(&safe, &mut out, dark, is_span, &mut outer_span_color);
    }

    out.size_scale = out.size_scale.max(0.55);
    out
}

fn apply_safe_text_decor(
    safe: &marklore_core::htmlmark::SafeStyle,
    out: &mut ResolvedHtmlStyle,
    dark: bool,
    is_span: bool,
    outer_span_color: &mut bool,
) {
    if safe.color_inherit {
        // Explicit `color: inherit` leaves current inherited color unchanged.
    } else if let Some(c) = safe.color {
        let mapped = if is_span && dark {
            map_dark_text_color(c).unwrap_or(c)
        } else {
            c
        };
        out.color = Some(rgba8_to_hsla(mapped));
        if is_span {
            *outer_span_color = true;
        }
    }
    if let Some(bg) = safe.bg {
        if bg.a > 0 {
            out.bg = Some(rgba8_to_hsla(bg));
        }
    }
    if let Some(b) = safe.bold {
        out.bold = Some(b);
    }
    if let Some(i) = safe.italic {
        out.italic = Some(i);
    }
    if let Some(u) = safe.underline {
        out.underline = Some(u);
    }
    if let Some(s) = safe.strike {
        out.strike = Some(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontStyle, FontWeight, font, px, rgb};

    fn test_style() -> TextStyle {
        let mut f = font("Microsoft YaHei");
        f.weight = FontWeight::NORMAL;
        f.style = FontStyle::Normal;
        TextStyle {
            font: f.clone(),
            mono: f,
            size: px(16.0),
            color: rgb(0x242424).into(),
            muted: rgb(0x68716e).into(),
            link: rgb(0x246d5d).into(),
            code_bg: rgb(0xe5e4e0).into(),
            caret: rgb(0x246d5d).into(),
            selection: rgb(0x246d5d).into(),
            line_height: 1.8,
            cjk: "Microsoft YaHei".into(),
            dpr: 1.0,
            page_scale: 1.0,
        }
    }

    fn mk(tag: &str, open: &str) -> HtmlMark {
        HtmlMark {
            tag: tag.into(),
            open: open.into(),
            close: format!("</{tag}>"),
        }
    }

    #[test]
    fn resolves_all_inline_html_tag_kinds_in_light_and_dark() {
        let s = test_style();

        // Span palette color maps in dark mode
        let r_light = resolve_html_marks(&[mk("span", r#"<span style="color: #b23c36">"#)], &s, false);
        let r_dark = resolve_html_marks(&[mk("span", r#"<span style="color: #b23c36">"#)], &s, true);
        assert_eq!(r_light.color, Some(rgba8_to_hsla(Rgba8::rgb(0xb2, 0x3c, 0x36))));
        assert_eq!(r_dark.color, Some(rgba8_to_hsla(Rgba8::rgb(0xee, 0x99, 0x91))));

        // Outer span color inherited over inner mark (`.prose span[style^="color"] mark`)
        let r_outer = resolve_html_marks(
            &[
                mk("span", r#"<span style="color: #b23c36">"#),
                mk("mark", r#"<mark style="background-color: #f2d878; color: #000000">"#),
            ],
            &s,
            false,
        );
        assert_eq!(r_outer.color, Some(rgba8_to_hsla(Rgba8::rgb(0xb2, 0x3c, 0x36))));
        assert_eq!(r_outer.bg, Some(rgba8_to_hsla(Rgba8::rgb(0xf2, 0xd8, 0x78))));

        // Dark mode maps styled <mark> background and ink
        let r_mark_dark = resolve_html_marks(
            &[mk("mark", r#"<mark style="background-color: #bddcee; color: #000000">"#)],
            &s,
            true,
        );
        assert_eq!(r_mark_dark.bg, Some(rgba8_to_hsla(Rgba8::rgb(0x34, 0x53, 0x69))));
        assert_eq!(r_mark_dark.color, Some(rgba8_to_hsla(Rgba8::rgb(0xff, 0xff, 0xff))));

        // Sub, sup, small, kbd
        let sub = resolve_html_marks(&[mk("sub", "<sub>")], &s, false);
        assert!((sub.size_scale - 0.75).abs() < 0.01);
        assert!(sub.y_offset_em > 0.0);

        let sup = resolve_html_marks(&[mk("sup", "<sup>")], &s, false);
        assert!((sup.size_scale - 0.75).abs() < 0.01);
        assert!(sup.y_offset_em < 0.0);

        let kbd = resolve_html_marks(&[mk("kbd", "<kbd>")], &s, false);
        assert!(kbd.mono && kbd.kbd && kbd.size_scale < 1.0);

        let small = resolve_html_marks(&[mk("small", "<small>")], &s, false);
        assert!(small.size_scale < 0.9);

        let u_ins = resolve_html_marks(&[mk("u", "<u>"), mk("s", "<s>")], &s, false);
        assert_eq!(u_ins.underline, Some(true));
        assert_eq!(u_ins.strike, Some(true));

        let href = resolve_html_marks(&[mk("a", r#"<a href="https://example.com">"#)], &s, false);
        assert_eq!(href.color, Some(s.link));
        assert_eq!(href.underline, Some(true));
    }
}
