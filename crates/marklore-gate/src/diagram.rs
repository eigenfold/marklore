//! Mermaid diagrams (a fenced code block whose language is `mermaid`), drawn
//! by Ondine (`vendor/ondine-compiler`) with Electron's options
//! (`src/diagrams.js`) and colours (`src/diagrams.css`), and sized as a
//! figure (DESIGN.md §2). This module is the part without GPUI: which blocks
//! are diagrams, the compile options, the theme's colours written into the
//! SVG (usvg reads no CSS custom properties), the sizing rule and the cache
//! keys. Drawing, the cache and the viewer are in `diagram_view.rs`.

use std::collections::HashMap;

/// Electron's limit (`src/diagrams.js`) and Ondine's `limit` option, in
/// UTF-16 units of the diagram's source.
pub const LIMIT: usize = 50_000;
/// Electron's message for a source over the limit.
pub const TOO_LONG: &str = "图表超过 50,000 字符，请缩小后查看"; // i18n-key
/// Electron shows at most this many UTF-16 units of an error message.
const MESSAGE_UNITS: usize = 300;
/// The font labels are drawn in (`--ondine-font: var(--font-ui)` in
/// Electron): the gate's interface fonts (DESIGN.md §4), Microsoft YaHei
/// first: usvg draws a whole label in the first family it finds and sends
/// characters that family lacks to any font that has them (DengXian for
/// Chinese after Segoe UI), not to the next family in the list.
pub const UI_FONT_STACK: &str = "'Microsoft YaHei', 'PingFang SC', 'Segoe UI', sans-serif";
/// `--ondine-stroke` and `--ondine-radius` (`src/diagrams.css`), in px.
pub const STROKE_PX: f32 = 1.25;
pub const RADIUS_PX: f32 = 4.0;
/// Ondine's `fontSize` as a share of the note's body size (DESIGN.md §2).
pub const FONT_SHARE: f32 = 0.8;
/// DESIGN.md §2: the frame is at most this tall, and this share of the
/// viewport.
pub const CAP_PX: f32 = 480.0;
pub const CAP_SHARE: f32 = 0.6;
/// The smallest scale a diagram is drawn at in the note, and the smallest
/// size its text may reach on screen.
pub const MIN_SCALE: f32 = 0.8;
pub const MIN_TEXT_PX: f32 = 10.0;
/// The fade at the bottom (or right) edge of a clipped frame.
pub const FADE_PX: f32 = 32.0;

/// The diagram's source when `raw` (a raw code block's Markdown) is a fenced
/// block whose info string starts with `mermaid` as a word (Electron:
/// `/^mermaid\b/i.test(tok.info.trim())`).
pub fn mermaid_source(raw: &str) -> Option<String> {
    let block = marklore_core::codeblock::parse(raw)?;
    is_diagram(&block).then_some(block.text)
}

/// Whether the text of `block` is a diagram's.
pub fn is_diagram(block: &marklore_core::codeblock::CodeBlock) -> bool {
    !block.markup.is_empty() && is_mermaid_info(&block.params)
}

/// A cheap test before parsing: the first line holds `mermaid`.
pub fn may_be_mermaid(raw: &str) -> bool {
    let first = raw.lines().next().unwrap_or("");
    first.len() < 200 && first.to_ascii_lowercase().contains("mermaid")
}

