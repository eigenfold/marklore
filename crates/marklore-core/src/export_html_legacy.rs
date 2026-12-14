//! The d585178 Markdown body and raw HTML export path.
//! Ambiguous documents use the original parser and sanitizer together.

use super::*;
use super::export_html::{
    ALLOWED_HTML_TAGS, FORBIDDEN_TAGS, decorate_inline_style, has_attr_ci,
    parse_aligned_img_block, parse_img_list, sanitize_checkbox_input, tag_name_and_rest,
};
use crate::rawview::decode_entities;

struct SectionFrame {
    level: u8,
    heading_html: String,
    body_html: String,
}

fn flush_section(stack: &mut Vec<SectionFrame>, top_out: &mut String) {
    let Some(frame) = stack.pop() else { return };
    let rendered = format!(
        "<section class=\"note-section\">{}<div class=\"section-body\">{}</div></section>",
        frame.heading_html, frame.body_html
    );
    if let Some(parent) = stack.last_mut() {
        parent.body_html.push_str(&rendered);
    } else {
        top_out.push_str(&rendered);
    }
}

fn emit_block_html(stack: &mut Vec<SectionFrame>, top_out: &mut String, html: &str) {
    if let Some(top) = stack.last_mut() {
        top.body_html.push_str(html);
    } else {
        top_out.push_str(html);
    }
}

fn render_columns(cols: &[crate::columns::Column], ctx: &mut ExportContext<'_>) -> Result<String, ExportError> {
    let mut out = String::from("<div class=\"columns\">\n");
    for col in cols {
        if let Some(w) = col.width {
            out.push_str(&format!("<div class=\"column\" style=\"--share: {w}\">\n"));
        } else {
            out.push_str("<div class=\"column\">\n");
        }
        out.push_str(&render_nested_markdown(&col.body, ctx)?);
        out.push_str("</div>\n");
    }
    out.push_str("</div>\n");
    Ok(out)
}

pub(crate) fn prepare_export_source(src: &str) -> PreparedExport {
    let normalized;
    let work = if src.contains('\r') {
        normalized = src.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        src
    };
    let masked = mask_math_pipes(work);
    let base_src = masked.as_ref().map_or(work, |(m, _)| m.as_str());
    let cjk_masked = crate::read::mask_cjk_non_electron_punct(base_src);
    let orig = cjk_masked.as_ref().map_or(base_src, |(m, _)| m.as_str());
    let math_masked = crate::mathdelim::mask_for_export(orig);
    let (parse_s, tokens) = match math_masked {
        Some(m) => (m.src, m.tokens),
        None => (orig.to_string(), HashMap::new()),
    };
    PreparedExport {
        orig_src: Arc::new(orig.to_string()),
        parse_src: Arc::new(parse_s),
        marker: masked.as_ref().map(|(_, c)| *c),
        cjk_map: cjk_masked.map(|(_, m)| m).unwrap_or_default(),
        math_tokens: Arc::new(tokens),
        crosses_raw_html_boundary: false,
    }
}

fn try_columns_block(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    i: usize,
    ctx: &mut ExportContext<'_>,
) -> Result<Option<(String, usize)>, ExportError> {
    let Some((cols, next_i)) =
        try_columns_parse(buf.parse_src, events, events.len(), i, buf.marker, buf.columns)
    else {
        return Ok(None);
    };
    Ok(Some((render_columns(&cols, ctx)?, next_i)))
}

fn collect_footnote_defs(
    prep: &PreparedExport,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    columns: &ColumnEvents<'_>,
    ctx: &mut ExportContext<'_>,
) {
    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::FootnoteDefinition(label)) => {
                let end = skip_event(events, i);
                let key = unmask(label, prep.marker);
                if !ctx.footnotes.defs.contains_key(&key) {
                    let owned = events[i + 1..end - 1]
                        .iter()
                        .map(|(e, r)| (e.clone().into_static(), r.clone()))
                        .collect();
                    ctx.footnotes.defs.insert(
                        key,
                        FootnoteDef {
                            events: owned,
                            orig_src: Arc::clone(&prep.orig_src),
                            parse_src: Arc::clone(&prep.parse_src),
                            marker: prep.marker,
                            math_tokens: Arc::clone(&prep.math_tokens),
                            cjk_map: prep.cjk_map.clone(),
                        },
                    );
                }
                i += 1;
            }
            Event::Start(Tag::HtmlBlock) => {
                if let Some((cols, next_i)) =
                    try_columns_parse(&prep.parse_src, events, events.len(), i, prep.marker, columns)
                {
                    for col in cols {
                        let cprep = prepare_export_source(&col.body);
                        let prev = EXPORT_CJK_MAP.with(|c| c.replace(cprep.cjk_map.clone()));
                        let _g = CjkMapGuard(prev);
                        let cevents: Vec<(Event<'_>, std::ops::Range<usize>)> =
                            Parser::new_ext(&cprep.parse_src, read_options())
                                .into_offset_iter()
                                .collect();
                        let ccolumns = ColumnEvents::new(&cprep.parse_src);
                        collect_footnote_defs(&cprep, &cevents, &ccolumns, ctx);
                    }
                    i = next_i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
}

fn render_nested_markdown(src: &str, ctx: &mut ExportContext<'_>) -> Result<String, ExportError> {
    if src.trim().is_empty() {
        return Ok(String::new());
    }
    let prep = prepare_export_source(src);
    let prev_cjk = EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone()));
    let _cjk_guard = CjkMapGuard(prev_cjk);
    let events: Vec<(Event<'_>, std::ops::Range<usize>)> = if ctx.footnotes.ref_defs.is_empty() {
        Parser::new_ext(&prep.parse_src, read_options()).into_offset_iter().collect()
    } else {
        let ref_defs = Arc::clone(&ctx.footnotes.ref_defs);
        let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
            ref_defs
                .get(&broken.reference)
                .map(|(dest, title)| (dest.to_string().into(), title.to_string().into()))
        };
        Parser::new_with_broken_link_callback(&prep.parse_src, read_options(), Some(&mut cb))
            .into_offset_iter()
            .collect()
    };
    let columns = ColumnEvents::new(&prep.parse_src);
    let buf = ParseBuf {
        legacy_html: true,
        in_table_cell: false,
        parse_src: &prep.parse_src,
        orig_src: &prep.orig_src,
        marker: prep.marker,
        math_tokens: Some(&prep.math_tokens),
        columns: &columns,
    };
    render_block_sequence(&buf, &events, ctx)
}

