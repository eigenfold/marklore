//! Formula layout (ARCHITECTURE.md L4): RaTeX parses and lays out TeX; this crate adds
//! Marklore's own reading of it, so a formula looks the same as in the
//! Electron version.

pub use ratex_types::color::Color;
pub use ratex_types::display_item::{DisplayItem, DisplayList};
pub use ratex_types::path_command::PathCommand;

use ratex_layout::layout_box::{BoxContent, LayoutBox};
use ratex_layout::{LayoutOptions, layout as ratex_layout, to_display_list};
use ratex_types::math_style::MathStyle;

/// KaTeX's upstream stylesheet default (`1.21em`), kept for reference.
#[allow(dead_code)]
pub const KATEX_SCALE: f32 = 1.21;

/// Optical math scale factors matching Source Serif 4 (`x/em = 0.453..0.471`)
/// and Noto Serif SC (`0.938em`), plus sans/book fallbacks.
pub const MATH_SCALE_SERIF_INLINE: f32 = 0.96;
pub const MATH_SCALE_SERIF_DISPLAY: f32 = 1.06;
pub const MATH_SCALE_SANS_INLINE: f32 = 1.05;
pub const MATH_SCALE_SANS_DISPLAY: f32 = 1.12;

/// Returns the math em scale relative to body text size for `(serif, display)`.
pub const fn scale(serif: bool, display: bool) -> f32 {
    match (serif, display) {
        (true, false) => MATH_SCALE_SERIF_INLINE,
        (true, true) => MATH_SCALE_SERIF_DISPLAY,
        (false, false) => MATH_SCALE_SANS_INLINE,
        (false, true) => MATH_SCALE_SANS_DISPLAY,
    }
}

/// Marklore reads `align`, `equation` and `gather` (starred or not) as
/// `aligned`, as `src/markdown.js` `typeset` does, and `multline` (starred or
/// not) as `gathered`, so notes written for other tools still render.
pub fn normalise(tex: &str) -> String {
    let mut out = String::with_capacity(tex.len());
    let mut rest = tex;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let mut replaced = false;
        for cmd in ["\\begin{", "\\end{"] {
            if let Some(after) = tail.strip_prefix(cmd) {
                for (env, target) in [
                    ("align*", "aligned}"),
                    ("align", "aligned}"),
                    ("equation*", "aligned}"),
                    ("equation", "aligned}"),
                    ("gather*", "aligned}"),
                    ("gather", "aligned}"),
                    ("multline*", "gathered}"),
                    ("multline", "gathered}"),
                ] {
                    if let Some(after_env) = after.strip_prefix(env) {
                        if let Some(after_close) = after_env.strip_prefix('}') {
                            out.push_str(cmd);
                            out.push_str(target);
                            rest = after_close;
                            replaced = true;
                        }
                        break;
                    }
                }
            }
            if replaced {
                break;
            }
        }
        if !replaced {
            // Keep the backslash and the character after it (so `\\` stays a pair).
            let mut chars = tail.char_indices();
            chars.next();
            let next = chars.next().map(|(i, c)| i + c.len_utf8()).unwrap_or(tail.len());
            out.push_str(&tail[..next]);
            rest = &tail[next..];
        }
    }
    out.push_str(rest);
    out
}

/// A laid-out formula. Units are em of the formula's own size (body size ×
/// [`KATEX_SCALE`]); `y` of items is measured down from the top, and the
/// baseline is at `height`. Display formulas with `\tag{…}` keep the tag's
/// display list separate so callers can place it on the right edge.
#[derive(Debug, Clone)]
pub struct Formula {
    pub list: DisplayList,
    pub tag: Option<DisplayList>,
}

/// Minimum horizontal gap (in formula ems) between a display formula body and
/// its right-hand `\tag{…}`, matching RaTeX's array tag column gap.
pub fn tag_gap_em(tag: &DisplayList) -> f64 {
    if tag.width > 2.0 { 1.0 } else { 1.1 }
}

fn push_plain_text(list: &DisplayList, out: &mut String) {
    for item in &list.items {
        let DisplayItem::GlyphPath { char_code, .. } = item else {
            continue;
        };
        let Some(ch) = char::from_u32(*char_code) else {
            continue;
        };
        if ch.is_control() || ch == '\u{200B}' || ('\u{E000}'..='\u{F8FF}').contains(&ch) {
            continue;
        }
        let ch = if ch == '\u{00A0}' { ' ' } else { ch };
        if ch == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        out.push(ch);
    }
}