pub fn is_mermaid_info(info: &str) -> bool {
    let info = info.trim();
    let head = info.get(..7).unwrap_or("");
    head.eq_ignore_ascii_case("mermaid")
        && !info[7..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Ondine's options as Electron passes them, plus the figure sizing ones
/// (DESIGN.md §2): no links or images, the font at 0.8 of the note's, the
/// natural size, laid out for the column.
pub fn options_json(font_px: f32, max_width: f32, id_prefix: &str) -> String {
    format!(
        "{{\"autoDirection\":false,\"limit\":{LIMIT},\"idPrefix\":\"{}\",\"links\":false,\"images\":false,\"fontSize\":{},\"responsive\":false,\"maxWidth\":{}}}",
        id_prefix.replace(['"', '\\'], ""),
        num(font_px),
        num(max_width.max(1.0).floor())
    )
}

/// Electron's message for an Ondine error, cut as `slice(0, 300)` cuts it.
pub fn error_message(message: &str) -> String {
    let mut units = 0usize;
    let mut cut = message.len();
    for (i, ch) in message.char_indices() {
        units += ch.len_utf16();
        if units > MESSAGE_UNITS {
            cut = i;
            break;
        }
    }
    marklore_core::i18n::tf!("图表语法错误：{}", &message[..cut])
}

/// Whether the source is over Electron's limit (`source.length > 50000`).
pub fn too_long(source: &str) -> bool {
    source.len() > LIMIT && source.encode_utf16().count() > LIMIT
}

fn num(v: f32) -> String {
    let r = (v * 1000.0).round() / 1000.0;
    if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r}") }
}

// ---------------------------------------------------------------------------
// Colours
// ---------------------------------------------------------------------------

/// A colour as CSS sees it: channels 0–255, alpha 0–1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };

    pub fn rgb(hex: u32) -> Color {
        Color {
            r: ((hex >> 16) & 0xff) as f32,
            g: ((hex >> 8) & 0xff) as f32,
            b: (hex & 0xff) as f32,
            a: 1.0,
        }
    }

    pub fn from_hsla(c: gpui::Hsla) -> Color {
        let c = c.to_rgb();
        Color { r: c.r * 255.0, g: c.g * 255.0, b: c.b * 255.0, a: c.a }
    }

    /// `#rrggbb`, or `rgba(…)` when not opaque.
    pub fn css(self) -> String {
        let ch = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        if self.a >= 0.9995 {
            format!("#{:02x}{:02x}{:02x}", ch(self.r), ch(self.g), ch(self.b))
        } else {
            let a = (self.a.clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
            format!("rgba({},{},{},{})", ch(self.r), ch(self.g), ch(self.b), a)
        }
    }

    /// CSS `color-mix(in srgb, self p%, other q%)` (premultiplied, the
    /// percentages normalised as CSS Color 5 says).
    pub fn mix(self, p: Option<f32>, other: Color, q: Option<f32>) -> Color {
        let (p, q) = match (p, q) {
            (None, None) => (0.5, 0.5),
            (Some(p), None) => (p, 1.0 - p),
            (None, Some(q)) => (1.0 - q, q),
            (Some(p), Some(q)) => (p, q),
        };
        let sum = p + q;
        if sum <= 0.0 {
            return Color::TRANSPARENT;
        }
        let keep = sum.min(1.0);
        let (p, q) = (p / sum, q / sum);
        let a = self.a * p + other.a * q;
        if a <= 0.0 {
            return Color::TRANSPARENT;
        }
        let ch = |x: f32, y: f32| (x * self.a * p + y * other.a * q) / a;
        Color { r: ch(self.r, other.r), g: ch(self.g, other.g), b: ch(self.b, other.b), a: a * keep }
    }

    /// Parses the colours Ondine and its theme write: `#rgb[a]`,
    /// `#rrggbb[aa]`, `rgb[a](…)`, `transparent` and a few names.
    pub fn parse(text: &str) -> Option<Color> {
        let t = text.trim();
        if let Some(hex) = t.strip_prefix('#') {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let nib = |i: u32| ((v >> (4 * i)) & 0xf) as f32 * 17.0;
            return match hex.len() {
                3 => Some(Color { r: nib(2), g: nib(1), b: nib(0), a: 1.0 }),
                4 => Some(Color { r: nib(3), g: nib(2), b: nib(1), a: nib(0) / 255.0 }),
                6 => Some(Color::rgb(v)),
                8 => Some(Color { a: (v & 0xff) as f32 / 255.0, ..Color::rgb(v >> 8) }),
                _ => None,
            };
        }
        let lower = t.to_ascii_lowercase();
        if let Some(inner) = lower.strip_prefix("rgba(").or_else(|| lower.strip_prefix("rgb(")) {
            let inner = inner.strip_suffix(')')?;
            let parts: Vec<&str> = inner
                .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            let chan = |s: &str| -> Option<f32> {
                match s.strip_suffix('%') {
                    Some(p) => p.parse::<f32>().ok().map(|v| v * 2.55),
                    None => s.parse().ok(),
                }
            };
            let alpha = |s: &str| -> Option<f32> {
                match s.strip_suffix('%') {
                    Some(p) => p.parse::<f32>().ok().map(|v| v / 100.0),
                    None => s.parse().ok(),
                }
            };
            return match parts[..] {
                [r, g, b] => Some(Color { r: chan(r)?, g: chan(g)?, b: chan(b)?, a: 1.0 }),
                [r, g, b, a] => Some(Color { r: chan(r)?, g: chan(g)?, b: chan(b)?, a: alpha(a)? }),
                _ => None,
            };
        }
        match lower.as_str() {
            "transparent" => Some(Color::TRANSPARENT),
            "black" => Some(Color::rgb(0x000000)),
            "white" => Some(Color::rgb(0xffffff)),
            "red" => Some(Color::rgb(0xff0000)),
            "green" => Some(Color::rgb(0x008000)),
            "blue" => Some(Color::rgb(0x0000ff)),
            "gray" | "grey" => Some(Color::rgb(0x808080)),
            _ => None,
        }
    }
}

/// The `--ondine-*` values of one theme (`src/diagrams.css`).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeVars {
    pub bg: Color,
    pub fg: Color,
    pub muted: Color,
    pub line: Color,
    pub border: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub accent: Color,
    pub font: String,
    pub stroke: f32,
    pub radius: f32,
}

