//! Gate-side standalone HTML exporter: renders formulas via `marklore-math`
//! (RaTeX DisplayList -> inline SVG + embedded KaTeX TTF `@font-face`),
//! highlights fenced code blocks via `highlight.rs`, and maps `Settings` to
//! `marklore_core::export::ExportOptions`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use marklore_core::export::{
    CodeHighlighter, ExportAssets, ExportDestination, ExportError, ExportFontFile, ExportOptions,
    ExportReadingStyle, ExportResult, ExportTableStyle, ExportTableWidth, ExportTheme,
    ExportTypeface, FormulaHtml, FormulaRenderer, MAX_EXPORT_BYTES, base64_encode, escape_html,
    export_html_document_with_assets, validate_and_write_html,
};
use marklore_core::export_multi::{
    FolderExportResult, MultiExportOptions, MultiExportPlan, MultiExportResult,
    export_multi_html_document_with_assets, export_multi_html_folder_with_assets,
    export_multi_html_zip_with_assets,
};
use marklore_core::export_css::RATEX_SVG_CSS;
use marklore_core::i18n::t;
use marklore_math::{Color, DisplayItem, PathCommand};

use crate::diagram::{self, Color as DiagramColor, ThemeVars};
use crate::settings::{
    ReadingStyle, Settings, TableStyle, TableWidth, Typeface, body_font_weight, emphasis_weight,
    reading_weight, serif_weights_for,
};
use crate::theme::Theme;

#[allow(clippy::disallowed_methods, reason = "writes the page to print: a disk-write channel of ARCHITECTURE.md")]
#[path = "pdf_print.rs"]
pub(crate) mod pdf_print;
#[path = "export_fonts.rs"]
mod export_fonts;

const THIRD_PARTY_NOTICES: &str = concat!(
    include_str!("../../../THIRD_PARTY.md"), "\n\n",
    include_str!("../../../assets/fonts/OFL-SourceSerif4.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-NotoSerifSC.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-NotoSansSC.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-JetBrainsMono.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-LXGWWenKaiScreen.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-Literata.txt"), "\n\n",
    include_str!("../../../assets/fonts/OFL-MapleMonoCN.txt"),
);

const MATH_THIRD_PARTY_NOTICES: &str = r#"RaTeX (MIT License)
https://github.com/erweixin/RaTeX
Crates: ratex-parser, ratex-layout, ratex-lexer, ratex-font, ratex-types, ratex-katex-fonts 0.1.16

MIT License

Copyright (c) RaTeX contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

KaTeX font files (KaTeX_*.ttf)
================================

Copyright (c) 2009-2010 Design Science, Inc.
Copyright (c) 2014-2018 Khan Academy
Reserved Font Names: KaTeX_*

These TrueType fonts are taken from the KaTeX project:
  https://github.com/KaTeX/KaTeX

They are licensed under the SIL Open Font License, Version 1.1. The full
license text is below.

KaTeX's own MIT license applies to its software, not to the font binaries;
font licensing follows OFL as described in KaTeX's documentation and
upstream repository.

SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded,
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE FONT SOFTWARE."#;

pub struct RatexFormulaRenderer {
    used_fonts: BTreeSet<String>,
    used_svg: bool,
    pdf: bool,
    inline_scale: f64,
    display_scale: f64,
}

impl Default for RatexFormulaRenderer {
    fn default() -> Self {
        Self {
            used_fonts: BTreeSet::new(),
            used_svg: false,
            pdf: false,
            inline_scale: 1.0,
            display_scale: 1.0,
        }
    }
}

impl RatexFormulaRenderer {
    pub fn for_options(opts: &ExportOptions, pdf: bool) -> Self {
        let (inline, display) = opts.math_scales.unwrap_or_else(|| {
            if matches!(opts.typeface, ExportTypeface::Serif | ExportTypeface::SerifLiterata) {
                (marklore_math::MATH_SCALE_SERIF_INLINE, marklore_math::MATH_SCALE_SERIF_DISPLAY)
            } else {
                (marklore_math::MATH_SCALE_SANS_INLINE, marklore_math::MATH_SCALE_SANS_DISPLAY)
            }
        });
        Self {
            used_fonts: BTreeSet::new(),
            used_svg: false,
            pdf,
            inline_scale: f64::from(inline).max(0.1),
            display_scale: f64::from(display).max(0.1),
        }
    }

    fn svg_color(c: &Color) -> String {
        if c.r == 0.0 && c.g == 0.0 && c.b == 0.0 {
            "currentColor".to_string()
        } else if (c.a - 1.0).abs() < 0.005 {
            format!(
                "rgb({},{},{})",
                (c.r * 255.0).round() as u8,
                (c.g * 255.0).round() as u8,
                (c.b * 255.0).round() as u8
            )
        } else {
            format!(
                "rgba({},{},{},{:.3})",
                (c.r * 255.0).round() as u8,
                (c.g * 255.0).round() as u8,
                (c.b * 255.0).round() as u8,
                c.a
            )
        }
    }
}