pub(crate) fn render_markdown_body(src: &str, ctx: &mut ExportContext<'_>) -> Result<String, ExportError> {
    ctx.footnotes.ref_defs = Arc::new(crate::refdefs::extract(src));
    let prep = prepare_export_source(src);
    let prev_cjk = EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone()));
    let _cjk_guard = CjkMapGuard(prev_cjk);

    let events: Vec<(Event<'_>, std::ops::Range<usize>)> =
        Parser::new_ext(&prep.parse_src, read_options()).into_offset_iter().collect();
    let columns = ColumnEvents::new(&prep.parse_src);
    collect_footnote_defs(&prep, &events, &columns, ctx);
    let buf = ParseBuf {
        legacy_html: true,
        in_table_cell: false,
        parse_src: &prep.parse_src,
        orig_src: &prep.orig_src,
        marker: prep.marker,
        math_tokens: Some(&prep.math_tokens),
        columns: &columns,
    };

    // Count top-level H1s for Electron's markTitle rule.
    let mut h1_count = 0usize;
    let mut depth = 0usize;
    for (ev, _) in &events {
        match ev {
            Event::Start(Tag::Heading { level, .. }) if depth == 0 => {
                if *level == pulldown_cmark::HeadingLevel::H1 {
                    h1_count += 1;
                }
                depth += 1;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    ctx.single_h1 = h1_count == 1;

    let mut top_out = String::new();
    let mut stack: Vec<SectionFrame> = Vec::new();
    let mut pending_anchors: Vec<String> = Vec::new();
    let mut html_open_stack: Vec<String> = Vec::new();

    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::Heading { level, .. }) => {
                let end = skip_event(&events, i);
                let lvl = *level as u8;
                let (inner_html, plain_text, toc_label) =
                    render_inlines_for_heading(&buf, &events[i + 1..end - 1], ctx)?;
                let slug = ctx.slugger.next(&plain_text);
                let id = ctx.prefix_id(&slug);
                let is_leading = html_open_stack.is_empty() && !ctx.seen_first_non_anchor && stack.is_empty();
                if is_leading && lvl == 1 {
                    ctx.starts_with_h1 = true;
                }
                let is_note_title = lvl == 1 && ctx.single_h1 && is_leading;
                ctx.seen_first_non_anchor = true;

                let out_lvl = if is_note_title {
                    ctx.heading_title_level.unwrap_or(1)
                } else {
                    (lvl.saturating_add(ctx.heading_shift)).min(6)
                };

                if !plain_text.trim().is_empty() {
                    ctx.headings.push(HeadingEntry {
                        id: id.clone(),
                        level: out_lvl,
                        label_html: toc_label,
                    });
                }

                if is_note_title {
                    for a in pending_anchors.drain(..) {
                        top_out.push_str(&a);
                    }
                    top_out.push_str(&format!(
                        "<h{out_lvl} id=\"{}\" class=\"note-title\">{}</h{out_lvl}>\n",
                        escape_html(&id),
                        inner_html
                    ));
                } else if !html_open_stack.is_empty() {
                    for a in pending_anchors.drain(..) {
                        emit_block_html(&mut stack, &mut top_out, &a);
                    }
                    emit_block_html(
                        &mut stack,
                        &mut top_out,
                        &format!("<h{out_lvl} id=\"{}\">{inner_html}</h{out_lvl}>\n", escape_html(&id)),
                    );
                } else {
                    while stack.last().is_some_and(|f| f.level >= lvl) {
                        flush_section(&mut stack, &mut top_out);
                    }
                    for a in pending_anchors.drain(..) {
                        emit_block_html(&mut stack, &mut top_out, &a);
                    }
                    let heading_html =
                        format!("<h{out_lvl} id=\"{}\">{inner_html}</h{out_lvl}>", escape_html(&id));
                    stack.push(SectionFrame {
                        level: lvl,
                        heading_html,
                        body_html: String::new(),
                    });
                }
                i = end;
            }
            Event::Start(Tag::FootnoteDefinition(_)) => {
                i = skip_event(&events, i);
            }
            _ => {
                let (block_html, end, is_raw_html) = if let Some((cols_html, next_i)) =
                    try_columns_block(&buf, &events, i, ctx)?
                {
                    (cols_html, next_i, false)
                } else {
                    let end = skip_event(&events, i);
                    (
                        render_single_block(&buf, &events[i..end], ctx)?,
                        end,
                        matches!(events[i].0, Event::Start(Tag::HtmlBlock) | Event::Html(_)),
                    )
                };
                if !block_html.is_empty() {
                    if is_anchor_only_html(&block_html) {
                        pending_anchors.push(block_html);
                    } else {
                        ctx.seen_first_non_anchor = true;
                        for a in pending_anchors.drain(..) {
                            emit_block_html(&mut stack, &mut top_out, &a);
                        }
                        let block_html = if is_raw_html {
                            balance_html_wrappers(&mut html_open_stack, &block_html)
                        } else {
                            block_html
                        };
                        if !block_html.is_empty() {
                            emit_block_html(&mut stack, &mut top_out, &block_html);
                        }
                    }
                }
                i = end;
            }
        }
    }

    for a in pending_anchors.drain(..) {
        emit_block_html(&mut stack, &mut top_out, &a);
    }
    while let Some(tag) = html_open_stack.pop() {
        emit_block_html(&mut stack, &mut top_out, &format!("</{tag}>\n"));
    }
    while !stack.is_empty() {
        flush_section(&mut stack, &mut top_out);
    }

    let mut fn_idx = 0usize;
    while fn_idx < ctx.footnotes.entries.len() {
        if ctx.footnotes.entries[fn_idx].body_html.is_none() {
            let label = ctx.footnotes.entries[fn_idx].def_label.clone();
            let body = if let Some(def) = label.as_deref().and_then(|l| ctx.footnotes.defs.get(l)) {
                let def_events = def.events.clone();
                let orig = Arc::clone(&def.orig_src);
                let parse = Arc::clone(&def.parse_src);
                let tokens = Arc::clone(&def.math_tokens);
                let def_cjk = def.cjk_map.clone();
                let prev_def_cjk = EXPORT_CJK_MAP.with(|c| c.replace(def_cjk));
                let _def_cjk_guard = CjkMapGuard(prev_def_cjk);
                let def_columns = ColumnEvents::new(&parse);
                let def_buf = ParseBuf {
                    legacy_html: true,
                    in_table_cell: false,
                    parse_src: &parse,
                    orig_src: &orig,
                    marker: def.marker,
                    math_tokens: Some(&tokens),
                    columns: &def_columns,
                };
                render_block_sequence(&def_buf, &def_events, ctx)?
            } else {
                String::new()
            };
            ctx.footnotes.entries[fn_idx].body_html = Some(body);
        }
        fn_idx += 1;
    }

    if !ctx.footnotes.entries.is_empty() {
        top_out.push_str("<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n");
        for (idx, entry) in ctx.footnotes.entries.iter().enumerate() {
            let n = idx + 1;
            let fn_id = ctx.prefix_id(&format!("fn{n}"));
            let mut backrefs = Vec::with_capacity(entry.ref_count.max(1));
            for sub in 0..entry.ref_count {
                let ref_id = if sub == 0 {
                    ctx.prefix_id(&format!("fnref{n}"))
                } else {
                    ctx.prefix_id(&format!("fnref{n}:{sub}"))
                };
                backrefs.push(format!(
                    "<a href=\"#{ref_id}\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a>"
                ));
            }
            let backref_html = backrefs.join(" ");
            let body = entry.body_html.as_deref().unwrap_or("");
            let trimmed_end = body.trim_end();
            let with_backref = if let Some(prefix) = trimmed_end.strip_suffix("</p>") {
                format!("{prefix} {backref_html}</p>{}", &body[trimmed_end.len()..])
            } else {
                format!("{body}{backref_html}")
            };
            top_out.push_str(&format!(
                "<li id=\"{fn_id}\" class=\"footnote-item\">{with_backref}</li>\n"
            ));
        }
        top_out.push_str("</ol>\n</section>\n");
    }

    Ok(top_out)
}

