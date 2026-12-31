#[cfg(test)]
mod suite {
    use super::super::*;

    #[test]
    fn ratex_svg_embeds_only_used_katex_fonts_and_highlights_code() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let math_free = render_document("# Plain\n\nHello\n", &opts).unwrap();
        assert!(!math_free.html.contains("data:font/ttf;base64,"));
        assert!(!math_free.html.contains("ratex-svg"));

        let rich = render_document(
            "# Math\n\nInline $E = mc^2$.\n\n$$\n\\frac{1}{3}\n$$\n\n```rust\nfn main() { let x = 1; }\n```\n",
            &opts,
        )
        .unwrap();
        assert!(rich.html.contains(r#"<svg class="ratex-svg""#));
        assert!(rich.html.contains("data:font/ttf;base64,"));
        assert!(rich.html.contains(r#"<span class="hljs-keyword">fn</span>"#));
        assert!(rich.html.contains(r#"<span class="hljs-number">1</span>"#));
        assert!(rich.warnings.is_empty());
    }

    #[test]
    fn a_formula_with_a_number_is_centred_and_the_number_is_at_the_right_margin() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let formula = marklore_math::layout(r"x = 1 \tag{1}", true).unwrap();
        let tag = formula.tag.as_ref().unwrap();
        let number_width = marklore_math::tag_gap_em(tag) + tag.width;
        let tagged = "$$\nx = 1 \\tag{1}\n$$\n";
        for res in [render_document(tagged, &opts).unwrap(), render_pdf_html(tagged, &opts).unwrap()] {
            // The formula's own drawing is as wide as the formula alone, so it can be centred.
            let at = res.html.find(r#"<span class="katex-display katex-tagged">"#).unwrap();
            let block = &res.html[at..at + res.html[at..].find("</div>").unwrap()];
            let drawings: Vec<&str> = block.split("<svg ").skip(1).collect();
            assert_eq!(drawings.len(), 2, "{block}");
            assert!(drawings[0].contains(&format!(r#" width="{:.4}em""#, formula.width())), "{block}");
            assert!(drawings[1].contains(&format!(r#"aria-hidden="true" width="{number_width:.4}em""#)), "{block}");
            assert!(res.html.contains(".katex-tagged>.katex{display:grid;grid-template-columns:1fr auto 1fr}"));
            assert!(res.html.contains(".katex-tagged .ratex-svg:last-child{justify-self:end}"));
        }

        let plain = render_document("$$\nx = 1\n$$\n", &opts).unwrap().html;
        assert!(plain.contains(r#"<span class="katex-display"><span class="katex"><svg class="ratex-svg" role="img""#));
        assert_eq!(plain.matches(r#"<svg class="ratex-svg""#).count(), 1);
    }

    #[test]
    fn broken_formula_emits_math_error_and_warning() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let bad = render_document("Broken $\\frac{1}$ here\n", &opts).unwrap();
        assert!(bad.html.contains(r#"<span class="math-error""#));
        assert_eq!(bad.warnings, vec!["\\frac{1}".to_string()]);
    }

    #[test]
    fn mermaid_exports_two_inline_svgs_and_an_escaped_error() {
        let mut s = Settings::default();
        s.typeface = Typeface::Serif;
        let opts = export_options_for(None, &s, 1.0);
        let md = concat!(
            "```mermaid\nflowchart LR\nA[开始] --> B[End]\n```\n\n",
            "~~~Mermaid\nsequenceDiagram\nAlice->>Bob: Hi\n~~~\n\n",
            "```mermaid\n<invalid>\n```\n",
        );
        let result = render_document(md, &opts).unwrap();
        assert_eq!(result.html.matches("class=\"language-mermaid\" hidden").count(), 2);
        assert!(result.html.contains("ondine-flowchart"));
        assert!(result.html.contains("ondine-sequence"));
        assert!(result.html.contains("'Microsoft YaHei', 'PingFang SC', 'Segoe UI', sans-serif"));
        assert!(result.html.contains("#f5f4f0"));
        assert!(result.html.contains("<div class=\"diagram-error\">图表语法错误："));
        assert!(result.html.contains("&lt;invalid&gt;"));
        assert!(!result.html.contains("图表未渲染"));
        assert_eq!(result.warnings.len(), 1);

        let mut dark_opts = opts.clone();
        dark_opts.theme = marklore_core::export::ExportTheme::Dark;
        let dark_res = render_document("```mermaid\nflowchart LR\nA --> B\n```\n", &dark_opts).unwrap();
        assert!(dark_res.html.contains("#242428"));
        assert!(dark_res.html.contains("#d3d0ca"));

        let pdf_res = render_pdf_html("```mermaid\nflowchart LR\nA --> B\n```\n", &opts).unwrap();
        assert!(pdf_res.html.contains("#ffffff"));

        // A dark export still prints its diagrams on the light palette.
        let diagram_svg = |html: &str| {
            let at = html.find("ondine-flowchart").unwrap();
            let start = html[..at].rfind("<svg").unwrap();
            html[start..at + html[at..].find("</svg>").unwrap()].to_string()
        };
        let dark_pdf = render_pdf_html("```mermaid\nflowchart LR\nA --> B\n```\n", &dark_opts).unwrap();
        assert_eq!(diagram_svg(&dark_pdf.html), diagram_svg(&pdf_res.html));
    }

    #[test]
    fn diagrams_of_a_dark_page_take_its_colours_on_screen_and_in_print() {
        let mut opts = export_options_for(None, &Settings::default(), 1.0);
        let md = "```mermaid\nflowchart LR\nA --> B\n```\n";
        let drawing = |opts: &marklore_core::export::ExportOptions| {
            let html = render_document(md, opts).unwrap().html;
            let at = html.find("<div class=\"diagram\">").unwrap();
            let svg = html[at..at + html[at..].find("</svg>").unwrap()].to_string();
            (html, svg)
        };
        opts.theme = marklore_core::export::ExportTheme::Dark;
        let (html, svg) = drawing(&opts);
        // The page's dark colours are not written into the drawing; it asks for the page's.
        let dark = ThemeVars::for_theme(Theme::Dark);
        for color in [dark.bg, dark.fg, dark.accent, dark.muted, dark.line, dark.border, dark.surface_alt] {
            assert!(!svg.contains(&color.css()), "{} in {svg}", color.css());
        }
        assert!(svg.contains("var(--ondine-bg,") && svg.contains("var(--ondine-fg,"), "{svg}");
        for decl in ["--ondine-bg: var(--reading-paper);", "--ondine-fg: var(--reading-ink);"] {
            assert!(html.contains(decl), "{decl}");
        }
        // Printed, the page's colours are the light ones.
        let print = html.split_once("@media print {\n  html {\n    color-scheme: light;").unwrap().1;
        let print = print.split_once("\n}\n").unwrap().0;
        for decl in ["--reading-ink: #242424;", "--reading-paper: #fff;"] {
            assert!(print.contains(decl), "{decl}");
        }

        // A light page prints as it is: its drawing holds the colours themselves.
        opts.theme = marklore_core::export::ExportTheme::Light;
        let (_, svg) = drawing(&opts);
        assert!(svg.contains(&ThemeVars::for_theme(Theme::Light).fg.css()), "{svg}");
        assert!(!svg.contains("var(--"), "{svg}");
    }

    #[test]
    fn serif_export_matches_electron_weights_size_adjust_and_cjk_pins() {
        let mut light = Settings::default();
        light.typeface = Typeface::Serif;
        let light_opts = export_options_for(None, &light, 1.0);
        assert_eq!((light_opts.wght, light_opts.bold_weight, light_opts.heading_weight), (400, 750, 725));
        let light_html = render_document("# 标题 Heading\n\n正文 **粗体 Bold** body\n", &light_opts)
            .unwrap()
            .html;
        assert!(light_html.contains("size-adjust:104%"));
        assert!(!light_html.contains("size-adjust:113%"));
        assert!(light_html.contains("font-weight:400} strong,b,th{font-weight:750} h1,h2,h3,h4,h5,h6{font-weight:725}"));

        // Exported pages always use the light print palette across UI themes and DPRs.
        let mut dark = Settings::default();
        dark.typeface = Typeface::Serif;
        dark.theme = crate::theme::Theme::Dark;
        for dpr in [1.0, 1.5, 2.0, 3.5] {
            let o = export_options_for(None, &dark, dpr);
            assert_eq!((o.wght, o.bold_weight, o.heading_weight), (400, 750, 725));
        }

        // Explicit weight steps retain serif_weights offsets.
        let mut step = Settings::default();
        step.typeface = Typeface::Serif;
        step.weight = crate::settings::TextWeight::Step(450);
        let step_opts = export_options_for(None, &step, 1.0);
        assert_eq!((step_opts.wght, step_opts.bold_weight, step_opts.heading_weight), (450, 600, 575));

        let mut balanced = Settings::default();
        balanced.typeface = Typeface::Balanced;
        let bal_opts = export_options_for(None, &balanced, 1.0);
        assert_eq!((bal_opts.wght, bal_opts.bold_weight, bal_opts.heading_weight), (450, 650, 650));
        let bal_html = render_document("# Heading\n\n**Bold**\n", &bal_opts).unwrap().html;
        assert!(bal_html.contains("font-weight:450} strong,b,th{font-weight:650} h1,h2,h3,h4,h5,h6{font-weight:650}"));
    }

    #[test]
    fn export_uses_math_scale_constants_and_reading_style_gaps() {
        let mut s = Settings::default();
        s.typeface = Typeface::Serif;
        let serif_opts = export_options_for(None, &s, 1.0);
        assert_eq!(
            serif_opts.math_scales,
            Some((marklore_math::MATH_SCALE_SERIF_INLINE, marklore_math::MATH_SCALE_SERIF_DISPLAY))
        );
        let serif_html = render_document("Inline $x$\n\n$$y$$\n\n$$z$$\n", &serif_opts).unwrap().html;
        assert!(serif_html.contains("--exp-math-y: calc(1.05em * var(--gap-scale));"));
        assert!(serif_html.contains("--exp-math-pair: calc(1.25em * var(--gap-scale));"));
        assert!(serif_html.contains("--pad-math-y: 0.125em;"));
        assert!(!serif_html.contains("--math-inline-scale:1.05;--math-display-scale:1.12"));

        s.reading_style = ReadingStyle::Relaxed;
        let relaxed_html = render_document("$$y$$", &export_options_for(None, &s, 1.0)).unwrap().html;
        assert!(relaxed_html.contains("--gap-scale:1.15"));

        s.reading_style = ReadingStyle::Compact;
        let compact_html = render_document("$$y$$", &export_options_for(None, &s, 1.0)).unwrap().html;
        assert!(compact_html.contains("--exp-math-y:0.95em;--exp-math-pair:0.95em;--pad-math-y:0.125em;"));

        s.typeface = Typeface::Balanced;
        s.reading_style = ReadingStyle::Standard;
        let sans_opts = export_options_for(None, &s, 1.0);
        assert_eq!(
            sans_opts.math_scales,
            Some((marklore_math::MATH_SCALE_SANS_INLINE, marklore_math::MATH_SCALE_SANS_DISPLAY))
        );
        let sans_html = render_document("Inline $x$", &sans_opts).unwrap().html;
        assert!(sans_html.contains(":root{--math-inline-scale:1.05;--math-display-scale:1.12}"));
    }

    #[test]
    fn serif_literata_kai_system_and_code_fonts_emit_expected_css_with_system_fallback() {
        let mut s = Settings::default();
        s.typeface = Typeface::SerifLiterata;
        let lit_opts = export_options_for(None, &s, 1.0);
        assert_eq!(lit_opts.typeface, ExportTypeface::SerifLiterata);
        let lit_html = render_document("# 标题\n\nText 正文\n", &lit_opts).unwrap().html;
        assert!(lit_html.contains(":root{--exp-lh:1.7}"));
        assert!(lit_html.contains("size-adjust:104%"));
        assert!(!lit_html.contains("--math-inline-scale:1.05"));

        s.typeface = Typeface::Kai;
        let kai_opts = export_options_for(None, &s, 1.0);
        assert_eq!(kai_opts.typeface, ExportTypeface::Kai);
        let kai_html = render_document("楷体测试", &kai_opts).unwrap().html;
        assert!(kai_html.contains("\"Kaiti SC\",KaiTi,STKaiti"));
        assert!(!kai_html.contains("Marklore WenKai"));

        s.typeface = Typeface::System;
        s.reading_cjk = "Source Han Sans SC".to_string();
        s.reading_latin = "Georgia".to_string();
        s.code_font = crate::settings::CodeFont::Maple;
        let sys_opts = export_options_for(None, &s, 1.0);
        let sys_html = render_document("Hello 中文 `code`", &sys_opts).unwrap().html;
        assert!(sys_html.contains(r#""Georgia","Source Han Sans SC""#));
        assert!(sys_html.contains("code,pre{font-family:\"Maple Mono CN\""));
    }

    #[test]
    fn pdf_html_strips_local_links_and_flattens_heading_math_aria_labels() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let md = concat!(
            "## 1 傅里叶变换 $\\mathcal{F}\\{f\\}(\\omega)$\n\n",
            "### 欧拉 $e^{i\\pi}+1=0$\n\n",
            "See [web](https://example.com), [hash](#1-傅里叶变换-mathcalffomega), and [local](other.md).\n",
        );
        let html_res = render_document(md, &opts).unwrap();
        assert!(html_res.html.contains(r#"aria-label="\mathcal{F}\{f\}(\omega)""#));
        assert!(html_res.html.contains(r#"<a href="other.md""#));

        let pdf_res = render_pdf_html(md, &opts).unwrap();
        assert!(pdf_res.html.contains(r#"aria-label="F{f}(ω)""#));
        assert!(pdf_res.html.contains(r#"aria-label="eiπ+1=0""#));
        assert!(!pdf_res.html.contains(r#"aria-label="\mathcal{F}"#));
        assert!(!pdf_res.html.contains("other.md"));
        assert!(pdf_res.html.contains("and local."));
        assert!(pdf_res.html.contains(r#"<a href="https://example.com""#));
        assert!(pdf_res.html.contains(r##"<a href="#1-傅里叶变换-mathcalffomega""##));
    }

    #[test]
    fn export_renders_app_properties_table_image_guard_and_popover_outline() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let md = "---\ntitle: 测试\ndate: 2026-11-24\ntags: [甲, 乙]\ndraft: true\n---\n\n## 一\n\n| 图 |\n| --- |\n| <img src=\"missing.png\" width=\"160\"> |\n\n## 二\n";
        let html = render_document(md, &opts).unwrap().html;
        assert!(html.contains(r#"<span class="fm-check fm-check-on" role="img" aria-label="是"></span>"#));
        assert!(html.contains("grid-template-columns: minmax(7em, 11em) minmax(0, 1fr)"));
        assert!(html.contains("article :is(td, th) img[width]:not([width$=\"%\"])"));
        assert!(html.contains(r#"class="export-toc-toggle" popovertarget="export-toc-panel""#));
        assert!(html.contains(r#"id="export-toc-panel" class="export-toc-panel" popover="auto""#));
        assert!(!html.contains("url(data:image/"));
    }

    #[test]
    fn export_includes_ratex_and_katex_notices_only_when_formulas_are_rendered() {
        fn licenses_template(html: &str) -> &str {
            let start = html.find(r#"<template id="folio-resource-licenses">"#).expect("licenses template start")
                + r#"<template id="folio-resource-licenses">"#.len();
            let end = html[start..].find("</template>").expect("licenses template end") + start;
            &html[start..end]
        }

        let opts = export_options_for(None, &Settings::default(), 1.0);
        let plain = render_document("# Plain\n\nHello\n", &opts).unwrap();
        assert!(!plain.html.contains("data:font/ttf;base64,"));
        let plain_lic = licenses_template(&plain.html);
        assert!(!plain_lic.contains("These TrueType fonts are taken from the KaTeX project"));

        let math_md = "Inline $E = mc^2$.\n";
        for res in [render_document(math_md, &opts).unwrap(), render_pdf_html(math_md, &opts).unwrap()] {
            assert!(res.html.contains("data:font/ttf;base64,"));
            let lic = licenses_template(&res.html);
            assert!(lic.contains("RaTeX (MIT License)"));
            assert!(lic.contains("Permission is hereby granted, free of charge"));
            assert!(lic.contains("These TrueType fonts are taken from the KaTeX project"));
            assert!(lic.contains("Design Science, Inc."));
            assert!(lic.contains("Khan Academy"));
            assert!(lic.contains("SIL OPEN FONT LICENSE Version 1.1"));
        }

        let mut no_notices = opts;
        no_notices.include_notices = false;
        let stripped = render_document(math_md, &no_notices).unwrap();
        assert!(licenses_template(&stripped.html).is_empty());
    }

    #[test]
    fn multi_export_prefixes_diagrams_embeds_math_once_and_scales_pdf_timeout() {
        use marklore_core::export_multi::{MultiExportOptions, plan_tab_group_export};
        use marklore_core::images::ImageGrants;

        let tabs = vec![
            (
                None,
                "First".to_string(),
                "# First\n\n$x^2$\n\n```mermaid\nflowchart LR\naccTitle: FirstChart\nA --> B\n```\n".to_string(),
            ),
            (
                None,
                "Second".to_string(),
                "# Second\n\n$\\frac{1}{2}$\n\n```mermaid\nflowchart LR\naccTitle: SecondChart\nC --> D\n```\n\nBroken $\\frac{1}$\n".to_string(),
            ),
        ];
        let plan = plan_tab_group_export(tabs);
        let opts = MultiExportOptions {
            title: "Group".to_string(),
            page_breaks: true,
            paged: false,
            library_roots: Vec::new(),
            image_grants: ImageGrants::default(),
            export: export_options_for(None, &Settings::default(), 1.0),
        };
        let res = render_multi_document(&plan, &std::collections::HashMap::new(), &opts, None, |_, _| {}).unwrap();
        assert!(res.html.contains("folio-diagram-n1-1-"));
        assert!(res.html.contains("folio-diagram-n2-1-"));
        let mut seen_ids = std::collections::HashSet::new();
        let mut rest = res.html.as_str();
        while let Some(pos) = rest.find(" id=\"") {
            let after = &rest[pos + 5..];
            if let Some(end) = after.find('"') {
                let id = &after[..end];
                assert!(seen_ids.insert(id.to_string()), "duplicate id {id}");
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        assert_eq!(res.html.matches(r#"<template id="folio-resource-licenses">"#).count(), 1);
        assert!(res.html.contains("math-error"));
        assert_eq!(res.warnings.len(), 1);
        assert_eq!(pdf_print::timeout_ms_for_notes(1), 30_500);
        assert_eq!(pdf_print::timeout_ms_for_notes(50), 55_000);
        assert_eq!(pdf_print::timeout_ms_for_notes(200), 120_000);
    }

    #[test]
    fn ratex_cjk_text_keeps_body_scaled_svg_font_size_in_html_and_pdf() {
        let mut s = Settings::default();
        s.typeface = Typeface::Serif;
        let opts = export_options_for(None, &s, 1.0);
        let md = "行内 $\\text{中文} + x$。\n\n$$\\text{高斯积分：}\\int_{-\\infty}^{+\\infty} e^{-x^2}\\,dx = \\sqrt{\\pi}$$\n";
        for res in [render_document(md, &opts).unwrap(), render_pdf_html(md, &opts).unwrap()] {
            // Inline serif (0.96): 1000 / 0.96 = 1041.67; display serif (1.06): 1000 / 1.06 = 943.40.
            assert!(res.html.contains(r#"class="cjk_fallback""#), "missing cjk_fallback SVG text");
            assert!(res.html.contains(r#"font-size="1041.67" fill="currentColor">中</text>"#), "inline CJK size mismatch");
            assert!(res.html.contains(r#"font-size="943.40" fill="currentColor">高</text>"#), "display CJK size mismatch");
            assert!(res.html.contains(".katex .cjk_fallback:not(text)"));
            assert!(res.html.contains(".katex-display .cjk_fallback:not(text)"));
        }

        s.typeface = Typeface::Balanced;
        let sans_opts = export_options_for(None, &s, 1.0);
        let sans_html = render_document(md, &sans_opts).unwrap().html;
        // Inline sans (1.05): 952.38; display sans (1.12): 892.86.
        assert!(sans_html.contains(r#"font-size="952.38" fill="currentColor">中</text>"#));
        assert!(sans_html.contains(r#"font-size="892.86" fill="currentColor">高</text>"#));
    }

    #[test]
    fn too_long_mermaid_exports_translated_error_message() {
        let opts = export_options_for(None, &Settings::default(), 1.0);
        let long_body = "A --> B\n".repeat(7_000);
        let md = format!("```mermaid\n{long_body}```\n");
        let res = render_document(&md, &opts).unwrap();
        assert!(
            res.html.contains(&format!("<div class=\"diagram-error\">{}</div>", diagram::TOO_LONG)),
            "expected diagram::TOO_LONG error in exported HTML"
        );
        assert_eq!(
            marklore_core::i18n::lookup_en(diagram::TOO_LONG),
            Some("The diagram is over 50,000 characters. Shorten it to view it")
        );
    }

    #[test]
    fn live_details_folds_and_theme_paper_options_feed_export() {
        let src = "# Top\n\n<details>\n<summary>Closed by default</summary>\n\nHidden body\n</details>\n\n<details open>\n<summary>Open by default</summary>\n\nShown body\n</details>\n";
        let mut doc = marklore_core::Document::open(src);
        let p0 = marklore_core::edit::TextPath { block: 1, steps: Vec::new(), cell: None };
        let p1 = marklore_core::edit::TextPath { block: 2, steps: Vec::new(), cell: None };
        // Flip both live view states without altering saved open attributes.
        assert!(doc.set_folded(&p0, false));
        assert!(doc.set_folded(&p1, true));
        assert_eq!(doc.save(), src);

        let live_md = export_markdown_with_live_folds(&doc);
        assert!(live_md.contains("<details open>\n<summary>Closed by default</summary>"));
        assert!(live_md.contains("<details>\n<summary>Open by default</summary>"));

        let mut s = Settings::default();
        s.theme = crate::theme::Theme::Dark;
        s.export_theme = crate::settings::ExportThemePref::Follow;
        s.export_paper_size = marklore_core::export::PaperSize::Letter;
        let opts = export_options_for(None, &s, 1.0);
        assert_eq!(opts.theme, marklore_core::export::ExportTheme::Dark);
        assert_eq!(opts.paper_size, marklore_core::export::PaperSize::Letter);
        let html = render_document(&live_md, &opts).unwrap().html;
        assert!(html.contains("--reading-paper: #242428;"));
        assert!(html.contains("size: Letter;"));
        assert!(html.contains("<details data-export-fold=\"\" open=\"\">\n<summary>Closed by default</summary>"), "{html}");
        assert!(html.contains("<details data-export-fold=\"\">\n<summary>Open by default</summary>"), "{html}");
    }

    #[test]
    fn pdf_html_keeps_a_closed_fold_only_when_expand_is_off() {
        let md = "# Top\n\n<details>\n<summary>Closed</summary>\n\nHidden\n</details>\n";
        let closed = "<details data-export-fold=\"\">\n<summary>Closed</summary>";
        let mut opts = export_options_for(None, &Settings::default(), 1.0);
        let expanded = render_pdf_html(md, &opts).unwrap().html;
        assert!(!expanded.contains(closed), "{expanded}");
        opts.pdf_expand_folds = false;
        let kept = render_pdf_html(md, &opts).unwrap().html;
        assert!(kept.contains(closed), "{kept}");
    }

    fn kept_folds_pdf_opts() -> ExportOptions {
        let mut opts = export_options_for(None, &Settings::default(), 1.0);
        opts.pdf_expand_folds = false;
        opts
    }

    fn top(block: usize) -> marklore_core::edit::TextPath {
        marklore_core::edit::TextPath { block, steps: Vec::new(), cell: None }
    }

    #[test]
    fn live_raw_html_fold_keeps_every_byte_around_the_tag() {
        let src = "<div><details><summary>A<p>Alpha</p></details><p>Between</p><details open><summary>B</summary><p>Beta</p></details></div>";
        let mut doc = marklore_core::Document::open(src);
        assert!(matches!(doc.blocks[0].block, marklore_core::Block::Raw { kind: marklore_core::RawKind::Html, .. }));
        assert!(doc.toggle_html_details(&top(0), 0, false)); // Open A.
        let live = export_markdown_with_live_folds(&doc);
        assert_eq!(live, src.replacen("<details>", "<details open>", 1));
        let html = render_pdf_html(&live, &kept_folds_pdf_opts()).unwrap().html;
        assert!(html.contains("Alpha") && html.contains("Between"), "{html}");
    }

    #[test]
    fn live_fold_in_a_quote_kept_as_its_source_changes_only_its_tag() {
        let quote = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH + 1);
        let src: String = ["<details>", "<summary>Sum</summary>", "Hidden", "</details>"]
            .iter()
            .map(|line| format!("{quote}{line}\n"))
            .collect();
        let mut doc = marklore_core::Document::open(&src);
        let raw = marklore_core::quote::raw_quote_path(&doc, 0);
        assert!(matches!(doc.node(&raw), Some(marklore_core::Block::Raw { kind: marklore_core::RawKind::Quote, .. })));
        assert!(doc.toggle_html_details(&raw, 0, false)); // Open Sum.
        assert_eq!(export_markdown_with_live_folds(&doc), src.replacen("<details>", "<details open>", 1));
    }

    #[test]
    fn live_structured_fold_keeps_its_reference_definitions() {
        let src = "<details>\n<summary>More</summary>\n\nBody.\n\n[x]: https://example.com/\n\n</details>\n\n[Outside][x]\n";
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.set_folded(&top(0), false)); // Open More.
        let live = export_markdown_with_live_folds(&doc);
        assert_eq!(live, src.replacen("<details>", "<details open>", 1));
        let html = render_document(&live, &export_options_for(None, &Settings::default(), 1.0)).unwrap().html;
        let html = &html[html.find("<article").unwrap()..];
        assert!(html.contains("<a href=\"https://example.com/\" rel=\"noreferrer\">Outside</a>"), "{html}");
        assert!(!html.contains("[Outside][x]"), "{html}");
    }

    #[test]
    fn live_heading_folds_match_the_heading_not_its_slug() {
        let src = "## Plan ![sketch](sketch.png)\n\nOne\n\n## Plan sketch\n\nTwo\n";
        let doc = marklore_core::Document::open(src);
        let second = crate::sectionfold::build_sections(&doc).list[1].key.clone();
        let folded: HashSet<String> = [second].into_iter().collect();
        let live = LiveNote::of(&doc, &folded, src.to_string());
        assert_eq!(live.folded_headings, [1].into_iter().collect());
        let mut opts = kept_folds_pdf_opts();
        opts.folded_headings = live.folded_headings;
        let html = render_pdf_html(&live.markdown, &opts).unwrap().html;
        assert!(html.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="plan">"#), "{html}");
        assert!(html.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="plan-sketch">Plan sketch</h2>"#), "{html}");
    }

    #[test]
    fn open_inside_an_attribute_value_is_not_the_open_attribute() {
        let src = "<div><details title=\"open\"><summary>T</summary><p>Body</p></details></div>";
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.toggle_html_details(&top(0), 0, false));
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            "<div><details open title=\"open\"><summary>T</summary><p>Body</p></details></div>"
        );
        assert_eq!(set_details_open("<details title='open' OPEN data-x=\">\">", false).as_deref(), Some("<details title='open' data-x=\">\">"));
        assert_eq!(set_details_open("<details title=\"open\">", false), None);
    }

    #[test]
    fn heading_folds_skip_headings_inside_a_details_fold() {
        let src = "# Title\n\n<details open>\n<summary>More</summary>\n\n### Inside\n\nInside body.\n\n</details>\n\n## A\n\nA body.\n\n## B\n\nB body.\n";
        let doc = marklore_core::Document::open(src);
        let b = crate::sectionfold::build_sections(&doc).list.iter().find(|s| s.key == "b").unwrap().key.clone();
        let live = LiveNote::of(&doc, &[b].into_iter().collect(), src.to_string());
        assert_eq!(live.folded_headings, [1].into_iter().collect());
        let mut opts = kept_folds_pdf_opts();
        opts.folded_headings = live.folded_headings;
        let html = render_pdf_html(&live.markdown, &opts).unwrap().html;
        assert!(html.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="a">A</h2>"#), "{html}");
        assert!(html.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="b">B</h2>"#), "{html}");
    }

    #[test]
    fn a_details_tag_inside_a_formula_is_not_a_fold() {
        let src = "<details>\n<summary>More</summary>\n\nSee \\(\\text{<details>}\\) here.\n\n</details>\n";
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.set_folded(&top(0), false)); // Open More.
        let live = export_markdown_with_live_folds(&doc);
        assert_eq!(live, src.replacen("<details>", "<details open>", 1));
        let html = render_pdf_html(&live, &kept_folds_pdf_opts()).unwrap().html;
        let art = &html[html.find("<article").unwrap()..];
        let first = &art[art.find("<details").unwrap()..];
        assert!(first[..first.find('>').unwrap()].contains("open"), "{art}");
    }

    #[test]
    fn a_details_tag_inside_another_tags_attribute_is_left_alone() {
        let src = "<div title=\"<details open>\"><details open><summary>More</summary><p>Body</p></details></div>";
        let mut doc = marklore_core::Document::open(src);
        assert!(!doc.toggle_html_details(&top(0), 0, true)); // Close More.
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            "<div title=\"<details open>\"><details><summary>More</summary><p>Body</p></details></div>"
        );
    }

    #[test]
    fn heading_folds_follow_source_edits_the_document_has_not_read() {
        let src = "## A\n\nA body\n\n## B\n\nB body\n";
        let doc = marklore_core::Document::open(src);
        let base = format!("## New\n\nNew body\n\n{src}");
        let live = LiveNote::of(&doc, &["b".to_string()].into_iter().collect(), base.clone());
        assert_eq!(live.markdown, base);
        assert_eq!(live.folded_headings, [2].into_iter().collect());
        let mut opts = kept_folds_pdf_opts();
        opts.folded_headings = live.folded_headings;
        let html = render_pdf_html(&live.markdown, &opts).unwrap().html;
        assert!(html.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="a">A</h2>"#), "{html}");
        assert!(html.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="b">B</h2>"#), "{html}");
    }

    #[test]
    fn a_details_tag_inside_a_script_does_not_block_live_fold_state() {
        let inline_src = "<details>\n<summary>More</summary>\n\nInline <script>const s = \"<details>\";</script> text.\n\n</details>\n";
        let mut doc = marklore_core::Document::open(inline_src);
        assert!(doc.set_folded(&top(0), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            inline_src.replacen("<details>", "<details open>", 1)
        );

        let block_src = "<details>\n<summary>More</summary>\n\n<script>\nconst s = \"<details><summary>Fake</summary></details>\";\n</script>\n\n</details>\n";
        let mut doc2 = marklore_core::Document::open(block_src);
        assert!(doc2.set_folded(&top(0), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc2),
            block_src.replacen("<details>", "<details open>", 1)
        );

        let script_then_real = "<script>\n<details>\n<summary>Fake</summary>\n</details>\n</script>\n\n<details>\n<summary>Real</summary>\n\nBody.\n\n</details>\n";
        let mut doc3 = marklore_core::Document::open(script_then_real);
        assert!(doc3.set_folded(&top(1), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc3),
            script_then_real.replacen("<details>\n<summary>Real</summary>", "<details open>\n<summary>Real</summary>", 1)
        );
    }

    #[test]
    fn unclosed_html_comment_does_not_hide_following_details_tags() {
        let full_fixture = "<p>Before</p>\n<!--\n<p>Keep me</p>\n<details>\n\n<summary>Label</summary>\n<p>Body</p>\n</details>\n<!-- End -->";
        let spans = markdown_html_spans(full_fixture);
        assert_eq!(details_start_tags(full_fixture, 0..full_fixture.len(), &spans).len(), 1);

        let nested = "<details>\n<summary>Outer</summary>\n\n<p>Before</p>\n<!--\n<p>Keep me</p>\n\n<details>\n<summary>Inner</summary>\n\nBody.\n\n</details>\n\n</details>\n";
        let nspans = markdown_html_spans(nested);
        assert_eq!(details_start_tags(nested, 0..nested.len(), &nspans).len(), 2);
        let mut doc = marklore_core::Document::open(nested);
        assert!(doc.set_folded(&top(0), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            nested.replacen("<details>\n<summary>Outer</summary>", "<details open>\n<summary>Outer</summary>", 1)
        );
    }

    #[test]
    fn unclosed_html_comment_followed_by_later_comment_block_keeps_outer_fold_live() {
        let src = "<details>\n<summary>Outer</summary>\n\n<p>Before</p>\n<!--\n<p>Keep me</p>\n<details>\n\n<summary>Label</summary>\n<p>Body</p>\n</details>\n<!-- End -->\n\n</details>\n";
        let spans = markdown_html_spans(src);
        assert_eq!(details_start_tags(src, 0..src.len(), &spans).len(), 2);
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.set_folded(&top(0), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            src.replacen("<details>\n<summary>Outer</summary>", "<details open>\n<summary>Outer</summary>", 1)
        );
    }

    #[test]
    fn unclosed_html_comment_does_not_pair_with_script_comment_or_rewrite_js_string() {
        use marklore_core::edit::{Step, TextPath};
        let src = "<details>\n<summary>Outer</summary>\n\n<p>Before</p>\n<!--\n<p>Keep me</p>\n\n<details>\n<summary>Real</summary>\n\nBody.\n\n</details>\n\n<script>/* --> */ const tpl = \"<details>\";</script>\n\n</details>\n";
        let spans = markdown_html_spans(src);
        assert_eq!(details_start_tags(src, 0..src.len(), &spans).len(), 2);
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.set_folded(&top(0), false));
        let real_path = TextPath { block: 0, steps: vec![Step::Details(2)], cell: None };
        assert!(doc.set_folded(&real_path, false));
        let live = export_markdown_with_live_folds(&doc);
        assert!(live.contains("<details open>\n<summary>Outer</summary>"), "{live}");
        assert!(live.contains("<details open>\n<summary>Real</summary>"), "{live}");
        assert!(live.contains("const tpl = \"<details>\";"), "JS string was rewritten: {live}");
        assert!(!live.contains("const tpl = \"<details open>\";"), "{live}");
    }

    #[test]
    fn html_left_open_in_one_column_does_not_reach_the_folds_of_the_next() {
        use marklore_core::edit::{Step, TextPath};
        let fold = "<details>\n<summary>S</summary>\n\nBody.\n\n</details>\n";
        for (left, right) in [("<!-- note\n", "<!-- end -->\n"), ("<script>\nlet a = 1;\n", "<script>const s = \"<details>\";</script>\n")] {
            let columns = |fold: &str| format!(
                "Before\n\n<div class=\"columns\">\n<div class=\"column\">\n\n{fold}\n{left}\n</div>\n<div class=\"column\">\n\n{fold}\n{right}\n</div>\n</div>\n\nAfter\n"
            );
            let src = columns(fold);
            let mut doc = marklore_core::Document::open(&src);
            for column in 0..2 {
                let path = TextPath { block: 1, steps: vec![Step::Column(column, 0)], cell: None };
                assert!(doc.set_folded(&path, false), "{src}");
            }
            assert_eq!(
                export_markdown_with_live_folds(&doc),
                columns(&fold.replace("<details>", "<details open>"))
            );
        }
    }

    #[test]
    fn a_column_container_closed_outside_its_list_item_keeps_the_fold_live() {
        use marklore_core::Block;
        use marklore_core::edit::{Step, TextPath};
        let commented = "  <!--\n  </div>\n  <div class=\"column\">\n\n  <details>\n  <summary>Commented</summary>\n  </details>\n\n  -->\n\n";
        for before in ["", commented] {
            let page = |tag: &str| format!(
                "- Item\n\n  <div class=\"columns\">\n  <div class=\"column\">\n\n{before}  {tag}\n  <summary>S</summary>\n\n  Body\n\n  </details>\n\n</div>\n</div>\n"
            );
            let src = page("<details>");
            let mut doc = marklore_core::Document::open(&src);
            let Block::List { items, .. } = &doc.blocks[0].block else { panic!("no list: {src}") };
            let fold = items[0].blocks.iter().position(|b| matches!(b, Block::Details { .. })).expect("a fold in the item");
            let path = TextPath { block: 0, steps: vec![Step::List(0, fold)], cell: None };
            assert!(doc.set_folded(&path, false), "{src}");
            assert_eq!(export_markdown_with_live_folds(&doc), page("<details open>"));
        }
    }

    #[test]
    fn script_comment_with_nested_script_tags_does_not_count_inner_details() {
        let fixture = "<details open>\n<summary>Overview</summary>\n<script>/*<!--<script></script><details>-->*/</script>\n<p>Body</p>\n</details>\n\nAfter";
        let spans = markdown_html_spans(fixture);
        assert_eq!(details_start_tags(fixture, 0..fixture.len(), &spans).len(), 1);

        let live_src = "<details>\n<summary>Overview</summary>\n\n<script>/*<!--<script></script><details>-->*/</script>\n\nBody.\n\n</details>\n";
        let lspans = markdown_html_spans(live_src);
        assert_eq!(details_start_tags(live_src, 0..live_src.len(), &lspans).len(), 1);
        let mut doc = marklore_core::Document::open(live_src);
        assert!(doc.set_folded(&top(0), false));
        assert_eq!(
            export_markdown_with_live_folds(&doc),
            live_src.replacen("<details>", "<details open>", 1)
        );
    }

    #[test]
    fn html_scopes_restore_math_inside_raw_html_blocks() {
        let in_comment = "<p>Before</p>\n<!--\n\\[\na\n\n\\]\n<details>\n<summary>Label</summary>\n<p>Body</p>\n</details>\n<!-- End -->";
        let spans = markdown_html_spans(in_comment);
        assert_eq!(details_start_tags(in_comment, 0..in_comment.len(), &spans).len(), 1);

        let in_script = "<script>\n\\( </script> \\)\n\n<details>\n<summary>Real</summary>\n\nBody $a <details> b$\n\n</details>\n";
        let sspans = markdown_html_spans(in_script);
        assert_eq!(details_start_tags(in_script, 0..in_script.len(), &sspans).len(), 1);
    }

    #[test]
    fn details_inside_pre_is_ignored_when_opening_sibling_fold() {
        let src = "<div><pre><details>text</details></pre><details><summary>Real</summary><p>ok</p></details></div>\n";
        let mut doc = marklore_core::Document::open(src);
        assert!(doc.toggle_html_details(&top(0), 0, false));
        let want = "<div><pre><details>text</details></pre><details open><summary>Real</summary><p>ok</p></details></div>\n";
        assert_eq!(export_markdown_with_live_folds(&doc), want);
    }

    #[test]
    fn live_fold_after_deep_html_table_and_invalid_tag_guard() {
        let open_q = "<blockquote>".repeat(marklore_core::quote::MAX_QUOTE_DEPTH - 1);
        let close_q = "</blockquote>".repeat(marklore_core::quote::MAX_QUOTE_DEPTH - 1);
        let src = format!(
            "<div>{open_q}<table><tr><td>a</td></tr></table>{close_q}<details><summary>S</summary><p>b</p></details></div>\n"
        );
        let mut doc = marklore_core::Document::open(&src);
        assert!(doc.toggle_html_details(&top(0), 0, false));
        let live = export_markdown_with_live_folds(&doc);
        assert_eq!(live, src.replacen("<details>", "<details open>", 1));
        assert!(render_document(&live, &export_options_for(None, &Settings::default(), 1.0)).is_ok());

        for bad in ["", "<details", "<table>", "<div>"] {
            assert_eq!(set_details_open(bad, true), None, "{bad:?}");
            assert_eq!(set_details_open(bad, false), None, "{bad:?}");
        }
    }
}