impl RatexFormulaRenderer {
    fn write_svg_items(
        &mut self,
        svg: &mut String,
        items: &[DisplayItem],
        dx: f64,
        dy: f64,
        cjk_scale_div: f64,
    ) {
        for item in items {
            match item {
                DisplayItem::GlyphPath { x, y, scale, font, char_code, color } => {
                    let Some(ch) = char::from_u32(*char_code) else { continue };
                    let (family, rest) = font.split_once('-').unwrap_or((font, "Regular"));
                    let fill = Self::svg_color(color);
                    let gx = (x + dx) * 1000.0;
                    let gy = (y + dy) * 1000.0;
                    let fs = scale * 1000.0;
                    let mut ch_buf = [0u8; 4];
                    let ch_str = ch.encode_utf8(&mut ch_buf);
                    if matches!(family, "CJK" | "Emoji") {
                        let cjk_fs = fs / cjk_scale_div;
                        let _ = write!(
                            svg,
                            r#"<text class="cjk_fallback" x="{gx:.2}" y="{gy:.2}" font-size="{cjk_fs:.2}" fill="{fill}">{}</text>"#,
                            escape_html(ch_str)
                        );
                    } else {
                        self.used_fonts.insert(font.clone());
                        let mut attrs = format!(r#"font-family="KaTeX_{family}""#);
                        if rest.contains("Bold") {
                            attrs.push_str(r#" font-weight="700""#);
                        }
                        if rest.contains("Italic") {
                            attrs.push_str(r#" font-style="italic""#);
                        }
                        let _ = write!(
                            svg,
                            r#"<text x="{gx:.2}" y="{gy:.2}" {attrs} font-size="{fs:.2}" fill="{fill}">{}</text>"#,
                            escape_html(ch_str)
                        );
                    }
                }
                DisplayItem::Line { x, y, width, thickness, color, .. } => {
                    let fill = Self::svg_color(color);
                    let lx = (x + dx) * 1000.0;
                    let ly = (y + dy - thickness / 2.0) * 1000.0;
                    let lw = (width * 1000.0).max(0.5);
                    let lh = (thickness * 1000.0).max(0.5);
                    let _ = write!(
                        svg,
                        r#"<rect x="{lx:.2}" y="{ly:.2}" width="{lw:.2}" height="{lh:.2}" fill="{fill}"/>"#
                    );
                }
                DisplayItem::Rect { x, y, width, height, color } => {
                    let fill = Self::svg_color(color);
                    let rx = (x + dx) * 1000.0;
                    let ry = (y + dy) * 1000.0;
                    let rw = (width * 1000.0).max(0.5);
                    let rh = (height * 1000.0).max(0.5);
                    let _ = write!(
                        svg,
                        r#"<rect x="{rx:.2}" y="{ry:.2}" width="{rw:.2}" height="{rh:.2}" fill="{fill}"/>"#
                    );
                }
                DisplayItem::Path { x, y, commands, fill: filled, color } => {
                    let col = Self::svg_color(color);
                    let ox = x + dx;
                    let oy = y + dy;
                    let mut d = String::new();
                    for cmd in commands {
                        match cmd {
                            PathCommand::MoveTo { x: px, y: py } => {
                                let _ = write!(d, "M{:.2},{:.2}", (ox + px) * 1000.0, (oy + py) * 1000.0);
                            }
                            PathCommand::LineTo { x: px, y: py } => {
                                let _ = write!(d, "L{:.2},{:.2}", (ox + px) * 1000.0, (oy + py) * 1000.0);
                            }
                            PathCommand::CubicTo { x1, y1, x2, y2, x: px, y: py } => {
                                let _ = write!(
                                    d,
                                    "C{:.2},{:.2} {:.2},{:.2} {:.2},{:.2}",
                                    (ox + x1) * 1000.0,
                                    (oy + y1) * 1000.0,
                                    (ox + x2) * 1000.0,
                                    (oy + y2) * 1000.0,
                                    (ox + px) * 1000.0,
                                    (oy + py) * 1000.0
                                );
                            }
                            PathCommand::QuadTo { x1, y1, x: px, y: py } => {
                                let _ = write!(
                                    d,
                                    "Q{:.2},{:.2} {:.2},{:.2}",
                                    (ox + x1) * 1000.0,
                                    (oy + y1) * 1000.0,
                                    (ox + px) * 1000.0,
                                    (oy + py) * 1000.0
                                );
                            }
                            PathCommand::Close => d.push('Z'),
                        }
                    }
                    if *filled {
                        let _ = write!(
                            svg,
                            r#"<path d="{d}" fill="{col}" fill-rule="nonzero"/>"#
                        );
                    } else {
                        let _ = write!(
                            svg,
                            r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="40"/>"#
                        );
                    }
                }
            }
        }
    }
}

impl RatexFormulaRenderer {
    fn collect_katex_fonts(&self, mut emit: impl FnMut(&str, &str, &str, &str, &[u8])) {
        for font in &self.used_fonts {
            let file_name = format!("KaTeX_{font}.ttf");
            let Some(bytes) = ratex_katex_fonts::ttf_bytes(&file_name) else {
                continue;
            };
            let (family, rest) = font.split_once('-').unwrap_or((font, "Regular"));
            let weight = if rest.contains("Bold") { "700" } else { "400" };
            let style = if rest.contains("Italic") { "italic" } else { "normal" };
            emit(&file_name, family, weight, style, bytes.as_ref());
        }
    }
}

impl FormulaRenderer for RatexFormulaRenderer {
    fn render(&mut self, tex: &str, display: bool) -> FormulaHtml {
        let formula = match marklore_math::layout(tex, display) {
            Ok(f) => f,
            Err(err) => {
                return FormulaHtml {
                    html: format!(
                        r#"<span class="math-error" title="{}">{}</span>"#,
                        escape_html(&err),
                        escape_html(tex)
                    ),
                    warning: Some(tex.to_string()),
                };
            }
        };

        self.used_svg = true;
        let above = formula.height().max(formula.tag.as_ref().map_or(0.0, |t| t.height));
        let below = formula.depth().max(formula.tag.as_ref().map_or(0.0, |t| t.depth));
        let h = (above + below).max(0.001);
        // Formula and number are as high as each other and share a baseline.
        let open_svg = |svg: &mut String, label: &str, w: f64| {
            let w = w.max(0.001);
            let vw = w * 1000.0;
            let vh = h * 1000.0;
            let _ = write!(
                svg,
                r#"<svg class="ratex-svg" {label} width="{w:.4}em" height="{h:.4}em" viewBox="0 0 {vw:.2} {vh:.2}" style="vertical-align:{:.4}em;overflow:visible">"#,
                -below
            );
        };

        let mut svg = String::new();
        let plain_label = self.pdf.then(|| formula.plain_text()).filter(|s| !s.is_empty());
        let aria_label = plain_label.as_deref().unwrap_or(tex);
        open_svg(&mut svg, &format!(r#"role="img" aria-label="{}""#, escape_html(aria_label)), formula.width());

        let cjk_div = if display { self.display_scale } else { self.inline_scale };
        self.write_svg_items(&mut svg, &formula.list.items, 0.0, above - formula.height(), cjk_div);
        svg.push_str("</svg>");
        // The number is a drawing of its own, which `RATEX_SVG_CSS` puts at the
        // right margin; its left edge holds the gap to the formula.
        let mut tagged = "";
        if let Some(tag) = &formula.tag {
            let gap = marklore_math::tag_gap_em(tag);
            open_svg(&mut svg, r#"aria-hidden="true""#, gap + tag.width);
            self.write_svg_items(&mut svg, &tag.items, gap, above - tag.height, cjk_div);
            svg.push_str("</svg>");
            tagged = " katex-tagged";
        }
        let html = if display {
            format!(r#"<span class="katex-display{tagged}"><span class="katex">{svg}</span></span>"#)
        } else {
            format!(r#"<span class="katex">{svg}</span>"#)
        };
        FormulaHtml { html, warning: None }
    }

    fn extra_css(&self) -> String {
        let mut out = String::new();
        self.collect_katex_fonts(|_, family, weight, style, bytes| {
            let b64 = base64_encode(bytes);
            let _ = writeln!(
                out,
                "@font-face{{font-family:'KaTeX_{family}';font-weight:{weight};font-style:{style};src:url(data:font/ttf;base64,{b64}) format(\"truetype\")}}"
            );
        });
        if self.used_svg {
            out.push_str(RATEX_SVG_CSS);
        }
        out
    }

    fn extra_font_files(&self) -> (Vec<ExportFontFile>, String) {
        let mut files = Vec::new();
        self.collect_katex_fonts(|file_name, family, weight, style, bytes| {
            let css_rule = format!(
                "@font-face{{font-family:'KaTeX_{family}';font-weight:{weight};font-style:{style};src:url(\"fonts/{file_name}\") format(\"truetype\")}}"
            );
            files.push(ExportFontFile {
                file_name: file_name.to_string(),
                bytes: bytes.to_vec(),
                css_rule,
            });
        });
        let css = if self.used_svg {
            RATEX_SVG_CSS.to_string()
        } else {
            String::new()
        };
        (files, css)
    }

    fn extra_notices(&self) -> Option<&'static str> {
        (self.used_svg || !self.used_fonts.is_empty()).then_some(MATH_THIRD_PARTY_NOTICES)
    }
}

pub struct GateCodeHighlighter;

impl CodeHighlighter for GateCodeHighlighter {
    fn highlight(&self, lang: &str, code: &str) -> Option<String> {
        crate::highlight::highlight_to_html(lang, code)
    }
}

fn is_index_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(marklore_core::treeops::is_index_name)
}

pub fn export_options_for(note_path: Option<&Path>, settings: &Settings, dpr: f32) -> ExportOptions {
    export_options_for_index_title(note_path, None, settings, dpr)
}

pub fn export_options_for_index_title(
    note_path: Option<&Path>,
    index_title: Option<&str>,
    settings: &Settings,
    dpr: f32,
) -> ExportOptions {
    let name = note_path
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| {
            let idx = if is_index_path(p) {
                index_title
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| marklore_core::library::index_page_label(p))
            } else {
                None
            };
            idx.or_else(|| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled.md".to_string());
    let typeface = match settings.typeface {
        Typeface::Serif => ExportTypeface::Serif,
        Typeface::SerifLiterata => ExportTypeface::SerifLiterata,
        Typeface::Kai => ExportTypeface::Kai,
        Typeface::Balanced => ExportTypeface::Balanced,
        Typeface::Yahei => ExportTypeface::Yahei,
        Typeface::Classic => ExportTypeface::Classic,
        Typeface::Book => ExportTypeface::Book,
        Typeface::System => ExportTypeface::System,
    };
    let (wght, bold_weight, heading_weight) = if settings.typeface.is_serif_pairing() {
        // Exported HTML/PDF pages always render on the light print palette,
        // independent of the app's UI theme (matches Electron src/export.js).
        let sw = serif_weights_for(settings.weight, Theme::Light);
        (sw.body.weight, sw.strong.weight, sw.heading.weight)
    } else {
        let wght = reading_weight(settings.weight, dpr, settings.theme, settings.typeface);
        let bold = emphasis_weight(wght);
        (wght, bold, bold)
    };
    let static_weight = body_font_weight(wght);
    let reading_style = match settings.reading_style {
        ReadingStyle::Relaxed => ExportReadingStyle::Relaxed,
        ReadingStyle::Standard => ExportReadingStyle::Standard,
        ReadingStyle::Compact => ExportReadingStyle::Compact,
    };
    let table_style = match settings.table_style {
        TableStyle::Soft => ExportTableStyle::Soft,
        TableStyle::Plain => ExportTableStyle::Plain,
        TableStyle::Grid => ExportTableStyle::Grid,
    };
    let table_width = match settings.table_width {
        TableWidth::Auto => ExportTableWidth::Auto,
        TableWidth::Full => ExportTableWidth::Full,
    };
    let math_scales = Some(if settings.typeface.is_serif_pairing() {
        (marklore_math::MATH_SCALE_SERIF_INLINE, marklore_math::MATH_SCALE_SERIF_DISPLAY)
    } else {
        (marklore_math::MATH_SCALE_SANS_INLINE, marklore_math::MATH_SCALE_SANS_DISPLAY)
    });

    ExportOptions {
        name,
        note_path: note_path.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf),
        toc: settings.export_toc,
        pdf: false,
        interactive_folds: settings.export_interactive_folds,
        pdf_expand_folds: settings.export_pdf_expand_folds,
        theme: settings.export_theme.resolve(settings.theme),
        paper_size: settings.export_paper_size,
        typeface,
        built_in_cjk: matches!(typeface, ExportTypeface::Balanced | ExportTypeface::Serif | ExportTypeface::SerifLiterata),
        reading_cjk: settings.reading_cjk.clone(),
        reading_latin: settings.reading_latin.clone(),
        code_font: settings.code_font.as_str().to_string(),
        code_family: settings.code_family.clone(),
        has_literata: crate::fonts::is_ready("literata"),
        has_kai: crate::fonts::is_ready("lxgw-wenkai-screen"),
        has_sans_sc: crate::fonts::is_ready("noto-sans-sc"),
        has_serif_sc: crate::fonts::is_ready("noto-serif-sc"),
        has_maple: crate::fonts::is_ready("maple-mono-cn"),
        wght,
        static_weight,
        bold_weight,
        heading_weight,
        reading_style,
        table_style,
        table_width,
        math_scales,
        notices: THIRD_PARTY_NOTICES.to_string(),
        include_notices: true,
        image_grants: marklore_core::images::ImageGrants::default(),
        library_roots: Vec::new(),
        ..Default::default()
    }
}

struct GateExportAssets<'a> {
    opts: &'a ExportOptions,
    note_prefix: String,
    diagram_id: usize,
}

impl ExportAssets for GateExportAssets<'_> {
    fn font_css(&self, opts: &ExportOptions, text: &BTreeSet<char>, heavy: &BTreeSet<char>) -> String {
        export_fonts::font_css(opts, text, heavy)
    }

    fn font_files(&self, opts: &ExportOptions, text: &BTreeSet<char>, heavy: &BTreeSet<char>) -> Vec<ExportFontFile> {
        export_fonts::font_files(opts, text, heavy)
    }

    fn set_note_prefix(&mut self, prefix: &str) {
        self.note_prefix = prefix.to_string();
        self.diagram_id = 0;
    }

    fn mermaid_svg(&mut self, source: &str) -> Option<Result<String, String>> {
        if diagram::too_long(source) {
            return Some(Err(marklore_core::i18n::t(diagram::TOO_LONG).to_string()));
        }
        self.diagram_id += 1;
        let id = if self.note_prefix.is_empty() {
            format!("folio-diagram-{}-", self.diagram_id)
        } else {
            format!("folio-diagram-{}-{}-", self.note_prefix, self.diagram_id)
        };
        // Match the reading view's 680 px article column, UI font stack, and
        // the light palette (PDF prints it on white paper in either theme, as
        // the print CSS does). A dark page prints light, so its diagrams keep
        // the variables that `.diagram` sets from the page's own colours.
        let font_px = (16.0 * diagram::FONT_SHARE).round();
        let options = diagram::options_json(font_px, 680.0, &id);
        let follows_page = self.opts.theme == ExportTheme::Dark && !self.opts.pdf;
        let mut theme = ThemeVars::for_theme(Theme::Light);
        if self.opts.pdf {
            let white = DiagramColor::from_hsla(gpui::white());
            theme.bg = white;
            theme.surface = white;
        }
        Some(ondine_compiler::render(source, &options, 0.0)
            .map(|render| {
                if follows_page { render.svg } else { diagram::resolve_svg(&render.svg, &theme, font_px) }
            })
            .map_err(|error| diagram::error_message(&error.message)))
    }
}

fn append_export_notice(html: &mut String, extra: &str) -> Result<(), ExportError> {
    const MARKER: &str = "</template></body></html>";
    let Some(pos) = html.rfind(MARKER) else {
        return Ok(());
    };
    let escaped = escape_html(extra);
    let prefix = if html[..pos].ends_with('>') { "" } else { "\n\n" };
    html.insert_str(pos, &format!("{prefix}{escaped}"));
    if html.len() > MAX_EXPORT_BYTES {
        return Err(ExportError::new(t("导出内容过大（上限 96 MB）")));
    }
    Ok(())
}

fn render_document(markdown: &str, opts: &ExportOptions) -> Result<ExportResult, ExportError> {
    let mut formulas = RatexFormulaRenderer::for_options(opts, opts.pdf);
    let mut assets = GateExportAssets { opts, note_prefix: String::new(), diagram_id: 0 };
    let mut result =
        export_html_document_with_assets(markdown, opts, &mut formulas, &GateCodeHighlighter, &mut assets)?;
    if opts.include_notices && (formulas.used_svg || !formulas.used_fonts.is_empty()) {
        append_export_notice(&mut result.html, MATH_THIRD_PARTY_NOTICES)?;
    }
    Ok(result)
}

pub(crate) fn render_pdf_html(markdown: &str, opts: &ExportOptions) -> Result<ExportResult, ExportError> {
    let mut opts = opts.clone();
    opts.toc = false; // Chromium supplies the PDF outline.
    // As Electron: the bundled Chinese faces go into HTML only; PDF uses the
    // installed ones.
    opts.built_in_cjk = false;
    opts.pdf = true;
    render_document(markdown, &opts)
}

/// Returns `doc`'s saved Markdown with each `<details>` opening tag's `open`
/// attribute rewritten to match the live fold state; every other byte is kept
/// as saved. Uses the opening tag spans produced by the parser directly.
pub(crate) fn export_markdown_with_live_folds(doc: &marklore_core::Document) -> String {
    use marklore_core::edit::{Step, TextPath};
    use marklore_core::Block;

    // The wanted `open` state of each `<details>` override in `block`:
    // `(steps, raw_fold_index, open)`.
    fn wanted(
        doc: &marklore_core::Document,
        block: &Block,
        path: &mut TextPath,
        out: &mut Vec<(Vec<Step>, Option<usize>, bool)>,
    ) {
        let child = |step: Step, b: &Block, path: &mut TextPath, out: &mut Vec<(Vec<Step>, Option<usize>, bool)>| {
            path.steps.push(step);
            wanted(doc, b, path, out);
            path.steps.pop();
        };
        match block {
            Block::Details { fold, children } => {
                out.push((path.steps.clone(), None, !fold.folded));
                for (i, b) in children.iter().enumerate() {
                    child(Step::Details(i), b, path, out);
                }
            }
            Block::Quote(children) => {
                for (i, b) in children.iter().enumerate() {
                    child(Step::Quote(i), b, path, out);
                }
            }
            Block::List { items, .. } => {
                for (ii, item) in items.iter().enumerate() {
                    for (bi, b) in item.blocks.iter().enumerate() {
                        child(Step::List(ii, bi), b, path, out);
                    }
                }
            }
            Block::Columns(cols) => {
                for (ci, col) in cols.iter().enumerate() {
                    for (bi, b) in col.blocks.iter().enumerate() {
                        child(Step::Column(ci, bi), b, path, out);
                    }
                }
            }
            Block::Raw { .. } => {
                let overrides = doc.html_details_overrides(path);
                for (ix, open) in overrides {
                    out.push((path.steps.clone(), Some(ix), open));
                }
            }
            _ => {}
        }
    }

    let (saved, ranges) = doc.save_with_ranges();
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (ix, entry) in doc.blocks.iter().enumerate() {
        let mut want = Vec::new();
        let mut path = TextPath { block: ix, steps: Vec::new(), cell: None };
        wanted(doc, &entry.block, &mut path, &mut want);
        let Some(range) = ranges.get(ix).filter(|_| !want.is_empty()) else {
            continue;
        };
        if matches!(entry.block, Block::Raw { .. }) {
            let Some(texts) = doc.raw_texts(&TextPath::top(ix)) else {
                continue;
            };
            for (_, raw_ix, open) in want {
                if let Some(raw_ix) = raw_ix
                    && let Some(local) = texts.fold_tag(raw_ix)
                {
                    let tag = range.start + local.start..range.start + local.end;
                    if let Some(new_tag) = saved.get(tag.clone()).and_then(|s| set_details_open(s, open)) {
                        edits.push((tag, new_tag));
                    }
                }
            }
        } else {
            let Some(block_src) = saved.get(range.clone()) else {
                continue;
            };
            let tags = marklore_core::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
                marklore_core::read::block_fold_tags(block_src)
            });
            for (steps, raw_ix, open) in want {
                if let Some(local) = tags.get(&(steps, raw_ix)) {
                    let tag = range.start + local.start..range.start + local.end;
                    if let Some(new_tag) = saved.get(tag.clone()).and_then(|s| set_details_open(s, open)) {
                        edits.push((tag, new_tag));
                    }
                }
            }
        }
    }
    edits.sort_by_key(|(tag, _)| tag.start);
    let mut out = String::with_capacity(saved.len() + 8 * edits.len());
    let mut copied = 0;
    for (tag, new_tag) in edits {
        if tag.start < copied {
            continue;
        }
        out.push_str(&saved[copied..tag.start]);
        out.push_str(&new_tag);
        copied = tag.end;
    }
    out.push_str(&saved[copied..]);
    out
}

/// Raw HTML spans belonging to one CommonMark block scope (one `HtmlBlock`, or
/// one block-delimited inline HTML run). Scanning each scope on its own keeps
/// an unclosed `<!--` or `<script>` from pairing across blocks.
#[cfg(test)]
struct HtmlScope {
    range: std::ops::Range<usize>,
    spans: Vec<std::ops::Range<usize>>,
}

/// Raw HTML spans in `markdown`, grouped by CommonMark block scope and read as
/// the exporter reads them: formulas masked first (same byte length), so a tag
/// written inside a formula is not HTML, and each column of a container on
/// its own, so nothing left open in one column reaches into the next.
#[cfg(test)]
fn markdown_html_spans(markdown: &str) -> Vec<HtmlScope> {
    let mut scopes = Vec::new();
    push_html_spans(markdown, 0..markdown.len(), 0, &mut scopes);
    scopes
}

/// `markdown_html_spans` of the bytes `at`, which stand in `depth` columns.
#[cfg(test)]
fn push_html_spans(markdown: &str, at: std::ops::Range<usize>, depth: usize, scopes: &mut Vec<HtmlScope>) {
    use marklore_core::columns::{Containers, MAX_COL_DEPTH};
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let (base, markdown_all, markdown) = (at.start, markdown, &markdown[at]);
    let opts = Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let masked = marklore_core::mathdelim::mask_for_export(markdown)
        .map(|m| marklore_core::export::restore_raw_html_math(markdown, m).0);
    let src = masked.as_deref().unwrap_or(markdown);
    let mut cur_spans: Vec<std::ops::Range<usize>> = Vec::new();
    let mut in_html_block = false;
    let flush = |scopes: &mut Vec<HtmlScope>, spans: &mut Vec<std::ops::Range<usize>>| {
        if let (Some(first), Some(last)) = (spans.first(), spans.last()) {
            let range = first.start..last.end;
            scopes.push(HtmlScope { range, spans: std::mem::take(spans) });
        }
    };
    let is_inline_start = |tag: &Tag<'_>| {
        matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Link { .. }
                | Tag::Image { .. }
                | Tag::Superscript
                | Tag::Subscript
        )
    };
    let is_inline_end = |tag: &TagEnd| {
        matches!(
            tag,
            TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image
                | TagEnd::Superscript
                | TagEnd::Subscript
        )
    };
    let events: Vec<_> = Parser::new_ext(src, opts).into_offset_iter().collect();
    // A container is read as columns only when a block beside its first one
    // ends where it does: the end of another list item or quote is none.
    let mut open = Vec::new();
    let mut parents = Vec::with_capacity(events.len());
    let mut ends = HashSet::new();
    for (i, (event, range)) in events.iter().enumerate() {
        if matches!(event, Event::End(_)) {
            open.pop();
        }
        let parent = open.last().copied();
        parents.push(parent);
        if matches!(event, Event::Start(_)) {
            open.push(i);
        } else {
            // Only the event's own text is searched: many events may be one blank line each.
            let text = src[range.clone()].trim_end_matches(['\n', '\r']).len();
            if text > 0 {
                ends.insert((parent, range.start + text));
            }
        }
    }
    let containers = Containers::new(markdown);
    let mut read_to = 0;
    for ((event, range), parent) in events.into_iter().zip(parents) {
        if range.start < read_to {
            continue;
        }
        let range = base + range.start..base + range.end;
        match event {
            Event::Start(Tag::HtmlBlock) => {
                flush(scopes, &mut cur_spans);
                let columns = (depth < MAX_COL_DEPTH).then(|| containers.bodies_at(range.start - base)).flatten();
                if let Some((bodies, end)) = columns.filter(|(_, end)| ends.contains(&(parent, *end))) {
                    for body in bodies {
                        push_html_spans(markdown_all, base + body.start..base + body.end, depth + 1, scopes);
                    }
                    read_to = end;
                    continue;
                }
                in_html_block = true;
            }
            Event::End(TagEnd::HtmlBlock) => {
                flush(scopes, &mut cur_spans);
                in_html_block = false;
            }
            Event::Html(_) => {
                if in_html_block {
                    cur_spans.push(range);
                } else {
                    flush(scopes, &mut cur_spans);
                    scopes.push(HtmlScope { range: range.clone(), spans: vec![range] });
                }
            }
            Event::InlineHtml(_) => cur_spans.push(range),
            Event::Start(ref tag) if !is_inline_start(tag) => flush(scopes, &mut cur_spans),
            Event::End(ref tag) if !is_inline_end(tag) => flush(scopes, &mut cur_spans),
            _ => {}
        }
    }
    flush(scopes, &mut cur_spans);
}