fn is_anchor_only_html(html: &str) -> bool {
    let t = html.trim();
    t.starts_with("<p class=\"anchor-only\">") && t.ends_with("</p>")
}

fn render_block_sequence(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let mut out = String::new();
    let mut i = 0;
    while i < events.len() {
        if let Some((cols_html, next_i)) = try_columns_block(buf, events, i, ctx)? {
            out.push_str(&cols_html);
            i = next_i;
            continue;
        }
        let end = skip_event(events, i);
        out.push_str(&render_single_block(buf, &events[i..end], ctx)?);
        i = end;
    }
    Ok(out)
}

fn render_split_inlines(
    buf: &ParseBuf<'_>,
    inner_ev: &[(Event<'_>, std::ops::Range<usize>)],
    wrap_p: bool,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let splits: Vec<(usize, String)> = inner_ev
        .iter()
        .enumerate()
        .filter_map(|(k, (ev, r))| display_math_block_tex(buf, ev, r, k == 0).map(|tex| (k, tex)))
        .collect();
    if splits.is_empty() {
        if let Some(img_para) = try_render_image_paragraph(buf, inner_ev, ctx, wrap_p)? {
            return Ok(img_para);
        }
        if wrap_p {
            let html = render_inlines(buf, inner_ev, ctx)?;
            if is_anchor_only_inline(&html) {
                return Ok(format!("<p class=\"anchor-only\">{html}</p>\n"));
            }
            return Ok(format!("<p>{html}</p>\n"));
        }
        return render_inlines(buf, inner_ev, ctx);
    }

    let mut out = String::new();
    let mut seg_start = 0usize;
    let flush_seg = |slice: &[(Event<'_>, std::ops::Range<usize>)],
                     out: &mut String,
                     ctx: &mut ExportContext<'_>|
     -> Result<(), ExportError> {
        let mut a = 0usize;
        let mut b = slice.len();
        while a < b && matches!(slice[a].0, Event::SoftBreak | Event::HardBreak) {
            a += 1;
        }
        while b > a && matches!(slice[b - 1].0, Event::SoftBreak | Event::HardBreak) {
            b -= 1;
        }
        if a < b {
            let sub = &slice[a..b];
            if let Some(img_para) = try_render_image_paragraph(buf, sub, ctx, wrap_p)? {
                out.push_str(&img_para);
                return Ok(());
            }
            if wrap_p {
                let html = render_inlines(buf, sub, ctx)?;
                if is_anchor_only_inline(&html) {
                    out.push_str(&format!("<p class=\"anchor-only\">{html}</p>\n"));
                } else {
                    out.push_str(&format!("<p>{html}</p>\n"));
                }
            } else {
                out.push_str(&render_inlines(buf, sub, ctx)?);
                out.push('\n');
            }
        }
        Ok(())
    };

    for (k, tex) in splits {
        flush_seg(&inner_ev[seg_start..k], &mut out, ctx)?;
        let f = ctx.formulas.render(tex.trim(), true);
        if let Some(w) = f.warning {
            ctx.push_warning(w);
        }
        out.push_str(&format!("<div class=\"math-block\">{}</div>\n", f.html));
        seg_start = k + 1;
    }
    flush_seg(&inner_ev[seg_start..], &mut out, ctx)?;
    Ok(out)
}

fn render_single_block(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    if events.is_empty() {
        return Ok(String::new());
    }
    let marker = buf.marker;
    match &events[0].0 {
        Event::Start(Tag::Paragraph) => {
            let inner_ev = &events[1..events.len() - 1];
            render_split_inlines(buf, inner_ev, true, ctx)
        }
        Event::Start(Tag::Heading { level, .. }) => {
            let lvl = (*level as u8).saturating_add(ctx.heading_shift).min(6);
            let (inner_html, plain, toc_label) =
                render_inlines_for_heading(buf, &events[1..events.len() - 1], ctx)?;
            let slug = ctx.slugger.next(&plain);
            let id = ctx.prefix_id(&slug);
            if !plain.trim().is_empty() {
                ctx.headings.push(HeadingEntry {
                    id: id.clone(),
                    level: lvl,
                    label_html: toc_label,
                });
            }
            Ok(format!("<h{lvl} id=\"{}\">{inner_html}</h{lvl}>\n", escape_html(&id)))
        }
        Event::Start(Tag::BlockQuote(_)) => {
            let inner = render_block_sequence(buf, &events[1..events.len() - 1], ctx)?;
            if inner.is_empty() {
                Ok(String::new())
            } else {
                Ok(format!("<blockquote>\n{inner}</blockquote>\n"))
            }
        }
        Event::Start(Tag::CodeBlock(kind)) => {
            let lang = match kind {
                CodeBlockKind::Fenced(info) => {
                    let first = info.split(|c: char| c.is_ascii_whitespace() || c == ',').next().unwrap_or("");
                    unmask(first, marker)
                }
                CodeBlockKind::Indented => String::new(),
            };
            let mut code = String::new();
            for (ev, r) in &events[1..events.len() - 1] {
                if let Event::Text(t) = ev {
                    let mut text = unmask(t, marker);
                    if text.contains("$$")
                        && let Some(tokens) = buf.math_tokens
                    {
                        for (&tok_start, tok) in tokens {
                            if tok_start >= r.start
                                && tok.end <= r.end
                                && let Some(masked_slice) = buf.parse_src.get(tok_start..tok.end)
                                && let Some(orig_slice) = buf.orig_src.get(tok_start..tok.end)
                                && !orig_slice.contains('\n')
                                && text.contains(masked_slice)
                            {
                                text = text.replace(masked_slice, &unmask(orig_slice, marker));
                            }
                        }
                    }
                    code.push_str(&text);
                }
            }
            if lang.get(..7).is_some_and(|head| head.eq_ignore_ascii_case("mermaid"))
                && !lang[7..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                let source = escape_html(&code);
                return Ok(match ctx.assets.mermaid_svg(&code) {
                    Some(Ok(svg)) => format!(
                        "<pre class=\"diagram-host\"><code class=\"language-mermaid\" hidden>{source}</code><div class=\"diagram\">{svg}</div></pre>\n"
                    ),
                    Some(Err(message)) => {
                        let error = escape_html(&message);
                        ctx.warnings.push(message);
                        format!(
                            "<pre><code class=\"language-mermaid\">{source}</code><div class=\"diagram-error\">{error}</div></pre>\n"
                        )
                    }
                    None => format!("<pre><code class=\"language-mermaid\">{source}</code></pre>\n"),
                });
            }
            let body = if !lang.is_empty() {
                ctx.highlighter
                    .highlight(&lang, &code)
                    .unwrap_or_else(|| escape_html(&code))
            } else {
                escape_html(&code)
            };
            if lang.is_empty() {
                Ok(format!("<pre><code>{body}</code></pre>\n"))
            } else {
                Ok(format!(
                    "<pre><code class=\"language-{}\">{body}</code></pre>\n",
                    escape_html(&lang)
                ))
            }
        }
        Event::Start(Tag::List(start)) => render_list(buf, *start, &events[1..events.len() - 1], ctx),
        Event::Start(Tag::Table(aligns)) => {
            render_table(buf, aligns, &events[1..events.len() - 1], ctx)
        }
        Event::Start(Tag::HtmlBlock) => {
            let mut raw = String::new();
            for (ev, _) in &events[1..events.len() - 1] {
                if let Event::Html(h) = ev {
                    raw.push_str(&unmask(h, marker));
                }
            }
            render_html_block(&raw, ctx)
        }
        Event::Rule => Ok("<hr>\n".to_string()),
        Event::Html(h) => render_html_block(&unmask(h, marker), ctx),
        Event::DisplayMath(tex) => {
            let raw_tex = unmask(tex, marker);
            let f = ctx.formulas.render(raw_tex.trim(), true);
            if let Some(w) = f.warning {
                ctx.warnings.push(w);
            }
            Ok(format!("<div class=\"math-block\">{}</div>\n", f.html))
        }
        _ => Ok(String::new()),
    }
}

fn render_image_or_figure(
    img_html: String,
    spec: &ImageSpec,
    figure_class: Option<&str>,
    in_row: bool,
) -> String {
    let Some(title) = spec.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return img_html;
    };
    let cls = figure_class.map_or_else(|| "image-figure".to_string(), |c| format!("image-figure {c}"));
    let style = if in_row {
        match spec.width {
            Some(ImageWidth::Percent(p)) => {
                if (p - p.round()).abs() < 0.05 {
                    format!(" style=\"width: {}%;\"", p.round() as i64)
                } else {
                    format!(" style=\"width: {p:.1}%;\"")
                }
            }
            Some(ImageWidth::Pixels(px)) => format!(" style=\"width: {}px;\"", px.round() as i64),
            None => String::new(),
        }
    } else {
        String::new()
    };
    format!(
        "<figure class=\"{cls}\"{style}>{img_html}<figcaption>{}</figcaption></figure>",
        escape_html(title)
    )
}

pub(super) fn render_image_group_html(
    specs: &[(ImageSpec, Option<String>)],
    is_row: bool,
    base_cls: Option<&str>,
    align: Option<&str>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let any_caption = specs
        .iter()
        .any(|(s, _)| s.title.as_deref().is_some_and(|t| !t.trim().is_empty()));
    let align_cls = align
        .filter(|a| *a == "left" || *a == "right")
        .map(|a| format!("image-align-{a}"));
    if !any_caption {
        let mut rendered = Vec::with_capacity(specs.len());
        for (spec, height) in specs {
            rendered.push(ctx.resolve_and_render_img_with_height(spec, height.as_deref())?);
        }
        let body = rendered.join(" ");
        let mut cls = base_cls.map(str::to_string);
        if let Some(a) = &align_cls
            && let Some(c) = &mut cls
        {
            c.push(' ');
            c.push_str(a);
        }
        return Ok(match cls {
            Some(c) => format!("<p class=\"{c}\">{body}</p>\n"),
            None => format!("<p>{body}</p>\n"),
        });
    }
    if specs.len() == 1 {
        let (spec, height) = &specs[0];
        let img = ctx.resolve_and_render_img_with_height(spec, height.as_deref())?;
        let extra = match (base_cls, align_cls.as_deref()) {
            (Some(b), Some(a)) => Some(format!("{b} {a}")),
            (Some(b), None) => Some(b.to_string()),
            (None, Some(a)) => Some(a.to_string()),
            (None, None) => None,
        };
        let fig = render_image_or_figure(img, spec, extra.as_deref(), false);
        return Ok(format!("{fig}\n"));
    }
    let mut rendered = Vec::with_capacity(specs.len());
    for (spec, height) in specs {
        let img = ctx.resolve_and_render_img_with_height(spec, height.as_deref())?;
        rendered.push(render_image_or_figure(img, spec, None, is_row));
    }
    let mut cls = base_cls.unwrap_or("image-line").to_string();
    if let Some(a) = &align_cls {
        cls.push(' ');
        cls.push_str(a);
    }
    Ok(format!("<div class=\"{cls}\">{}</div>\n", rendered.join(" ")))
}

fn try_render_image_paragraph(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
    wrap_p: bool,
) -> Result<Option<String>, ExportError> {
    let marker = buf.marker;
    let mut specs: Vec<(ImageSpec, Option<String>, bool)> = Vec::new();
    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let end = skip_event(events, i);
                let alt = collect_image_alt(buf, &events[i + 1..end - 1]);
                let t = unmask(title, marker);
                specs.push((
                    ImageSpec {
                        src: unmask(dest_url, marker),
                        alt,
                        title: (!t.is_empty()).then_some(t),
                        width: None,
                    },
                    None,
                    false,
                ));
                i = end;
            }
            Event::InlineHtml(h) => {
                let raw = unmask(h, marker);
                if let Some((spec, height)) = parse_export_img_tag(&raw) {
                    specs.push((spec, height, true));
                    i += 1;
                } else {
                    return Ok(None);
                }
            }
            Event::SoftBreak => i += 1,
            Event::Text(t) if t.trim().is_empty() => i += 1,
            _ => return Ok(None),
        }
    }
    if specs.is_empty() {
        return Ok(None);
    }
    let any_caption = specs
        .iter()
        .any(|(s, _, _)| s.title.as_deref().is_some_and(|t| !t.trim().is_empty()));
    if !wrap_p && !any_caption {
        return Ok(None);
    }
    let all_html = specs.iter().all(|(_, _, is_html)| *is_html);
    let all_width = specs.iter().all(|(s, _, _)| s.width.is_some());
    let is_row = specs.len() > 1 && all_html && all_width;
    let base_cls = if is_row {
        Some("image-row")
    } else if all_html {
        Some("image-line")
    } else {
        None
    };
    let pairs: Vec<(ImageSpec, Option<String>)> = specs.into_iter().map(|(s, h, _)| (s, h)).collect();
    render_image_group_html(&pairs, is_row, base_cls, None, ctx).map(Some)
}