/// Tight vertical ink bounds `(top, bottom)` in formula ems (down from the
/// display list top), trimming outer TeX strut/operator padding while
/// preserving all visible glyphs, lines, rects, and paths.
pub fn list_vertical_ink_bounds(list: &DisplayList) -> (f64, f64) {
    let total = (list.height + list.depth).max(0.0);
    if list.items.is_empty() || total <= 0.0 {
        return (0.0, total);
    }
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut span = |a: f64, b: f64| {
        min_y = min_y.min(a.min(b));
        max_y = max_y.max(a.max(b));
    };
    for item in &list.items {
        match item {
            DisplayItem::GlyphPath { y, scale, font, char_code, .. } => {
                let (asc, desc) = glyph_vertical_extents(font, *char_code);
                span(*y - asc * *scale, *y + desc * *scale);
            }
            DisplayItem::Line { y, thickness, .. } => {
                let half = thickness * 0.5;
                span(*y - half, *y + half);
            }
            DisplayItem::Rect { y, height, .. } => {
                span(*y, *y + *height);
            }
            DisplayItem::Path { y, commands, .. } => {
                let mut p_min = f64::INFINITY;
                let mut p_max = f64::NEG_INFINITY;
                for cmd in commands {
                    match cmd {
                        PathCommand::MoveTo { y: py, .. } | PathCommand::LineTo { y: py, .. } => {
                            p_min = p_min.min(*py);
                            p_max = p_max.max(*py);
                        }
                        PathCommand::CubicTo { y1, y2, y: py, .. } => {
                            p_min = p_min.min(*y1).min(*y2).min(*py);
                            p_max = p_max.max(*y1).max(*y2).max(*py);
                        }
                        PathCommand::QuadTo { y1, y: py, .. } => {
                            p_min = p_min.min(*y1).min(*py);
                            p_max = p_max.max(*y1).max(*py);
                        }
                        PathCommand::Close => {}
                    }
                }
                if p_min.is_finite() {
                    span(*y + p_min, *y + p_max);
                }
            }
        }
    }
    if !min_y.is_finite() || max_y <= min_y {
        return (0.0, total);
    }
    let top = min_y.clamp(0.0, total);
    let bot = max_y.clamp(top, total);
    if bot <= top { (0.0, total) } else { (top, bot) }
}

impl Formula {
    pub fn width(&self) -> f64 {
        self.list.width
    }
    pub fn height(&self) -> f64 {
        self.list.height
    }
    pub fn depth(&self) -> f64 {
        self.list.depth
    }

    /// Flattens laid-out glyphs into readable plain text for PDF bookmarks and
    /// accessibility labels (matching Electron's `.katex-html` text).
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        push_plain_text(&self.list, &mut out);
        if let Some(tag) = &self.tag {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            push_plain_text(tag, &mut out);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out
    }

    /// Tight vertical ink bounds `(top, bottom)` in formula ems (down from the
    /// display list top), trimming outer TeX strut/operator padding while
    /// preserving all visible glyphs, lines, rects, and paths.
    pub fn vertical_ink_bounds(&self) -> (f64, f64) {
        list_vertical_ink_bounds(&self.list)
    }
}

/// Conservative per-glyph `(ascent, descent)` in units of the glyph's `scale`
/// for KaTeX fonts so tight ink framing trims empty box padding without clipping.
fn glyph_vertical_extents(font: &str, char_code: u32) -> (f64, f64) {
    if font.starts_with("CJK") || font.starts_with("Emoji") {
        return (0.85, 0.12);
    }
    if font.starts_with("Size") {
        return (0.90, 0.50);
    }
    match char::from_u32(char_code) {
        Some('a' | 'c' | 'e' | 'm' | 'n' | 'o' | 'r' | 's' | 'u' | 'v' | 'w' | 'x' | 'z') => (0.47, 0.02),
        Some('g' | 'p' | 'q' | 'y') => (0.47, 0.22),
        Some('α' | 'ι' | 'κ' | 'ν' | 'π' | 'σ' | 'τ' | 'υ' | 'ω' | 'ϵ' | 'ε' | 'ϑ') => (0.47, 0.02),
        Some('β' | 'γ' | 'ζ' | 'η' | 'μ' | 'ξ' | 'ρ' | 'φ' | 'χ' | 'ψ' | 'ϕ') => (0.71, 0.22),
        Some('b' | 'd' | 'h' | 'i' | 'k' | 'l' | 't' | 'A'..='Z' | '0'..='9') => (0.71, 0.02),
        Some('f' | 'j' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '⟨' | '⟩' | '‖' | '/') => (0.75, 0.25),
        Some('.' | ',') => (0.18, 0.20),
        Some('=' | '+' | '-' | '−' | '<' | '>' | '≤' | '≥' | '≠' | '∈' | '→' | '⋅' | '·' | '×') => (0.58, 0.08),
        _ => (0.72, 0.22),
    }
}