/// The `<details …>` start tags that begin inside `range` and inside one of
/// `scopes` (ordered, non-overlapping CommonMark block scopes), in order.
/// Scans each overlapping scope independently with
/// `marklore_core::export::scan_html_parts` so fold matching and HTML
/// sanitization share one scanner and the same block boundaries.
#[cfg(test)]
fn details_start_tags(
    text: &str,
    range: std::ops::Range<usize>,
    scopes: &[HtmlScope],
) -> Vec<std::ops::Range<usize>> {
    const RAW_TAGS: &[&str] = &[
        "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "plaintext",
    ];
    let limit = range.end.min(text.len());
    let first = scopes.partition_point(|s| s.range.end <= range.start);
    let mut tags = Vec::new();
    for scope in &scopes[first..] {
        if scope.range.start >= limit {
            break;
        }
        let start = scope.range.start.max(range.start);
        let end = scope.range.end.min(limit);
        if start >= end {
            continue;
        }
        let spans = &scope.spans;
        let in_html = |i: usize| {
            let idx = spans.partition_point(|r| r.end <= i);
            spans.get(idx).is_some_and(|r| r.contains(&i))
        };
        for part in marklore_core::export::scan_html_parts(&text[start..end], RAW_TAGS, |off| {
            in_html(start + off)
        }) {
            if let Some((false, ref tag, _)) = part.tag
                && tag == "details"
            {
                tags.push(start + part.range.start..start + part.range.end);
            }
        }
    }
    tags
}