fn render_list(
    buf: &ParseBuf<'_>,
    start: Option<u64>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let marker = buf.marker;
    let mut items_html = Vec::new();
    let mut has_task = false;
    let mut is_tight = true;

    let mut i = 0;
    while i < events.len() {
        if let Event::Start(Tag::Item) = events[i].0 {
            let end = skip_event(events, i);
            let inner = &events[i + 1..end - 1];
            let mut task: Option<bool> = None;
            let mut empty_para_task = false;
            let mut k = 0;
            if let Some((Event::TaskListMarker(checked), _)) = inner.first() {
                task = Some(*checked);
                has_task = true;
                k = 1;
            } else if let Some((Event::Start(Tag::Paragraph), _)) = inner.first()
                && let Some((Event::TaskListMarker(checked), _)) = inner.get(1)
            {
                task = Some(*checked);
                has_task = true;
            } else if let Some((checked, was_para, skip_to)) = empty_task_marker(inner, marker) {
                task = Some(checked);
                has_task = true;
                empty_para_task = was_para;
                k = skip_to;
            }
            // Detect loose list: multiple paragraphs or explicit paragraph tags when nested
            if inner[k..].iter().any(|(e, _)| matches!(e, Event::Start(Tag::Paragraph))) || empty_para_task {
                // pulldown-cmark emits Start(Paragraph) inside loose list items
                is_tight = false;
            }
            let mut item_inner = if is_tight && !inner[k..].iter().any(|(e, _)| is_block_start(e)) {
                render_split_inlines(buf, &inner[k..], false, ctx)?
            } else {
                let mut item_buf = String::new();
                let mut m = k;
                let mut loose_run = Vec::new();
                while m < inner.len() {
                    if is_block_start(&inner[m].0) {
                        if !loose_run.is_empty() {
                            item_buf.push_str(&render_split_inlines(buf, &loose_run, !is_tight, ctx)?);
                            loose_run.clear();
                        }
                        let bend = skip_event(inner, m);
                        if matches!(inner[m].0, Event::Start(Tag::Paragraph)) && is_tight {
                            item_buf.push_str(&render_split_inlines(buf, &inner[m + 1..bend - 1], false, ctx)?);
                        } else {
                            item_buf.push_str(&render_single_block(buf, &inner[m..bend], ctx)?);
                        }
                        m = bend;
                    } else {
                        let bend = skip_event(inner, m);
                        loose_run.extend(inner[m..bend].iter().cloned());
                        m = bend;
                    }
                }
                if !loose_run.is_empty() {
                    item_buf.push_str(&render_split_inlines(buf, &loose_run, !is_tight, ctx)?);
                }
                item_buf
            };
            if empty_para_task {
                item_inner = format!("<p></p>\n{item_inner}");
            }

            if let Some(checked) = task {
                let chk = if checked { " checked=\"\"" } else { "" };
                let box_html = format!(
                    "<input class=\"task-list-item-checkbox\" disabled=\"\"{chk} type=\"checkbox\"> "
                );
                let content = if item_inner.starts_with("<p>") {
                    format!("<p>{box_html}{}", &item_inner[3..])
                } else {
                    format!("{box_html}{item_inner}")
                };
                items_html.push(format!("<li class=\"task-list-item\">{content}</li>\n"));
            } else {
                items_html.push(format!("<li>{item_inner}</li>\n"));
            }
            i = end;
        } else {
            i += 1;
        }
    }

    let tag = if start.is_some() { "ol" } else { "ul" };
    let mut attrs = String::new();
    if has_task {
        attrs.push_str(" class=\"contains-task-list\"");
    }
    if let Some(n) = start.filter(|&n| n != 1) {
        attrs.push_str(&format!(" start=\"{n}\""));
    }
    Ok(format!("<{tag}{attrs}>\n{}</{tag}>\n", items_html.join("")))
}