fn shift_item(item: &mut DisplayItem, dx: f64, dy: f64) {
    match item {
        DisplayItem::GlyphPath { x, y, .. }
        | DisplayItem::Line { x, y, .. }
        | DisplayItem::Rect { x, y, .. }
        | DisplayItem::Path { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
    }
}

fn find_tagged_array_mut(root: &mut LayoutBox) -> Option<&mut LayoutBox> {
    fn has_tags(b: &LayoutBox) -> bool {
        matches!(
            &b.content,
            BoxContent::Array { tag_col_width, row_tags, .. }
                if *tag_col_width > 0.0 && row_tags.iter().any(Option::is_some)
        )
    }

    if has_tags(root) {
        return Some(root);
    }
    if let BoxContent::HBox(children) = &mut root.content {
        return children.iter_mut().find(|child| has_tags(child));
    }
    None
}

fn extract_array_tags(root: &mut LayoutBox) -> Option<DisplayList> {
    let root_height = root.height;
    let root_depth = root.depth;
    let in_hbox = matches!(&root.content, BoxContent::HBox(_));
    let array_box = find_tagged_array_mut(root)?;

    let (
        saved_tag_col_width,
        removed_w,
        tag_items,
        min_top,
        max_bot,
        new_array_width,
    ) = match &mut array_box.content {
        BoxContent::Array {
            row_heights,
            row_depths,
            offset,
            array_inner_width,
            tag_gap_em,
            tag_col_width,
            row_tags,
            ..
        } => {
            let saved_tag_col_width = *tag_col_width;
            let removed_w = *tag_gap_em + *tag_col_width;
            let mut cur_y = root_height - *offset;
            let mut tag_items = Vec::new();
            let mut min_top = f64::INFINITY;
            let mut max_bot = f64::NEG_INFINITY;

            for (r, tag_slot) in row_tags.iter_mut().enumerate() {
                let rh = row_heights.get(r).copied().unwrap_or(0.0);
                let rd = row_depths.get(r).copied().unwrap_or(0.0);
                cur_y += rh;
                if let Some(tb) = tag_slot.take() {
                    let mut dl = to_display_list(&tb);
                    let dx = saved_tag_col_width - tb.width;
                    let dy = cur_y - dl.height;
                    min_top = min_top.min(cur_y - dl.height);
                    max_bot = max_bot.max(cur_y + dl.depth);
                    for item in &mut dl.items {
                        shift_item(item, dx, dy);
                    }
                    tag_items.extend(dl.items);
                }
                cur_y += rd;
            }

            *tag_gap_em = 0.0;
            *tag_col_width = 0.0;
            (
                saved_tag_col_width,
                removed_w,
                tag_items,
                min_top,
                max_bot,
                *array_inner_width,
            )
        }
        _ => return None,
    };

    array_box.width = new_array_width;
    if in_hbox {
        root.width = (root.width - removed_w).max(0.0);
    }

    if tag_items.is_empty() {
        return None;
    }

    let mut tag_items = tag_items;
    let mut tag_height = root_height;
    let mut tag_depth = root_depth;
    let extra_top = if min_top.is_finite() && min_top < 0.0 {
        let extra = -min_top;
        tag_height += extra;
        for item in &mut tag_items {
            shift_item(item, 0.0, extra);
        }
        extra
    } else {
        0.0
    };
    if max_bot.is_finite() {
        let shifted_max_bot = max_bot + extra_top;
        if shifted_max_bot > tag_height + tag_depth {
            tag_depth = shifted_max_bot - tag_height;
        }
    }

    Some(DisplayList {
        items: tag_items,
        width: saved_tag_col_width,
        height: tag_height,
        depth: tag_depth,
    })
}

/// Lays out `tex` (already without its `$` delimiters) in display or inline
/// style. Errors are RaTeX's parse messages; the caller shows the source.
pub fn layout(tex: &str, display: bool) -> Result<Formula, String> {
    let source = normalise(tex);
    let mut nodes = ratex_parser::parse(&source).map_err(|e| e.to_string())?;
    let mut tag_nodes: Option<Vec<ratex_parser::ParseNode>> = None;
    if display {
        nodes.retain_mut(|node| {
            if let ratex_parser::ParseNode::Tag { tag, .. } = node {
                let taken = std::mem::take(tag);
                if !taken.is_empty() {
                    tag_nodes = Some(taken);
                }
                false
            } else {
                true
            }
        });
    }
    let style = if display { MathStyle::Display } else { MathStyle::Text };
    let options = LayoutOptions::default().with_style(style);
    let mut boxed = ratex_layout(&nodes, &options);
    let tag = if let Some(tn) = tag_nodes {
        let tag_opts = LayoutOptions::default().with_style(MathStyle::Text);
        let tag_boxed = ratex_layout(&tn, &tag_opts);
        Some(to_display_list(&tag_boxed))
    } else if display {
        extract_array_tags(&mut boxed)
    } else {
        None
    };
    Ok(Formula { list: to_display_list(&boxed), tag })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_like_marklore() {
        assert_eq!(normalise(r"\begin{align*}a&=b\end{align*}"), r"\begin{aligned}a&=b\end{aligned}");
        assert_eq!(normalise(r"\begin{gather}x\\y\end{gather}"), r"\begin{aligned}x\\y\end{aligned}");
        assert_eq!(normalise(r"\begin{aligned}x\end{aligned}"), r"\begin{aligned}x\end{aligned}");
        assert_eq!(normalise(r"\begin{multline}a+b\\c+d\end{multline}"), r"\begin{gathered}a+b\\c+d\end{gathered}");
        assert_eq!(normalise(r"\begin{multline*}a+b\\c+d\end{multline*}"), r"\begin{gathered}a+b\\c+d\end{gathered}");
        assert_eq!(normalise(r"\begin{alignat}{2}x\end{alignat}"), r"\begin{alignat}{2}x\end{alignat}");
        assert_eq!(normalise(r"a\\b \text{中文}"), r"a\\b \text{中文}");
    }

    #[test]
    fn lays_out_inline_and_display() {
        let inline = layout(r"f(x)=x^2", false).unwrap();
        assert!(inline.width() > 1.0 && inline.height() > 0.5);
        let display = layout(r"\int_0^1 x^2\,dx = \frac{1}{3}", true).unwrap();
        assert!(display.height() > inline.height());
        assert!(layout(r"\frac{1}", false).is_err());
    }

    #[test]
    fn cjk_in_text_lays_out() {
        let f = layout(r"\text{中文}x", false).unwrap();
        assert!(f.list.items.len() >= 3);
    }

    #[test]
    fn scale_matches_electron_math_spec() {
        assert!((scale(true, false) - 0.96).abs() < 1e-6);
        assert!((scale(true, true) - 1.06).abs() < 1e-6);
        assert!((scale(false, false) - 1.05).abs() < 1e-6);
        assert!((scale(false, true) - 1.12).abs() < 1e-6);
    }

    #[test]
    fn vertical_ink_bounds_trims_outer_box_within_total_height() {
        for tex in [
            r"f(y) \ge f(x) + \langle \nabla f(x), y - x \rangle",
            r"x_{k+1} = x_k - \frac{1}{L} \nabla f(x_k)",
            r"F(x) = \frac{1}{n}\sum_{i=1}^{n} f_i(x) + \lambda \|x\|_1",
            r"\begin{aligned} a &= b \\ c &= d \end{aligned}",
        ] {
            let f = layout(tex, true).unwrap();
            let total = f.height() + f.depth();
            let (top, bot) = f.vertical_ink_bounds();
            assert!(top >= 0.0 && top < bot && bot <= total + 1e-9, "{tex}: ({top}, {bot}) vs {total}");
        }
        let sum = layout(r"\sum_{i=1}^n x_i", true).unwrap();
        let (top, bot) = sum.vertical_ink_bounds();
        assert!(bot - top < sum.height() + sum.depth());
    }

    #[test]
    fn plain_text_flattens_formula_glyphs_to_unicode() {
        assert_eq!(layout(r"\mathcal{F}\{f\}(\omega)", false).unwrap().plain_text(), "F{f}(ω)");
        assert_eq!(layout(r"e^{i\pi}+1=0", false).unwrap().plain_text(), "eiπ+1=0");
        assert_eq!(layout(r"\alpha + \beta", false).unwrap().plain_text(), "α+β");
        let text_f = layout(r"\text{傅里叶} f(x)", false).unwrap().plain_text();
        assert!(text_f.contains("傅里叶") && text_f.contains("f(x)"), "got {text_f:?}");
        assert!(!text_f.contains(r"\text"), "got {text_f:?}");
        let frac = layout(r"\frac{1}{2}", false).unwrap().plain_text();
        assert!(frac.contains('1') && frac.contains('2') && !frac.contains(r"\frac"), "got {frac:?}");
        let spaced = layout(r"\text{foo bar} + \alpha", false).unwrap().plain_text();
        assert!(spaced.contains("foo") && spaced.contains("bar") && spaced.contains('α'), "got {spaced:?}");
    }

    fn list_text(list: &DisplayList) -> String {
        let mut s = String::new();
        push_plain_text(list, &mut s);
        s
    }

    fn item_y_range(list: &DisplayList) -> (f64, f64) {
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for item in &list.items {
            if let DisplayItem::GlyphPath { y, .. } = item {
                min_y = min_y.min(*y);
                max_y = max_y.max(*y);
            }
        }
        (min_y, max_y)
    }

    #[test]
    fn display_tags_are_extracted_across_all_display_environments() {
        // Single-line \tag{1} and \tag*{...}.
        let f = layout(r"\hat{f}(\omega) = \int_{-\infty}^{\infty} f(t) e^{-i \omega t} \, dt \tag{1}", true).unwrap();
        let tag = f.tag.as_ref().expect("display formula should extract \\tag{1}");
        assert_eq!(list_text(tag), "(1)");
        assert!(!list_text(&f.list).ends_with("(1)"));
        assert!(f.plain_text().ends_with("(1)"), "plain_text={:?}", f.plain_text());

        let starred = layout(r"x = 1 \tag*{Eq. A}", true).unwrap();
        let starred_text = list_text(starred.tag.as_ref().unwrap());
        assert!(!starred_text.contains('(') && starred_text.contains("Eq"));

        let inline = layout(r"x = 1 \tag{1}", false).unwrap();
        assert!(inline.tag.is_none());

        // align, align*, aligned, gather, gather*, multline, multline*, equation, equation*
        for (tex, expected_tag) in [
            (
                "\\begin{align}\n\\int_{-\\infty}^{\\infty} |f(t)|^2 \\, dt &= \\frac{1}{2\\pi} \\int_{-\\infty}^{\\infty} |\\hat{f}(\\omega)|^2 \\, d\\omega \\tag{2} \\\\\n\\|f\\|_2^2 &= \\frac{1}{2\\pi} \\|\\hat{f}\\|_2^2\n\\end{align}",
                "(2)",
            ),
            (r"\begin{align*}a &= b \tag{3} \\ c &= d\end{align*}", "(3)"),
            (r"\begin{aligned}a &= b \\ c &= d \tag*{S1}\end{aligned}", "S1"),
            (r"\begin{gather}x = 1 \tag{4} \\ y = 2\end{gather}", "(4)"),
            (r"\begin{gather*}x = 1 \\ y = 2 \tag{4b}\end{gather*}", "(4b)"),
            (r"\begin{multline}a + b \\ c + d \tag{5}\end{multline}", "(5)"),
            (r"\begin{multline*}a + b \\ c + d \tag*{M}\end{multline*}", "M"),
            (r"\begin{equation}E = mc^2 \tag{6}\end{equation}", "(6)"),
            (r"\begin{equation*}E = mc^2 \tag*{Eq.}\end{equation*}", "Eq."),
        ] {
            let laid = layout(tex, true).unwrap_or_else(|e| panic!("{tex}: {e}"));
            let tag = laid.tag.as_ref().unwrap_or_else(|| panic!("missing extracted tag for {tex}"));
            assert_eq!(list_text(tag), expected_tag, "tag mismatch for {tex}");
            assert!(!list_text(&laid.list).contains(expected_tag), "body leaked tag for {tex}");
            assert!(laid.plain_text().contains(expected_tag), "plain_text missing tag for {tex}");
        }

        // Untagged environment keeps tag = None.
        let untagged = layout(r"\begin{align}a &= b \\ c &= d\end{align}", true).unwrap();
        assert!(untagged.tag.is_none());

        // Multi-row tags sit on their respective row baselines (row 2 y > row 1 y).
        let multi = layout(r"\begin{align}a &= \frac{1}{2} \tag{10} \\ b &= 3 \tag{11}\end{align}", true).unwrap();
        let multi_tag = multi.tag.as_ref().unwrap();
        assert_eq!(list_text(multi_tag), "(10)(11)");
        let (y_min, y_max) = item_y_range(multi_tag);
        assert!(y_max - y_min > 1.0, "multi-row tags should be vertically separated: ({y_min}, {y_max})");

        // alignat auto-numbering + \nonumber.
        let auto = layout(r"\begin{alignat}{2}a &= b & c &= d \\ e &= f & g &= h \nonumber \\ i &= j & k &= l\end{alignat}", true).unwrap();
        let auto_tag = auto.tag.as_ref().expect("alignat should extract auto-numbered tags");
        assert_eq!(list_text(auto_tag), "(1)(2)");
    }
}