/// Whether `tag` starts with `<details` followed by a tag boundary and ends with `>`.
fn is_details_open_tag(tag: &str) -> bool {
    let at = "<details".len();
    tag.len() > at
        && tag.is_char_boundary(at)
        && tag[..at].eq_ignore_ascii_case("<details")
        && matches!(tag.as_bytes()[at], b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
        && tag.ends_with('>')
}

/// The span of a `<details …>` tag's `open` attribute, with the whitespace
/// before it and any value. Attribute values (`title="open"`) never count.
fn details_open_attr(tag: &str) -> Option<std::ops::Range<usize>> {
    if !is_details_open_tag(tag) {
        return None;
    }
    let b = tag.as_bytes();
    let n = b.len();
    let mut i = "<details".len();
    loop {
        let lead = i;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n || b[i] == b'>' {
            return None;
        }
        let name_start = i;
        while i < n && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        if i == name_start {
            i += 1; // A stray `/` or `=`.
            continue;
        }
        let name_end = i;
        let mut j = i;
        while j < n && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < n && b[j] == b'=' {
            j += 1;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < n && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                j += 1;
                while j < n && b[j] != q {
                    j += 1;
                }
                j = (j + 1).min(n);
            } else {
                while j < n && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
            }
            i = j;
        }
        if tag[name_start..name_end].eq_ignore_ascii_case("open") {
            return Some(lead..i);
        }
    }
}