fn is_url_stop(ch: char) -> bool {
    ch.is_ascii_whitespace()
        || ch.is_ascii_control()
        || matches!(ch, '<' | '>' | '"' | '\'' | '`')
        || matches!(ch, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}')
}

fn trim_url_trailing(url: &str) -> &str {
    let mut end = url.len();
    while end > 0 {
        let Some(ch) = url[..end].chars().next_back() else {
            break;
        };
        if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | ']' | '}') {
            end -= ch.len_utf8();
        } else if ch == ')' {
            let prefix = &url[..end];
            let opens = prefix.bytes().filter(|&b| b == b'(').count();
            let closes = prefix.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    &url[..end]
}

pub(super) fn linkify_bare_urls(text: &str) -> String {
    if !text.contains("://") {
        return escape_html(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while pos < text.len() {
        let rest = &text[pos..];
        let next_http = rest.find("http://").map(|p| (p, 7usize));
        let next_https = rest.find("https://").map(|p| (p, 8usize));
        let found = match (next_http, next_https) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let Some((rel, scheme_len)) = found else {
            out.push_str(&escape_html(rest));
            break;
        };
        let abs = pos + rel;
        let prev_ok = text[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '/');
        if !prev_ok {
            out.push_str(&escape_html(&text[pos..abs + scheme_len]));
            pos = abs + scheme_len;
            continue;
        }
        let mut end = abs + scheme_len;
        for ch in text[end..].chars() {
            if is_url_stop(ch) {
                break;
            }
            end += ch.len_utf8();
        }
        let url = trim_url_trailing(&text[abs..end]);
        if url.len() <= scheme_len {
            out.push_str(&escape_html(&text[pos..abs + scheme_len]));
            pos = abs + scheme_len;
            continue;
        }
        out.push_str(&escape_html(&text[pos..abs]));
        let esc = escape_html(url);
        out.push_str(&format!(r#"<a href="{esc}" rel="noreferrer">{esc}</a>"#));
        pos = abs + url.len();
    }
    out
}

/// Strips `<a href="...">...</a>` wrappers for non-web/non-anchor links in
/// raw HTML blocks and front-matter links when exporting to PDF.
pub(super) fn render_inlines(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let marker = buf.marker;
    let mut out = String::new();
    let mut i = 0;
    let mut link_emitted: Vec<bool> = Vec::new();
    let mut link_depth = 0usize;
    let mut raw_a_depth = 0usize;

    while i < events.len() {
        match &events[i].0 {
            Event::Text(t) => {
                let mut s = unmask(t, marker);
                while let Some((Event::Text(next_t), _)) = events.get(i + 1) {
                    s.push_str(&unmask(next_t, marker));
                    i += 1;
                }
                if link_depth == 0 && raw_a_depth == 0 {
                    out.push_str(&linkify_bare_urls(&s));
                } else {
                    out.push_str(&escape_html(&s));
                }
            }
            Event::Code(t) => out.push_str(&format!("<code>{}</code>", escape_html(&unmask(t, marker)))),
            Event::InlineMath(tex) => {
                let raw = unmask(tex, marker);
                let f = ctx.formulas.render(&raw, false);
                if let Some(w) = f.warning {
                    ctx.push_warning(w);
                }
                out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
            }
            Event::DisplayMath(tex) => {
                let r_start = events[i].1.start;
                match buf.math_tokens.and_then(|m| m.get(&r_start)) {
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::InlineFootnote => {
                        let raw_body = unmask(&buf.orig_src[r_start + 2..tok.end - 1], marker);
                        let n = ctx.footnotes.alloc_inline();
                        let body_html = render_nested_markdown(&raw_body, ctx)?;
                        ctx.footnotes.entries[n - 1].body_html = Some(body_html);
                        let fn_id = ctx.prefix_id(&format!("fn{n}"));
                        let ref_id = ctx.prefix_id(&format!("fnref{n}"));
                        out.push_str(&format!(
                            "<sup class=\"footnote-ref\"><a href=\"#{fn_id}\" id=\"{ref_id}\">[{n}]</a></sup>"
                        ));
                    }
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::InlineParen => {
                        let raw = unmask(&tok.tex, marker);
                        let f = ctx.formulas.render(&raw, false);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::Display => {
                        let raw = unmask(&tok.tex, marker);
                        let f = ctx.formulas.render(&raw, true);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                    _ => {
                        let raw = unmask(tex, marker);
                        let f = ctx.formulas.render(&raw, true);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                }
            }
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out.push_str("<br>\n"),
            Event::Start(Tag::Emphasis) => out.push_str("<em>"),
            Event::End(TagEnd::Emphasis) => out.push_str("</em>"),
            Event::Start(Tag::Strong) => out.push_str("<strong>"),
            Event::End(TagEnd::Strong) => out.push_str("</strong>"),
            Event::Start(Tag::Strikethrough) => out.push_str("<s>"),
            Event::End(TagEnd::Strikethrough) => out.push_str("</s>"),
            Event::Start(Tag::Link { link_type, dest_url, title, .. }) => {
                link_depth += 1;
                let dest = unmask(dest_url, marker);
                let t = unmask(title, marker);
                let raw_href = if *link_type == LinkType::Email && !dest.starts_with("mailto:") {
                    format!("mailto:{dest}")
                } else {
                    dest
                };
                let resolved = if let Some(resolver) = ctx.link_resolver.as_deref_mut() {
                    match resolver(&raw_href) {
                        LinkAction::Keep(h) => Some(h),
                        LinkAction::Unwrap => {
                            ctx.out_of_set_links += 1;
                            None
                        }
                    }
                } else if ctx.opts.pdf && !is_pdf_kept_href(&raw_href) {
                    None
                } else {
                    Some(raw_href)
                };
                if let Some(href) = resolved {
                    link_emitted.push(true);
                    if is_safe_href(&href) {
                        let title_attr = if t.is_empty() {
                            String::new()
                        } else {
                            format!(r#" title="{}""#, escape_html(&t))
                        };
                        out.push_str(&format!(
                            r#"<a href="{}"{title_attr} rel="noreferrer">"#,
                            escape_html(&href)
                        ));
                    } else {
                        out.push_str("<a>");
                    }
                } else {
                    link_emitted.push(false);
                }
            }
            Event::End(TagEnd::Link) => {
                link_depth = link_depth.saturating_sub(1);
                if link_emitted.pop().unwrap_or(true) {
                    out.push_str("</a>");
                }
            }
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let end = skip_event(events, i);
                let alt = collect_image_alt(buf, &events[i + 1..end - 1]);
                let t = unmask(title, marker);
                let spec = ImageSpec {
                    src: unmask(dest_url, marker),
                    alt,
                    title: (!t.is_empty()).then_some(t),
                    width: None,
                };
                out.push_str(&ctx.resolve_and_render_img_with_height(&spec, None)?);
                i = end;
                continue;
            }
            Event::InlineHtml(h) => {
                let raw = unmask(h, marker);
                if buf.in_table_cell && export_table::is_table_structure_tag(&raw) {
                    out.push_str(&escape_html(&raw));
                } else if let Some((spec, height)) = parse_export_img_tag(&raw) {
                    out.push_str(&ctx.resolve_and_render_img_with_height(&spec, height.as_deref())?);
                } else {
                    let (opens, closes) = is_raw_anchor_open_or_close(&raw);
                    if opens {
                        raw_a_depth += 1;
                    } else if closes {
                        raw_a_depth = raw_a_depth.saturating_sub(1);
                    }
                    out.push_str(&sanitize_inline_html_ctx(&raw, ctx));
                }
            }
            Event::FootnoteReference(label) => {
                let key = unmask(label, marker);
                if !ctx.footnotes.defs.contains_key(&key) {
                    out.push_str(&escape_html(&format!("[^{key}]")));
                } else {
                    let (n, sub) = ctx.footnotes.register_ref(&key);
                    let fn_id = ctx.prefix_id(&format!("fn{n}"));
                    let ref_id = if sub == 0 {
                        ctx.prefix_id(&format!("fnref{n}"))
                    } else {
                        ctx.prefix_id(&format!("fnref{n}:{sub}"))
                    };
                    out.push_str(&format!(
                        "<sup class=\"footnote-ref\"><a href=\"#{fn_id}\" id=\"{ref_id}\">[{n}]</a></sup>"
                    ));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(out)
}

pub(super) fn sanitize_inline_html_ctx(raw: &str, ctx: &mut ExportContext<'_>) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
        return String::new();
    }
    let Some((closing, tag, rest, self_close)) = tag_name_and_rest(trimmed) else {
        return escape_html(&decode_entities(raw));
    };
    if tag == "input" && !closing {
        return sanitize_checkbox_input(rest).unwrap_or_default();
    }
    if FORBIDDEN_TAGS.contains(&tag.as_str()) || !ALLOWED_HTML_TAGS.contains(&tag.as_str()) {
        return String::new();
    }
    if closing {
        if tag == "a" && ctx.link_resolver.is_some() && !ctx.raw_link_kept.pop().unwrap_or(true) {
            return String::new();
        }
        return format!("</{tag}>");
    }
    let has_link_resolver = ctx.link_resolver.is_some();
    let (attrs, unwrap_link) = sanitize_tag_attrs_with(
        &tag,
        rest,
        ctx.id_prefix.as_deref(),
        if tag == "a" {
            match ctx.link_resolver.as_mut() {
                Some(r) => Some(&mut **r),
                None => None,
            }
        } else {
            None
        },
    );
    if tag == "a" && has_link_resolver {
        if unwrap_link {
            ctx.out_of_set_links += 1;
            if !self_close {
                ctx.raw_link_kept.push(false);
            }
            return String::new();
        }
        if !self_close {
            ctx.raw_link_kept.push(true);
        }
    }
    let is_void = matches!(tag.as_str(), "br" | "wbr" | "hr" | "col" | "input");
    if is_void {
        format!("<{tag}{attrs}>")
    } else if self_close {
        format!("<{tag}{attrs}></{tag}>")
    } else {
        format!("<{tag}{attrs}>")
    }
}

fn sanitize_tag_attrs_with<'r>(
    tag: &str,
    attr_str: &str,
    id_prefix: Option<&str>,
    mut link_resolver: Option<&mut (dyn FnMut(&str) -> LinkAction + 'r)>,
) -> (String, bool) {
    let mut out = String::new();
    let mut i = 0;
    let bytes = attr_str.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let n_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = attr_str[n_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val: Option<String> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = Some(decode_entities(&attr_str[vs..i]));
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(decode_entities(&attr_str[vs..i]));
            }
        }
        if name.is_empty()
            || name.starts_with("on")
            || name.starts_with("data-")
            || matches!(
                name.as_str(),
                "srcset" | "autofocus" | "contenteditable" | "formaction" | "form" | "name"
            )
        {
            continue;
        }
        let allowed = matches!(
            name.as_str(),
            "style"
                | "class"
                | "title"
                | "align"
                | "color"
                | "open"
                | "id"
                | "colspan"
                | "rowspan"
                | "scope"
                | "headers"
                | "span"
                | "width"
                | "height"
                | "border"
                | "cellpadding"
                | "cellspacing"
                | "start"
                | "type"
                | "reversed"
                | "value"
                | "valign"
                | "dir"
                | "lang"
                | "datetime"
                | "role"
                | "aria-label"
                | "aria-hidden"
                | "aria-level"
                | "aria-sort"
        ) || (tag == "a" && matches!(name.as_str(), "href" | "rel"));
        if !allowed {
            continue;
        }
        if name == "href" {
            if let Some(ref mut v) = val {
                if let Some(resolver) = link_resolver.as_deref_mut() {
                    match resolver(v) {
                        LinkAction::Keep(new_href) => *v = new_href,
                        LinkAction::Unwrap => {
                            return (String::new(), true);
                        }
                    }
                }
                if !is_safe_href(v) {
                    continue;
                }
            }
        }
        if name == "id" {
            if let (Some(prefix), Some(v)) = (id_prefix, val.as_mut()) {
                let t = v.trim();
                if !t.is_empty() {
                    *v = format!("{prefix}-{t}");
                }
            }
        }
        if name == "style" {
            if let Some(ref v) = val {
                let norm = decorate_inline_style(tag, v);
                if !norm.is_empty() {
                    out.push_str(&format!(r#" style="{}""#, escape_html(&norm)));
                }
                continue;
            }
        }
        if tag == "details" && name == "open" {
            continue; // `open=""` is forced on all `<details>` in export
        }
        match val {
            Some(v) => out.push_str(&format!(r#" {name}="{}""#, escape_html(&v))),
            None => out.push_str(&format!(r#" {name}="""#)),
        }
    }
    if tag == "details" {
        out.push_str(r#" open="""#);
    }
    (out, false)
}

pub(crate) fn is_anchor_only_inline(html: &str) -> bool {
    let mut rest = html.trim();
    if rest.is_empty() {
        return false;
    }
    let mut count = 0usize;
    while !rest.is_empty() {
        let Some(after_open) = rest.strip_prefix("<a") else {
            return false;
        };
        if !after_open.chars().next().is_some_and(char::is_whitespace) {
            return false;
        }
        let Some(gt) = find_tag_end(after_open, 0) else {
            return false;
        };
        let attrs = &after_open[..gt];
        if !has_attr_ci(attrs, "id") && !has_attr_ci(attrs, "name") {
            return false;
        }
        let after_gt = &after_open[gt + 1..];
        let Some(tail) = after_gt.strip_prefix("</a>") else {
            return false;
        };
        count += 1;
        rest = tail.trim_start();
    }
    count > 0
}

pub(super) fn render_html_block(raw: &str, ctx: &mut ExportContext<'_>) -> Result<String, ExportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || (trimmed.starts_with("<!--") && trimmed.ends_with("-->")) {
        return Ok(String::new());
    }
    // Check `<p align="left|center|right"><img ...></p>` or `<div align="...">...</div>`
    if let Some((align, inner)) = parse_aligned_img_block(trimmed) {
        let imgs = parse_img_list(inner);
        if !imgs.is_empty() {
            let is_row = imgs.len() > 1 && imgs.iter().all(|(s, _)| s.width.is_some());
            let base = if is_row { "image-row" } else { "image-line" };
            return render_image_group_html(&imgs, is_row, Some(base), Some(align), ctx);
        }
    }
    // Single or multiple `<img ...>` lines
    let imgs = parse_img_list(trimmed);
    if !imgs.is_empty() {
        let is_row = imgs.len() > 1 && imgs.iter().all(|(s, _)| s.width.is_some());
        let base = if is_row { "image-row" } else { "image-line" };
        return render_image_group_html(&imgs, is_row, Some(base), None, ctx);
    }
    // Tight `<div class="columns">` (e.g. inside quotes/lists)
    if let Some(cols) = crate::columns::parse(trimmed) {
        return render_columns(&cols, ctx);
    }
    // General HTML block: pass through sanitized tags and decoded-then-escaped text
    let mut out = String::new();
    for part in scan_html_parts(trimmed, &["script", "style"], |_| true) {
        let raw = &trimmed[part.range];
        if let Some((closing, tag, _)) = part.tag {
            if !closing && tag == "img" {
                if let Some((spec, height)) = parse_export_img_tag(raw) {
                    out.push_str(&ctx.resolve_and_render_img_with_height(&spec, height.as_deref())?);
                }
                continue;
            }
            out.push_str(&sanitize_inline_html_ctx(raw, ctx));
        } else {
            out.push_str(&escape_html(&decode_entities(raw)));
        }
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// One token yielded by `scan_html_parts`: its byte span in the input and,
/// when it is an HTML tag, `(closing, lowercase_tag_name, self_close)`.
pub struct HtmlPart {
    pub range: std::ops::Range<usize>,
    pub tag: Option<(bool, String, bool)>,
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        } else if b == b'<' {
            return None;
        }
        i += 1;
    }
    None
}

fn next_tag_end(s: &str, lt: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let next = *bytes.get(lt + 1)?;
    if next == b'/' {
        bytes
            .get(lt + 2)
            .is_some_and(u8::is_ascii_alphabetic)
            .then(|| find_tag_end(s, lt + 2))
            .flatten()
    } else if next.is_ascii_alphabetic() || next == b'!' || next == b'?' {
        find_tag_end(s, lt + 2)
    } else {
        None
    }
}

fn has_tag_delim(b: u8) -> bool {
    matches!(b, b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Whether `comment` opens a delimited `<script` tag before any delimited `</script`.
fn script_comment_opens_before_close(comment: &[u8]) -> bool {
    const TAG: &[u8] = b"script";
    let mut i = 0;
    while i + 1 + TAG.len() < comment.len() {
        if comment[i] == b'<' {
            if comment[i + 1] == b'/'
                && i + 2 + TAG.len() < comment.len()
                && comment[i + 2..i + 2 + TAG.len()].eq_ignore_ascii_case(TAG)
                && has_tag_delim(comment[i + 2 + TAG.len()])
            {
                return false;
            }
            if comment[i + 1..i + 1 + TAG.len()].eq_ignore_ascii_case(TAG)
                && has_tag_delim(comment[i + 1 + TAG.len()])
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// One past the matching `</tag …>` closing a raw-text element starting at
/// `from`, or `bytes.len()` when unclosed (or for `<plaintext>`).
fn skip_raw_close(bytes: &[u8], from: usize, tag: &[u8]) -> usize {
    if tag == b"plaintext" {
        return bytes.len();
    }
    let is_script = tag.eq_ignore_ascii_case(b"script");
    let mut comment_close_missing = false;
    let mut checked_comment_end = 0usize;
    let mut i = from;
    while i + 2 + tag.len() < bytes.len() {
        if is_script
            && !comment_close_missing
            && i + 4 > checked_comment_end
            && bytes[i..].starts_with(b"<!--")
        {
            match find_bytes(&bytes[i + 4..], b"-->") {
                Some(rel) => {
                    let end = i + 4 + rel;
                    if script_comment_opens_before_close(&bytes[i + 4..end]) {
                        i = end + 3;
                        continue;
                    }
                    checked_comment_end = end;
                }
                None => comment_close_missing = true,
            }
        }
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tag.len()].eq_ignore_ascii_case(tag)
            && has_tag_delim(bytes[i + 2 + tag.len()])
        {
            return bytes[i + 2 + tag.len()..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |off| i + 2 + tag.len() + off + 1);
        }
        i += 1;
    }
    bytes.len()
}

/// Walks `s` using the exporter's HTML tag boundaries, omitting HTML comments
/// and the bodies of `raw_tags` (`<script>`, `<style>`, …). Offsets where
/// `is_html` returns `false` stay text so tags inside formulas or code never
/// open or close HTML elements.
pub fn scan_html_parts(
    s: &str,
    raw_tags: &[&str],
    is_html: impl Fn(usize) -> bool,
) -> Vec<HtmlPart> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    let mut text_start = 0;
    let mut comment_close_missing = false;
    while pos < bytes.len() {
        let Some(rel) = s[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        if !is_html(lt) {
            pos = lt + 1;
            continue;
        }
        let rest = &s[lt..];
        if rest.starts_with("<!--") {
            if !comment_close_missing {
                if let Some(e) = rest[4..].find("-->") {
                    if text_start < lt {
                        out.push(HtmlPart { range: text_start..lt, tag: None });
                    }
                    pos = lt + 4 + e + 3;
                    text_start = pos;
                    continue;
                }
                comment_close_missing = true;
            }
            pos = lt + 1;
            continue;
        }
        let Some(end) = next_tag_end(s, lt) else {
            pos = lt + 1;
            continue;
        };
        if text_start < lt {
            out.push(HtmlPart { range: text_start..lt, tag: None });
        }
        let slice = &s[lt..=end];
        if let Some((closing, tag, _, self_close)) = tag_name_and_rest(slice.trim()) {
            if !closing && !self_close && raw_tags.contains(&tag.as_str()) {
                pos = skip_raw_close(bytes, end + 1, tag.as_bytes());
                text_start = pos;
                continue;
            }
            out.push(HtmlPart {
                range: lt..end + 1,
                tag: Some((closing, tag, self_close)),
            });
        } else {
            out.push(HtmlPart { range: lt..end + 1, tag: None });
        }
        pos = end + 1;
        text_start = pos;
    }
    if text_start < s.len() {
        out.push(HtmlPart { range: text_start..s.len(), tag: None });
    }
    out
}

pub(crate) fn split_tags_and_text(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    let mut text_start = 0;
    while pos < bytes.len() {
        let Some(rel) = s[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        let rest = &s[lt..];
        let tag_end = if rest.starts_with("<!--") {
            rest[4..].find("-->").map(|e| lt + 4 + e + 2)
        } else {
            next_tag_end(s, lt)
        };
        if let Some(end) = tag_end {
            if text_start < lt {
                out.push(&s[text_start..lt]);
            }
            out.push(&s[lt..=end]);
            pos = end + 1;
            text_start = pos;
        } else {
            pos = lt + 1;
        }
    }
    if text_start < s.len() {
        out.push(&s[text_start..]);
    }
    out
}

pub(super) fn balance_html_wrappers(open_stack: &mut Vec<String>, sanitized_html: &str) -> String {
    let mut out = String::with_capacity(sanitized_html.len());
    for part in split_tags_and_text(sanitized_html) {
        if let Some((closing, tag, _, self_close)) = tag_name_and_rest(part.trim())
            && !self_close
            && (tag == "details" || crate::rawview::is_html_wrapper_container(&tag))
        {
            if closing {
                if let Some(pos) = open_stack.iter().rposition(|t| t == &tag) {
                    while open_stack.len() > pos + 1 {
                        if let Some(inner) = open_stack.pop() {
                            out.push_str(&format!("</{inner}>"));
                        }
                    }
                    open_stack.pop();
                    out.push_str(part);
                }
                continue;
            }
            open_stack.push(tag);
        }
        out.push_str(part);
    }
    if out.trim().is_empty() {
        String::new()
    } else {
        out
    }
}