impl ThemeVars {
    /// `diagrams.css` over the gate's palette: paper and ink of the reading
    /// view, lines and borders as ink at 62 % and 70 %, the alternate
    /// surface as accent 12 % over the paper.
    pub fn from_palette(p: &crate::theme::Palette) -> ThemeVars {
        let paper = Color::from_hsla(p.reading_paper);
        let ink = Color::from_hsla(p.reading_ink);
        let accent = Color::from_hsla(p.accent);
        ThemeVars {
            bg: paper,
            fg: ink,
            muted: Color::from_hsla(p.muted),
            line: ink.mix(Some(0.62), Color::TRANSPARENT, None),
            border: ink.mix(Some(0.70), Color::TRANSPARENT, None),
            surface: paper,
            surface_alt: accent.mix(Some(0.12), paper, None),
            accent,
            font: UI_FONT_STACK.to_string(),
            stroke: STROKE_PX,
            radius: RADIUS_PX,
        }
    }

    pub fn for_theme(theme: crate::theme::Theme) -> ThemeVars {
        ThemeVars::from_palette(crate::theme::palette_for(theme))
    }

    fn lookup(&self, name: &str) -> Option<String> {
        Some(match name {
            "--ondine-bg" => self.bg.css(),
            "--ondine-fg" => self.fg.css(),
            "--ondine-muted" => self.muted.css(),
            "--ondine-line" => self.line.css(),
            "--ondine-border" => self.border.css(),
            "--ondine-surface" => self.surface.css(),
            "--ondine-surface-alt" => self.surface_alt.css(),
            "--ondine-accent" => self.accent.css(),
            "--ondine-font" => self.font.clone(),
            "--ondine-stroke" => format!("{}px", num(self.stroke)),
            "--ondine-radius" => format!("{}px", num(self.radius)),
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// Writing the theme into the SVG
// ---------------------------------------------------------------------------

struct Env<'a> {
    theme: &'a ThemeVars,
    root: HashMap<String, String>,
}

impl Env<'_> {
    fn lookup(&self, name: &str) -> Option<String> {
        self.theme.lookup(name).or_else(|| self.root.get(name).cloned())
    }
}

/// The index of the `)` closing the parenthesis opened just before `from`.
fn closing(text: &str, from: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (i, b) in text.bytes().enumerate().skip(from) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `text` split at the commas outside parentheses.
fn split_top(text: &str, sep: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, b) in text.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if b == sep && depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// `text` with every `var(…)` replaced by its value and every
/// `color-mix(in srgb, …)` by the colour it makes.
fn resolve(text: &str, env: &Env, depth: u8) -> String {
    if depth > 16 || (!text.contains("var(") && !text.contains("color-mix(")) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let v = rest.find("var(");
        let m = rest.find("color-mix(");
        let (at, is_var) = match (v, m) {
            (Some(v), Some(m)) if v < m => (v, true),
            (Some(_), Some(m)) => (m, false),
            (Some(v), None) => (v, true),
            (None, Some(m)) => (m, false),
            (None, None) => break,
        };
        out.push_str(&rest[..at]);
        let open = at + if is_var { 4 } else { 10 };
        let Some(close) = closing(rest, open) else {
            out.push_str(&rest[at..]);
            rest = "";
            break;
        };
        let inner = &rest[open..close];
        if is_var {
            let (name, fallback) = match inner.find(',') {
                Some(c) => (inner[..c].trim(), Some(inner[c + 1..].trim())),
                None => (inner.trim(), None),
            };
            match env.lookup(name) {
                Some(value) => out.push_str(&resolve(&value, env, depth + 1)),
                None => {
                    if let Some(fb) = fallback {
                        out.push_str(&resolve(fb, env, depth + 1));
                    }
                }
            }
        } else {
            let inner = resolve(inner, env, depth + 1);
            match mix_text(&inner) {
                Some(c) => out.push_str(&c.css()),
                None => {
                    out.push_str("color-mix(");
                    out.push_str(&inner);
                    out.push(')');
                }
            }
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The arguments of `color-mix(in srgb, A p%, B q%)` as a colour.
fn mix_text(args: &str) -> Option<Color> {
    let parts = split_top(args, b',');
    let [space, a, b] = parts[..] else { return None };
    if !space.trim().eq_ignore_ascii_case("in srgb") {
        return None;
    }
    let side = |s: &str| -> Option<(Color, Option<f32>)> {
        let s = s.trim();
        match s.rsplit_once(char::is_whitespace) {
            Some((c, p)) if p.ends_with('%') => {
                let pct = p.trim_end_matches('%').parse::<f32>().ok()? / 100.0;
                Some((Color::parse(c)?, Some(pct)))
            }
            _ => Some((Color::parse(s)?, None)),
        }
    };
    let (ca, pa) = side(a)?;
    let (cb, pb) = side(b)?;
    Some(ca.mix(pa, cb, pb))
}

fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// One attribute of a start tag, as written (`value` still escaped).
struct Attr<'a> {
    name: &'a str,
    value: std::borrow::Cow<'a, str>,
}

/// The attributes of a start tag's text (between the name and `>`), and
/// whether it closes itself.
fn parse_attrs(body: &str) -> (Vec<Attr<'_>>, bool) {
    let bytes = body.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0usize;
    let mut self_closing = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'/' {
            self_closing = true;
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
            i += 1;
        }
        let name = &body[start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let q = bytes.get(i).copied().unwrap_or(b'"');
            if q == b'"' || q == b'\'' {
                let vs = i + 1;
                let ve = body[vs..].find(q as char).map_or(body.len(), |e| vs + e);
                attrs.push(Attr { name, value: body[vs..ve].into() });
                i = (ve + 1).min(body.len());
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                attrs.push(Attr { name, value: body[vs..i].into() });
            }
        } else if !name.is_empty() {
            attrs.push(Attr { name, value: "".into() });
        }
    }
    (attrs, self_closing)
}

fn write_tag(out: &mut String, name: &str, attrs: &[Attr], self_closing: bool) {
    out.push('<');
    out.push_str(name);
    for a in attrs {
        out.push(' ');
        out.push_str(a.name);
        out.push_str("=\"");
        out.push_str(&a.value);
        out.push('"');
    }
    if self_closing {
        out.push('/');
    }
    out.push('>');
}

/// Visits each start tag of `svg` (name, attributes), copying text, end
/// tags and comments unchanged and each tag's closure as written.
fn rewrite_tags(svg: &str, mut f: impl FnMut(&str, &mut Vec<Attr>)) -> String {
    let mut out = String::with_capacity(svg.len() + 256);
    let mut rest = svg;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let tag = &rest[lt..];
        if tag.starts_with("<!--") {
            let end = tag.find("-->").map_or(tag.len(), |e| e + 3);
            out.push_str(&tag[..end]);
            rest = &tag[end..];
            continue;
        }
        // The end of the tag, past quoted values.
        let mut end = None;
        let mut quote = 0u8;
        for (i, b) in tag.bytes().enumerate().skip(1) {
            match b {
                b'"' | b'\'' if quote == 0 => quote = b,
                q if q == quote => quote = 0,
                b'>' if quote == 0 => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            out.push_str(tag);
            rest = "";
            break;
        };
        let inner = &tag[1..end];
        if inner.starts_with(['/', '!', '?']) {
            out.push_str(&tag[..=end]);
        } else {
            let name_end = inner.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(inner.len());
            let name = &inner[..name_end];
            let (mut attrs, self_closing) = parse_attrs(&inner[name_end..]);
            f(name, &mut attrs);
            write_tag(&mut out, name, &attrs, self_closing);
        }
        rest = &tag[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Declarations of a `style` value: `(name, value)`, split at top-level `;`.
fn declarations(style: &str) -> Vec<(String, String)> {
    split_top(style, b';')
        .into_iter()
        .filter_map(|d| {
            let (n, v) = d.split_once(':')?;
            let n = n.trim();
            (!n.is_empty()).then(|| (n.to_string(), v.trim().to_string()))
        })
        .collect()
}

/// Ondine's SVG with the theme written in: every `var(--…)` and
/// `color-mix(…)` replaced by a concrete value, the root's CSS (custom
/// properties, the `font` shorthand) turned into presentation attributes,
/// and `rx` moved out of `style` (usvg reads neither custom properties nor
/// geometry properties in `style`). `font_px` is the size Ondine drew at.
pub fn resolve_svg(svg: &str, theme: &ThemeVars, font_px: f32) -> String {
    let mut env = Env { theme, root: HashMap::new() };
    let mut root_done = false;
    // First pass: the root's custom properties.
    if let Some(start) = svg.find("<svg") {
        let head = &svg[start..];
        if let Some(end) = head.find('>') {
            let (attrs, _) = parse_attrs(&head[4..end]);
            if let Some(style) = attrs.iter().find(|a| a.name == "style") {
                for (n, v) in declarations(&unescape(&style.value)) {
                    if n.starts_with("--") {
                        env.root.insert(n, v);
                    }
                }
            }
        }
    }
    rewrite_tags(svg, |name, attrs| {
        if name == "svg" && !root_done {
            root_done = true;
            let style = attrs.iter().position(|a| a.name == "style").map(|i| attrs.remove(i));
            let mut extra: Vec<(&'static str, String)> = vec![("font-size", num(font_px))];
            if let Some(style) = style {
                for (n, v) in declarations(&unescape(&style.value)) {
                    let v = resolve(&v, &env, 0);
                    match n.as_str() {
                        "font-family" => extra.push(("font-family", v)),
                        "stroke-width" => extra.push(("stroke-width", v)),
                        "color" => extra.push(("color", v)),
                        "font" => {
                            if let Some(px) = v.split_whitespace().find_map(|t| t.strip_suffix("px")) {
                                extra[0].1 = px.to_string();
                            }
                        }
                        _ => {}
                    }
                }
            }
            for a in attrs.iter_mut() {
                if a.value.contains("var(") || a.value.contains("color-mix(") {
                    a.value = resolve(&a.value, &env, 0).into();
                }
            }
            for (n, v) in extra {
                if !attrs.iter().any(|a| a.name == n) {
                    attrs.push(Attr { name: n, value: escape(&v).into() });
                }
            }
            return;
        }
        let mut moved: Vec<(&'static str, String)> = Vec::new();
        for a in attrs.iter_mut() {
            if a.value.contains("var(") || a.value.contains("color-mix(") {
                a.value = resolve(&a.value, &env, 0).into();
            }
            if a.name == "style" && (a.value.contains("rx:") || a.value.contains("ry:")) {
                let mut kept = Vec::new();
                for (n, v) in declarations(&a.value) {
                    match n.as_str() {
                        "rx" => moved.push(("rx", v)),
                        "ry" => moved.push(("ry", v)),
                        _ => kept.push(format!("{n}:{v}")),
                    }
                }
                a.value = kept.join(";").into();
            }
        }
        attrs.retain(|a| a.name != "style" || !a.value.is_empty());
        for (n, v) in moved {
            if !attrs.iter().any(|a| a.name == n) {
                attrs.push(Attr { name: n, value: v.into() });
            }
        }
    })
}

/// The root's `viewBox` (x, y, w, h).
pub fn view_box(svg: &str) -> Option<[f32; 4]> {
    let start = svg.find("<svg")?;
    let end = start + svg[start..].find('>')?;
    let (attrs, _) = parse_attrs(&svg[start + 4..end]);
    let vb = attrs.iter().find(|a| a.name == "viewBox")?;
    let v: Vec<f32> = vb.value.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|s| s.parse().ok()).collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

/// `svg` showing only `vb` (user units), so a clipped frame is drawn
/// without the part nobody sees.
pub fn crop(svg: &str, vb: [f32; 4]) -> String {
    let mut done = false;
    rewrite_tags(svg, |name, attrs| {
        if name == "svg" && !done {
            done = true;
            attrs.retain(|a| !matches!(a.name, "viewBox" | "width" | "height"));
            attrs.push(Attr { name: "viewBox", value: format!("{} {} {} {}", num(vb[0]), num(vb[1]), num(vb[2]), num(vb[3])).into() });
            attrs.push(Attr { name: "width", value: num(vb[2]).into() });
            attrs.push(Attr { name: "height", value: num(vb[3]).into() });
        }
    })
}

// ---------------------------------------------------------------------------
// Size
// ---------------------------------------------------------------------------

/// How a diagram of natural size `w`×`h` sits in the note (DESIGN.md §2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// Drawn size over natural size; never above 1.
    pub scale: f32,
    /// The frame on screen (the drawing, or the part of it shown).
    pub frame_w: f32,
    pub frame_h: f32,
    /// Cut at the bottom (taller than the cap) or at the right.
    pub clip_y: bool,
    pub clip_x: bool,
}

impl Fit {
    /// Shrunk or cut: the expand button is offered.
    pub fn reduced(&self) -> bool {
        self.scale < 0.9995 || self.clip_x || self.clip_y
    }
}

/// The height cap `H = min(480, 60 % of the viewport)`.
pub fn cap_height(viewport_h: f32) -> f32 {
    if viewport_h > 0.0 { CAP_PX.min(CAP_SHARE * viewport_h) } else { CAP_PX }
}

/// The smallest scale in the note: 0.8, or more where 0.8 would put the
/// text (drawn at `font_px`) under 10 px.
pub fn min_scale(font_px: f32) -> f32 {
    if font_px > 0.0 { MIN_SCALE.max(MIN_TEXT_PX / font_px).min(1.0) } else { MIN_SCALE }
}

/// Matches Electron's `diagrams.js::fitScale`: scales horizontally to fit
/// `avail_w` (never clipping horizontally or scaling above 1.0), and scales down
/// to fit the height cap when a scale of at least `min_scale` does it;
/// otherwise draws at `min(across, min_scale)` and clips vertically to `cap`.
pub fn fit(w: f32, h: f32, avail_w: f32, viewport_h: f32, font_px: f32) -> Fit {
    let (w, h) = (w.max(1.0), h.max(1.0));
    let cap = cap_height(viewport_h);
    let avail_w = avail_w.max(1.0);
    let floor = min_scale(font_px);
    let across = 1.0f32.min(avail_w / w);
    let scale = if h * across <= cap + 0.5 {
        across
    } else {
        let down = cap / h;
        if down >= floor - 1e-4 { down } else { across.min(floor) }
    };
    let (dw, dh) = (w * scale, h * scale);
    let clip_y = dh > cap + 0.5;
    let clip_x = dw > avail_w + 0.5;
    Fit {
        scale,
        frame_w: if clip_x { avail_w } else { dw },
        frame_h: if clip_y { cap } else { dh },
        clip_y,
        clip_x,
    }
}

/// Stable placeholder size while a diagram compiles off-thread and its
/// natural size is not yet known: inner column width and a line-count height
/// clamped within `[min(120, cap), cap]`.
pub fn placeholder_size(source: &str, avail_w: f32, viewport_h: f32) -> (f32, f32) {
    let lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"))
        .count();
    let cap = cap_height(viewport_h).max(1.0);
    let min_h = 120.0f32.min(cap);
    let est_h = (72.0 + lines as f32 * 14.0).clamp(min_h, cap);
    (avail_w.max(1.0), est_h)
}

/// Box reserved for a diagram while compiling: exact fitted frame when a prior
/// or cached natural size is known, otherwise `placeholder_size`.
pub fn reserved_size(
    known: Option<(f32, f32)>,
    source: &str,
    avail_w: f32,
    viewport_h: f32,
    font_px: f32,
) -> (f32, f32) {
    match known {
        Some((w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => {
            let f = fit(w, h, avail_w, viewport_h, font_px);
            (f.frame_w, f.frame_h)
        }
        _ => placeholder_size(source, avail_w, viewport_h),
    }
}

// ---------------------------------------------------------------------------
// Cache keys
// ---------------------------------------------------------------------------

/// Deterministic 64-bit FNV-1a hash used for persistent diagram cache keys.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// What a compiled diagram depends on: the source, the theme, the font size
/// and the column width. Scrolling changes none of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompileKey {
    pub source: u64,
    pub len: usize,
    pub dark: bool,
    pub font_centi: u32,
    pub width: u32,
}

impl CompileKey {
    pub fn new(source: &str, theme: crate::theme::Theme, font_px: f32, max_width: f32) -> CompileKey {
        CompileKey {
            source: fnv1a_64(source.as_bytes()),
            len: source.len(),
            dark: theme.is_dark(),
            font_centi: (font_px * 100.0).round() as u32,
            width: max_width.max(1.0).floor() as u32,
        }
    }
}

/// One bitmap of a compiled diagram: which drawing (`id`), which part of it
/// (`crop`, user units ×100) and how many device pixels wide. The device
/// scale enters through `px_w`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RasterKey {
    pub id: u64,
    pub crop: Option<[i32; 4]>,
    pub px_w: u32,
}

impl RasterKey {
    pub fn new(id: u64, crop: Option<[f32; 4]>, drawn_w: f32, scale_factor: f32) -> RasterKey {
        RasterKey {
            id,
            crop: crop.map(|v| v.map(|x| (x * 100.0).round() as i32)),
            px_w: (drawn_w * scale_factor).round().max(1.0) as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn mermaid_blocks_are_fenced_with_the_word_mermaid() {
        assert_eq!(mermaid_source("```mermaid\ngraph TD\nA-->B\n```").as_deref(), Some("graph TD\nA-->B"));
        assert!(mermaid_source("~~~ Mermaid\npie\n~~~").is_some());
        assert!(mermaid_source("```mermaid-js\npie\n```").is_some());
        assert!(mermaid_source("```mermaids\npie\n```").is_none());
        assert!(mermaid_source("```rust\nfn main() {}\n```").is_none());
        assert!(mermaid_source("    mermaid\n    a").is_none());
    }

    #[test]
    fn options_are_electrons_plus_the_figure_ones() {
        let o = options_json(12.8, 654.6, "folio-diagram-3-");
        assert_eq!(
            o,
            "{\"autoDirection\":false,\"limit\":50000,\"idPrefix\":\"folio-diagram-3-\",\"links\":false,\"images\":false,\"fontSize\":12.8,\"responsive\":false,\"maxWidth\":654}"
        );
    }

    #[test]
    fn error_messages_are_cut_at_300_units() {
        let long = "x".repeat(400);
        assert_eq!(error_message(&long).chars().count(), "图表语法错误：".chars().count() + 300);
        assert_eq!(error_message("Parse error"), "图表语法错误：Parse error");
        assert!(!too_long(&"a".repeat(50_000)));
        assert!(too_long(&"a".repeat(50_001)));
        // UTF-16 units, as `source.length`: 20,000 CJK characters are 60,000 bytes.
        assert!(!too_long(&"图".repeat(20_000)));
    }

    #[test]
    fn color_mix_matches_css() {
        let ink = Color::rgb(0x242424);
        let c = ink.mix(Some(0.62), Color::TRANSPARENT, None);
        assert_eq!(c.css(), "rgba(36,36,36,0.62)");
        let paper = Color::rgb(0xf5f4f0);
        let accent = Color::rgb(0x246d5d);
        // color-mix(in srgb, #246d5d 12%, #f5f4f0) = #dce4de.
        assert_eq!(accent.mix(Some(0.12), paper, None).css(), "#dce4de");
        assert_eq!(Color::parse("#fff").map(Color::css).as_deref(), Some("#ffffff"));
        assert_eq!(Color::parse("rgba(1, 2, 3, 0.5)").map(Color::css).as_deref(), Some("rgba(1,2,3,0.5)"));
    }

    fn sample() -> &'static str {
        concat!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"ondine ondine-flowchart\" viewBox=\"0 0 120 80\" width=\"120\" height=\"80\" ",
            "style=\"--_bg:var(--ondine-bg,#fff);--_fg:var(--ondine-fg,#000);--_m:var(--ondine-muted,var(--_fg));--_l:var(--ondine-line,var(--_fg));",
            "--_s:var(--ondine-surface,var(--_bg));--_a:var(--ondine-surface-alt,color-mix(in srgb,var(--_fg) 20%,var(--_bg)));",
            "--_b:var(--ondine-border,var(--_fg));--_c:var(--ondine-accent,var(--_fg));--_sw:var(--ondine-stroke,2px);stroke-width:var(--_sw);color:var(--_fg);",
            "--_r:var(--ondine-radius,0);--_tw:var(--ondine-title-weight,bold);--_fm:var(--ondine-font,ui-monospace, 'DejaVu Sans Mono', monospace);font:13px monospace;",
            "font-family:var(--ondine-font,ui-monospace, 'DejaVu Sans Mono', monospace);font-kerning:none\" fill=\"var(--_fg)\">",
            "<rect x=\"8\" y=\"8\" width=\"40\" height=\"20\" fill=\"var(--_a)\" stroke=\"var(--_b)\" style=\"rx:var(--_r)\"/>",
            "<text fill=\"none\" stroke=\"color-mix(in srgb,var(--_a) 50%,var(--_bg))\" font-weight=\"var(--_tw)\">a var(--x) b</text>",
            "<path d=\"M0,0L1,1\" stroke=\"var(--_l)\" fill=\"var(--ondine-series-1,color-mix(in srgb,var(--_fg) 57%,var(--_bg)))\"/>",
            "</svg>"
        )
    }

    #[test]
    fn theme_variables_resolve_per_theme() {
        for theme in [Theme::Light, Theme::Dark] {
            let vars = ThemeVars::for_theme(theme);
            let out = resolve_svg(sample(), &vars, 13.0);
            assert!(!out.contains("var(--_") && !out.contains("var(--ondine") && !out.contains("color-mix("), "{out}");
            // Text content is left alone.
            assert!(out.contains(">a var(--x) b</text>"), "{out}");
            assert!(out.contains(&format!("fill=\"{}\"", vars.fg.css())), "{out}");
            assert!(out.contains(&format!("fill=\"{}\" stroke=\"{}\"", vars.surface_alt.css(), vars.border.css())), "{out}");
            assert!(out.contains("rx=\"4px\""), "{out}");
            assert!(out.contains("stroke-width=\"1.25px\""), "{out}");
            assert!(out.contains("font-size=\"13\""), "{out}");
            assert!(out.contains("font-family=\"'Microsoft YaHei', 'PingFang SC', 'Segoe UI', sans-serif\""), "{out}");
            assert!(out.contains("font-weight=\"bold\""), "{out}");
            assert!(!out.contains("style="), "{out}");
            // Mixed from the colours as written into the SVG.
            let written = |c: Color| Color::parse(&c.css()).unwrap();
            let halo = written(vars.surface_alt).mix(Some(0.5), written(vars.bg), None).css();
            assert!(out.contains(&format!("stroke=\"{halo}\"")), "{out}");
            let series = written(vars.fg).mix(Some(0.57), written(vars.bg), None).css();
            assert!(out.contains(&format!("fill=\"{series}\"")), "{out}");
        }
        let light = resolve_svg(sample(), &ThemeVars::for_theme(Theme::Light), 13.0);
        let dark = resolve_svg(sample(), &ThemeVars::for_theme(Theme::Dark), 13.0);
        assert_ne!(light, dark);
        // diagrams.css over the gate's light palette.
        assert!(light.contains("fill=\"#242424\""), "{light}");
        assert!(light.contains("stroke=\"rgba(36,36,36,0.7)\""), "{light}");
        assert!(light.contains("fill=\"#dce4de\""), "{light}");
        assert!(dark.contains("fill=\"#d3d0ca\""), "{dark}");
    }

    #[test]
    fn crop_rewrites_the_root_view() {
        let out = crop(sample(), [0.0, 0.0, 120.0, 40.0]);
        assert_eq!(view_box(&out), Some([0.0, 0.0, 120.0, 40.0]));
        assert!(out.contains("height=\"40\""));
        assert_eq!(view_box(sample()), Some([0.0, 0.0, 120.0, 80.0]));
    }

    #[test]
    fn sizing_fits_at_one() {
        let f = fit(300.0, 200.0, 654.0, 1000.0, 12.8);
        assert_eq!(f, Fit { scale: 1.0, frame_w: 300.0, frame_h: 200.0, clip_y: false, clip_x: false });
        assert!(!f.reduced());
    }

    #[test]
    fn sizing_scales_between_point_eight_and_one() {
        // Cap 480: 560 tall fits at 0.857.
        let f = fit(300.0, 560.0, 654.0, 1000.0, 12.8);
        assert!((f.scale - 480.0 / 560.0).abs() < 1e-4 && !f.clip_y && !f.clip_x);
        assert!((f.frame_h - 480.0).abs() < 0.01 && f.reduced());
        // Exactly 0.8 still fits.
        let f = fit(300.0, 600.0, 654.0, 1000.0, 12.8);
        assert!((f.scale - 0.8).abs() < 1e-4 && !f.clip_y);
        // A short viewport: the cap is 60 % of it.
        let f = fit(300.0, 400.0, 654.0, 600.0, 12.8);
        assert!((f.scale - 0.9).abs() < 1e-4 && (f.frame_h - 360.0).abs() < 0.01);
        // Wide: scaled to the column.
        let f = fit(800.0, 100.0, 654.0, 1000.0, 12.8);
        assert!((f.scale - 654.0 / 800.0).abs() < 1e-4 && !f.clip_x);
    }

    #[test]
    fn sizing_clips_below_point_eight() {
        // The example note's first diagram at 12.8 px: 389 × 1018.
        let f = fit(389.0, 1018.0, 654.0, 780.0, 12.8);
        assert!((f.scale - 0.8).abs() < 1e-4);
        assert!(f.clip_y && !f.clip_x);
        assert!((f.frame_h - 468.0).abs() < 0.01 && (f.frame_w - 389.0 * 0.8).abs() < 0.01);
        // Wide short diagram scales all the way to fit the column width without clipping.
        let f = fit(2000.0, 300.0, 654.0, 1000.0, 12.8);
        assert!((f.scale - 654.0 / 2000.0).abs() < 1e-4);
        assert!(!f.clip_x && !f.clip_y && f.reduced() && (f.frame_w - 654.0).abs() < 0.01);
        // Showcase flowchart LR fits column widths cleanly without horizontal clipping and keeps expand offered.
        for avail_w in [654.0, 560.0] {
            let f = fit(971.0, 62.0, avail_w, 542.0, 14.4);
            assert!((f.scale - avail_w / 971.0).abs() < 1e-4);
            assert!(!f.clip_x && !f.clip_y && f.reduced());
            assert!((f.frame_w - avail_w).abs() < 0.01);
        }
        // Wide and tall diagram fits width and clips vertically to the cap.
        let f = fit(2000.0, 2000.0, 654.0, 1000.0, 12.8);
        assert!((f.scale - 654.0 / 2000.0).abs() < 1e-4);
        assert!(!f.clip_x && f.clip_y && f.reduced());
        assert!((f.frame_w - 654.0).abs() < 0.01 && (f.frame_h - 480.0).abs() < 0.01);
        // Text never under 10 px: a small note font raises the floor.
        assert!((min_scale(11.2) - 10.0 / 11.2).abs() < 1e-4);
        let f = fit(300.0, 1000.0, 654.0, 1000.0, 11.2);
        assert!(f.scale * 11.2 >= 10.0 - 1e-3 && f.clip_y);
    }

    #[test]
    fn cache_keys_follow_source_theme_width_and_scale() {
        let a = CompileKey::new("graph TD\nA-->B", Theme::Light, 12.8, 654.0);
        assert_eq!(a, CompileKey::new("graph TD\nA-->B", Theme::Light, 12.8, 654.4));
        assert_ne!(a, CompileKey::new("graph TD\nA-->C", Theme::Light, 12.8, 654.0));
        assert_ne!(a, CompileKey::new("graph TD\nA-->B", Theme::Dark, 12.8, 654.0));
        assert_ne!(a, CompileKey::new("graph TD\nA-->B", Theme::Light, 14.4, 654.0));
        assert_ne!(a, CompileKey::new("graph TD\nA-->B", Theme::Light, 12.8, 500.0));
        let r1 = RasterKey::new(7, None, 311.2, 1.0);
        assert_eq!(r1, RasterKey::new(7, None, 311.2, 1.0));
        assert_ne!(r1, RasterKey::new(7, None, 311.2, 1.5));
        assert_eq!(RasterKey::new(7, None, 311.2, 1.5).px_w, 467);
        assert_ne!(r1, RasterKey::new(7, Some([0.0, 0.0, 389.0, 585.0]), 311.2, 1.0));
        assert_ne!(r1, RasterKey::new(8, None, 311.2, 1.0));
    }

    #[test]
    fn placeholder_size_is_bounded_and_known_size_matches_fit() {
        // Short source clamps at min(120, cap).
        let small = placeholder_size("%% comment\n\ngraph TD\nA-->B", 654.0, 1000.0);
        assert_eq!(small, (654.0, 120.0));

        // Very short viewport clamps below 120 to cap.
        let short_vp = placeholder_size("graph TD\nA-->B", 654.0, 150.0);
        assert_eq!(short_vp, (654.0, 90.0));

        // Large source clamps at cap_height(viewport_h).
        let many_lines = (0..60).map(|i| format!("N{i}-->N{}", i + 1)).collect::<Vec<_>>().join("\n");
        let capped = placeholder_size(&many_lines, 654.0, 1000.0);
        assert_eq!(capped, (654.0, 480.0));

        // Known natural size reserves the exact fitted frame without a second jump.
        let exact = reserved_size(Some((389.0, 1018.0)), &many_lines, 654.0, 780.0, 12.8);
        let f = fit(389.0, 1018.0, 654.0, 780.0, 12.8);
        assert_eq!(exact, (f.frame_w, f.frame_h));
        let (pw, ph) = reserved_size(None, &many_lines, 654.0, 780.0, 12.8);
        assert_eq!(pw, 654.0);
        assert!((ph - cap_height(780.0)).abs() < 0.01);
    }
}