/// `tag` with its `open` attribute added or removed, or `None` if it
/// already says `open`.
fn set_details_open(tag: &str, open: bool) -> Option<String> {
    if !is_details_open_tag(tag) {
        return None;
    }
    let at = "<details".len();
    match (details_open_attr(tag), open) {
        (None, true) => Some(format!("{} open{}", &tag[..at], &tag[at..])),
        (Some(span), false) => Some(format!("{}{}", &tag[..span.start], &tag[span.end..])),
        _ => None,
    }
}

/// The note's folded section headings as positions among its
/// `outline::section_headings` (what `ExportOptions::folded_headings` holds),
/// from the editor's fold keys.
pub(crate) fn folded_heading_ordinals(
    doc: &marklore_core::Document,
    folded: &HashSet<String>,
) -> HashSet<usize> {
    if folded.is_empty() {
        return Default::default();
    }
    marklore_core::outline::section_headings(doc)
        .into_iter()
        .enumerate()
        .filter_map(|(k, (_, _, key))| folded.contains(&key).then_some(k))
        .collect()
}

/// An open note as it looks now: Markdown with its folds' live state and its
/// folded section headings.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveNote {
    pub markdown: String,
    pub folded_headings: HashSet<usize>,
}

impl LiveNote {
    /// `base` is the note's text to export. The live `<details>` states apply
    /// only while it is what the document saves; otherwise (Source edits the
    /// document has not read yet) the fold keys are matched against `base`.
    pub(crate) fn of(doc: &marklore_core::Document, folded: &HashSet<String>, base: String) -> Self {
        if base == doc.save() {
            return Self { markdown: export_markdown_with_live_folds(doc), folded_headings: folded_heading_ordinals(doc, folded) };
        }
        let folded_headings = folded_heading_ordinals(&marklore_core::Document::open(&base), folded);
        Self { markdown: base, folded_headings }
    }
}

/// The last look at `cancel`, right before the destination is written.
fn stop_if_cancelled(cancel: Option<&AtomicBool>) -> Result<(), ExportError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ExportError::cancelled());
    }
    Ok(())
}

pub fn export_note_to_file(
    markdown: &str,
    dest: &Path,
    opts: &ExportOptions,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
) -> Result<ExportResult, ExportError> {
    let result = render_document(markdown, opts)?;
    stop_if_cancelled(cancel)?;
    validate_and_write_html(dest, &result.html, open_note_paths)?;
    Ok(result)
}

pub fn export_note_to_pdf(
    chromium: &Path,
    markdown: &str,
    dest: &Path,
    opts: &ExportOptions,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
) -> Result<ExportResult, ExportError> {
    if !dest.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
        return Err(ExportError::new(t("请选择 .pdf 导出文件")));
    }
    let destination = ExportDestination::capture(dest, open_note_paths)?;
    let result = render_pdf_html(markdown, opts)?;
    let bytes = pdf_print::print(chromium, &result.html, cancel)?;
    stop_if_cancelled(cancel)?;
    destination.write(&bytes)?;
    Ok(result)
}

pub fn render_multi_document(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    opts: &MultiExportOptions,
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<MultiExportResult, ExportError> {
    let mut formulas = RatexFormulaRenderer::for_options(&opts.export, opts.export.pdf);
    let mut assets = GateExportAssets {
        opts: &opts.export,
        note_prefix: String::new(),
        diagram_id: 0,
    };
    let mut result = export_multi_html_document_with_assets(
        plan,
        open_drafts,
        opts,
        &mut formulas,
        &GateCodeHighlighter,
        &mut assets,
        cancel,
        on_progress,
    )?;
    if opts.export.include_notices && (formulas.used_svg || !formulas.used_fonts.is_empty()) {
        append_export_notice(&mut result.html, MATH_THIRD_PARTY_NOTICES)?;
    }
    Ok(result)
}

pub(crate) fn render_multi_pdf_html(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    opts: &MultiExportOptions,
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<MultiExportResult, ExportError> {
    let mut pdf_opts = opts.clone();
    pdf_opts.export.toc = false;
    pdf_opts.export.built_in_cjk = false;
    pdf_opts.export.pdf = true;
    render_multi_document(plan, open_drafts, &pdf_opts, cancel, on_progress)
}

pub fn export_multi_to_file(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest: &Path,
    opts: &MultiExportOptions,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<MultiExportResult, ExportError> {
    let result = render_multi_document(plan, open_drafts, opts, cancel, on_progress)?;
    validate_and_write_html(dest, &result.html, open_note_paths)?;
    Ok(result)
}

pub fn export_multi_to_pdf(
    chromium: &Path,
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest: &Path,
    opts: &MultiExportOptions,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<MultiExportResult, ExportError> {
    if !dest.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
        return Err(ExportError::new(t("请选择 .pdf 导出文件")));
    }
    let destination = ExportDestination::capture(dest, open_note_paths)?;
    let result = render_multi_pdf_html(plan, open_drafts, opts, cancel, on_progress)?;
    let timeout_ms = pdf_print::timeout_ms_for_notes(plan.note_count);
    let bytes = pdf_print::print_with_options(chromium, &result.html, timeout_ms, cancel)?;
    destination.write(&bytes)?;
    Ok(result)
}

pub fn export_multi_to_folder(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest_dir: &Path,
    opts: &MultiExportOptions,
    base_root: Option<&Path>,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<FolderExportResult, ExportError> {
    let mut formulas = RatexFormulaRenderer::for_options(&opts.export, false);
    let mut assets = GateExportAssets {
        opts: &opts.export,
        note_prefix: String::new(),
        diagram_id: 0,
    };
    export_multi_html_folder_with_assets(
        plan,
        open_drafts,
        dest_dir,
        opts,
        base_root,
        open_note_paths,
        &mut formulas,
        &GateCodeHighlighter,
        &mut assets,
        cancel,
        on_progress,
    )
}

pub fn export_multi_to_zip(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest_zip: &Path,
    opts: &MultiExportOptions,
    base_root: Option<&Path>,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<FolderExportResult, ExportError> {
    let mut formulas = RatexFormulaRenderer::for_options(&opts.export, false);
    let mut assets = GateExportAssets {
        opts: &opts.export,
        note_prefix: String::new(),
        diagram_id: 0,
    };
    export_multi_html_zip_with_assets(
        plan,
        open_drafts,
        dest_zip,
        opts,
        base_root,
        open_note_paths,
        &mut formulas,
        &GateCodeHighlighter,
        &mut assets,
        cancel,
        on_progress,
    )
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
