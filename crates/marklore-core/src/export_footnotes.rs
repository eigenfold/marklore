//! Footnote source-line location table and direct model rendering for HTML export.
//! Every reference is looked up in `FootnoteIndex` by its `RefPlace` (full
//! `TextPath` in the body, or `(owner, path)` inside a footnote body); the
//! block's `TextPath` is found by `(line, BlockRefKind)` from the source, as
//! heading anchors are. Inline footnote bodies are drawn directly from
//! `FootnoteEntry::blocks` without re-parsing their source text.

use std::collections::HashMap;
use std::sync::Arc;

use crate::doc::Document;
use crate::edit::{Step, TextPath};
use crate::footnotes::{
    FootnoteIndex, FootnoteRef, RefPlace, parse_footnote_ref, parse_inline_footnote,
};
use crate::model::{Block, Inline, Marks, RawKind};
use crate::rawview::{self, Align, InlineAtom, RawView};
use crate::read::{BlockRefKind, LocNode};

use super::export_html::{
    HtmlBlockState, format_list, format_list_item, is_safe_href,
    linkify_bare_urls, parse_export_img_tag, render_html_block,
};
use super::{ExportContext, ExportError, escape_html};

pub(super) enum HtmlBlockLoc {
    ByLine(Option<u32>),
    Direct(TextPath),
}

pub(crate) struct ActiveRefPlace {
    place: RefPlace,
    counts: HashMap<String, usize>,
}

#[derive(Default)]
pub(crate) struct FootnoteState {
    pub(crate) index: FootnoteIndex,
    pub(crate) ref_defs: Arc<crate::refdefs::RefDefs>,
    pub(crate) inline_depth: usize,
    pub(crate) column_depth: usize,
    pub(crate) quote_depth: usize,
    pub(crate) quote_reparse_depth: usize,
    places: HashMap<(u32, BlockRefKind), TextPath>,
    active_place: Option<ActiveRefPlace>,
    active_owner: Option<usize>,
}

fn line_starts_of(src: &str) -> Vec<usize> {
    crate::properties::line_ranges(src).map(|(r, _)| r.start).collect()
}

fn line_at(line_starts: &[usize], byte: usize) -> u32 {
    line_starts.partition_point(|&s| s <= byte).max(1) as u32
}

fn build_body_places(
    index: &FootnoteIndex,
    doc: &Document,
    full_src: &str,
) -> HashMap<(u32, BlockRefKind), TextPath> {
    let mut out = HashMap::new();
    let ranges = crate::slug::opened_ranges(doc, full_src);
    let line_starts = line_starts_of(full_src);
    let line_of = |byte: usize| line_at(&line_starts, byte);
    let n = doc.blocks.len().min(ranges.len());
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        let mut first = 0usize;
        while first < n {
            let start = ranges[first].start;
            let mut after = first + 1;
            while after < n && ranges[after].start <= start {
                after += 1;
            }
            if (first..after).any(|ix| index.block_has_refs(ix)) {
                let from = start.min(full_src.len());
                let to = ranges[after - 1].end.min(full_src.len()).max(from);
                if after == first + 1 {
                    match &doc.blocks[first].block {
                        Block::Paragraph(_) => {
                            out.entry((line_of(from), BlockRefKind::Paragraph))
                                .or_insert_with(|| TextPath::top(first));
                        }
                        Block::Heading { .. } => {
                            out.entry((line_of(from), BlockRefKind::Heading))
                                .or_insert_with(|| TextPath::top(first));
                        }
                        Block::Raw { kind: RawKind::Table, .. } => {
                            out.entry((line_of(from), BlockRefKind::Table))
                                .or_insert_with(|| TextPath::top(first));
                        }
                        Block::Raw { kind: RawKind::Html, source, .. }
                            if crate::columns::parse(source).is_none() =>
                        {
                            out.entry((line_of(from), BlockRefKind::RawHtml))
                                .or_insert_with(|| TextPath::top(first));
                        }
                        Block::Raw { kind: RawKind::Quote, source, .. } => {
                            let inner = crate::quote::quote_inner(source, 0);
                            if !inner.trim().is_empty() {
                                let places = crate::quote::quote_places(source, &inner, from);
                                let (_, mut cl) = crate::read::parse_blocks_with_locs(&inner);
                                LocNode::map_offsets(&mut cl, |off| {
                                    places.get(off).copied().unwrap_or(from)
                                });
                                LocNode::collect_into(vec![LocNode::Quote(cl)], first, line_of, &mut out);
                            }
                        }
                        _ => {
                            if let Some(slice) = full_src.get(from..to) {
                                let (_, mut locs) = crate::read::parse_blocks_with_locs(slice);
                                LocNode::map_offsets(&mut locs, |off| from + off);
                                LocNode::collect_into(locs, first, line_of, &mut out);
                            }
                        }
                    }
                } else if let Some(slice) = full_src.get(from..to) {
                    let (_, mut locs) = crate::read::parse_blocks_with_locs(slice);
                    LocNode::map_offsets(&mut locs, |off| from + off);
                    LocNode::collect_into(locs, first, line_of, &mut out);
                }
            }
            first = after;
        }
    });
    out
}

impl FootnoteState {
    pub(super) fn init(&mut self, index: FootnoteIndex, doc: &Document, full_src: &str) {
        self.places.clear();
        self.active_place = None;
        self.active_owner = None;
        if !index.is_empty() {
            self.places = build_body_places(&index, doc, full_src);
        }
        self.index = index;
    }

    pub(super) fn clear_places(&mut self) {
        self.places.clear();
        self.active_place = None;
    }

    pub(super) fn enter_footnote_body(&mut self, owner: usize, def_src: &str) {
        self.active_owner = Some(owner);
        self.active_place = None;
        self.places.clear();
        if self.index.owner_has_refs(owner) {
            let line_starts = line_starts_of(def_src);
            let line_of = |byte: usize| line_at(&line_starts, byte);
            let (_, locs) = crate::read::with_ref_defs_arc(&self.ref_defs, || {
                crate::read::parse_blocks_with_locs(def_src)
            });
            LocNode::collect_into(locs, 0, line_of, &mut self.places);
        }
    }

    pub(super) fn leave_footnote_body(&mut self) {
        self.places.clear();
        self.active_place = None;
        self.active_owner = None;
    }

    pub(super) fn path_at(&self, line: Option<u32>, kind: BlockRefKind) -> Option<TextPath> {
        let ln = line?;
        self.places.get(&(ln, kind)).cloned()
    }

    pub(super) fn place_at(&self, line: Option<u32>, kind: BlockRefKind) -> Option<RefPlace> {
        self.path_at(line, kind).map(|p| self.make_place(p))
    }

    pub(super) fn make_place(&self, path: TextPath) -> RefPlace {
        RefPlace::at(self.active_owner, path)
    }

    pub(super) fn swap_place(&mut self, place: Option<RefPlace>) -> Option<ActiveRefPlace> {
        let next = place.map(|place| ActiveRefPlace {
            place,
            counts: HashMap::new(),
        });
        std::mem::replace(&mut self.active_place, next)
    }

    pub(super) fn restore_place(&mut self, prev: Option<ActiveRefPlace>) {
        self.active_place = prev;
    }

    pub(super) fn next_ref_at(&mut self, source: &str) -> Option<FootnoteRef> {
        let active = self.active_place.as_mut()?;
        let occ = {
            let entry = active.counts.entry(source.to_string()).or_insert(0);
            let cur = *entry;
            *entry += 1;
            cur
        };
        self.index.ref_at(&active.place, source, occ)
    }

    pub(super) fn active_owner_is_some(&self) -> bool {
        self.active_owner.is_some()
    }
}

fn render_model_inlines(
    inlines: &[Inline],
    place: RefPlace,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let prev = ctx.footnotes.swap_place(Some(place));
    let mut html_state = HtmlBlockState::default();
    let mut out = String::new();
    let res = push_model_inlines(inlines, &mut html_state, 0, &mut out, ctx);
    html_state.close_segment(&mut out);
    ctx.footnotes.restore_place(prev);
    res?;
    Ok(out)
}

fn push_model_inlines(
    inlines: &[Inline],
    html_state: &mut HtmlBlockState,
    link_depth: usize,
    out: &mut String,
    ctx: &mut ExportContext<'_>,
) -> Result<(), ExportError> {
    let wrap_marks = |marks: Marks, inner: &str| -> String {
        let mut s = inner.to_string();
        if marks.code {
            s = format!("<code>{s}</code>");
        }
        if marks.strike {
            s = format!("<s>{s}</s>");
        }
        if marks.em {
            s = format!("<em>{s}</em>");
        }
        if marks.strong {
            s = format!("<strong>{s}</strong>");
        }
        s
    };

    for inline in inlines {
        match inline {
            Inline::Text { text, marks } => {
                let body = if link_depth == 0 && !marks.code && !html_state.has_live("a") {
                    linkify_bare_urls(text)
                } else {
                    escape_html(text)
                };
                out.push_str(&wrap_marks(*marks, &body));
            }
            Inline::Code { text, marks } => {
                let inner = format!("<code>{}</code>", escape_html(text));
                out.push_str(&wrap_marks(*marks, &inner));
            }
            Inline::Math { tex, delim } => {
                let f = ctx.formulas.render(tex, delim.is_display());
                if let Some(w) = f.warning {
                    ctx.push_warning(w);
                }
                out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
            }
            Inline::Link {
                dest,
                title,
                ref_label,
                children,
            } => {
                let (eff_dest, eff_title) = if let Some(rl) = ref_label {
                    match ctx.footnotes.ref_defs.get(rl.label()) {
                        Some((d, t)) => (d.to_string(), t.to_string()),
                        None => (dest.clone(), title.clone()),
                    }
                } else {
                    (dest.clone(), title.clone())
                };
                let resolved = ctx.written_href(&eff_dest);
                if let Some(href) = &resolved {
                    if is_safe_href(href) {
                        let title_attr = if eff_title.is_empty() {
                            String::new()
                        } else {
                            format!(r#" title="{}""#, escape_html(&eff_title))
                        };
                        out.push_str(&format!(
                            r#"<a href="{}"{title_attr} rel="noreferrer">"#,
                            escape_html(href)
                        ));
                    } else {
                        out.push_str("<a>");
                    }
                }
                push_model_inlines(children, html_state, link_depth + 1, out, ctx)?;
                if resolved.is_some() {
                    out.push_str("</a>");
                }
            }
            Inline::Html { mark, children } => {
                html_state.emit_tag(&mark.open, (0, 0), false, link_depth > 0, out, true, None, ctx);
                push_model_inlines(children, html_state, link_depth, out, ctx)?;
                html_state.emit_tag(&mark.close, (0, 0), false, link_depth > 0, out, true, None, ctx);
            }
            Inline::Raw { source } => {
                if parse_footnote_ref(source).is_some() || parse_inline_footnote(source).is_some() {
                    if let Some(fref) = ctx.footnotes.next_ref_at(source) {
                        let fn_id = ctx.prefix_id(&FootnoteIndex::note_id(fref.num));
                        let ref_id = ctx.prefix_id(&fref.backref_id);
                        out.push_str(&format!(
                            "<sup class=\"footnote-ref\"><a href=\"#{fn_id}\" id=\"{ref_id}\">[{}]</a></sup>",
                            fref.num
                        ));
                    } else {
                        out.push_str(&escape_html(source));
                    }
                } else if let Some(spec) = crate::read::with_ref_defs_arc(&ctx.footnotes.ref_defs, || {
                    crate::images::parse_inline_image(source)
                }) {
                    out.push_str(&ctx.resolve_and_render_img_with_height(&spec, None)?);
                } else if let Some((spec, height)) = parse_export_img_tag(source) {
                    out.push_str(&ctx.resolve_and_render_img_with_height(&spec, height.as_deref())?);
                } else {
                    match rawview::inline_atom(source) {
                        InlineAtom::Break => {
                            out.push_str("<br>\n");
                        }
                        InlineAtom::Autolink { text, dest: Some(dest) } => {
                            if let Some(href) = ctx.written_href(&dest) {
                                if is_safe_href(&href) {
                                    out.push_str(&format!(
                                        r#"<a href="{}" rel="noreferrer">{}</a>"#,
                                        escape_html(&href),
                                        escape_html(&text)
                                    ));
                                } else {
                                    out.push_str(&format!("<a>{}</a>", escape_html(&text)));
                                }
                            } else {
                                out.push_str(&escape_html(&text));
                            }
                        }
                        InlineAtom::Autolink { text, dest: None } => {
                            out.push_str(&escape_html(&text));
                        }
                        InlineAtom::Hidden => {
                            html_state.emit_tag(source, (0, 0), false, link_depth > 0, out, true, None, ctx);
                        }
                        InlineAtom::Source => {
                            out.push_str(&escape_html(source));
                        }
                    }
                }
            }
            Inline::SoftBreak => {
                out.push('\n');
            }
            Inline::HardBreak => {
                out.push_str("<br>\n");
            }
        }
    }
    Ok(())
}

fn render_model_table(
    tbl: &rawview::TableView,
    path: &TextPath,
    owner: usize,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let align_attr = |col: usize| -> &'static str {
        match tbl.align.get(col).copied().unwrap_or(Align::None) {
            Align::Left => " style=\"text-align:left\"",
            Align::Center => " style=\"text-align:center\"",
            Align::Right => " style=\"text-align:right\"",
            Align::None => "",
        }
    };
    let mut head_html = String::new();
    if !tbl.header.is_empty() {
        head_html.push_str("<thead>\n<tr>\n");
        for (c, cell) in tbl.header.iter().enumerate() {
            let place = RefPlace::InFootnote {
                owner,
                path: TextPath {
                    cell: Some((0, c)),
                    ..path.clone()
                },
            };
            let html = render_model_inlines(cell, place, ctx)?;
            head_html.push_str(&format!("<th{}>{html}</th>\n", align_attr(c)));
        }
        head_html.push_str("</tr>\n</thead>\n");
    }
    let mut body_html = String::new();
    if !tbl.rows.is_empty() {
        body_html.push_str("<tbody>\n");
        for (r, row) in tbl.rows.iter().enumerate() {
            body_html.push_str("<tr>\n");
            for (c, cell) in row.iter().enumerate() {
                let place = RefPlace::InFootnote {
                    owner,
                    path: TextPath {
                        cell: Some((r + 1, c)),
                        ..path.clone()
                    },
                };
                let html = render_model_inlines(cell, place, ctx)?;
                body_html.push_str(&format!("<td{}>{html}</td>\n", align_attr(c)));
            }
            body_html.push_str("</tr>\n");
        }
        body_html.push_str("</tbody>\n");
    }
    Ok(format!(
        "<div class=\"table-scroll folio-table-{}\" role=\"region\"><table>\n{head_html}{body_html}</table>\n</div>\n",
        ctx.opts.table_style.as_str(),
    ))
}

/// Renders the parsed `blocks` of inline footnote `owner` directly from the
/// document model without re-parsing its Markdown source.
pub(super) fn render_model_blocks(
    blocks: &[Block],
    owner: usize,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let prev_owner = ctx.footnotes.active_owner;
    ctx.footnotes.active_owner = Some(owner);
    ctx.footnotes.inline_depth += 1;
    let mut out = String::new();
    let res = (|| -> Result<(), ExportError> {
        for (i, block) in blocks.iter().enumerate() {
            render_model_block(block, &TextPath::top(i), owner, &mut out, ctx)?;
        }
        Ok(())
    })();
    ctx.footnotes.inline_depth = ctx.footnotes.inline_depth.saturating_sub(1);
    ctx.footnotes.active_owner = prev_owner;
    res?;
    Ok(out)
}

fn render_model_block(
    block: &Block,
    path: &TextPath,
    owner: usize,
    out: &mut String,
    ctx: &mut ExportContext<'_>,
) -> Result<(), ExportError> {
    match block {
        Block::Paragraph(inlines) => {
            let html = render_model_inlines(
                inlines,
                RefPlace::InFootnote {
                    owner,
                    path: path.clone(),
                },
                ctx,
            )?;
            if crate::htmltarget::is_only_link_targets(&html) {
                out.push_str(&format!("<p class=\"anchor-only\">{html}</p>\n"));
            } else {
                out.push_str(&format!("<p>{html}</p>\n"));
            }
        }
        Block::Heading { level, content } => {
            let lvl = (*level).saturating_add(ctx.heading_shift).min(6);
            let html = render_model_inlines(
                content,
                RefPlace::InFootnote {
                    owner,
                    path: path.clone(),
                },
                ctx,
            )?;
            // Headings of a note's footnotes are no places to link to.
            out.push_str(&format!("<h{lvl}>{html}</h{lvl}>\n"));
        }
        Block::List { start, tight, items, .. } => {
            let has_task = items.iter().any(|it| it.task.is_some());
            let mut items_html = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let mut inner = String::new();
                if *tight && item.blocks.len() == 1
                    && let Block::Paragraph(inlines) = &item.blocks[0]
                {
                    let mut cp = path.clone();
                    cp.steps.push(Step::List(i, 0));
                    inner = render_model_inlines(
                        inlines,
                        RefPlace::InFootnote { owner, path: cp },
                        ctx,
                    )?;
                } else {
                    for (c, child) in item.blocks.iter().enumerate() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::List(i, c));
                        render_model_block(child, &cp, owner, &mut inner, ctx)?;
                    }
                }
                items_html.push(format_list_item(inner, item.task, false));
            }
            out.push_str(&format_list(*start, items_html, has_task));
        }
        Block::Quote(children) => {
            let mut inner = String::new();
            for (i, child) in children.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Quote(i));
                render_model_block(child, &cp, owner, &mut inner, ctx)?;
            }
            if !inner.is_empty() {
                out.push_str(&format!("<blockquote>\n{inner}</blockquote>\n"));
            }
        }
        Block::Details { fold, children } => {
            let mut sum_html = String::new();
            if let Some(Block::Paragraph(inlines) | Block::Heading { content: inlines, .. }) =
                children.first()
            {
                let mut sp = path.clone();
                sp.steps.push(Step::Details(0));
                sum_html = render_model_inlines(
                    inlines,
                    RefPlace::InFootnote { owner, path: sp },
                    ctx,
                )?;
            }
            let mut body_html = String::new();
            for (i, child) in children.iter().enumerate().skip(1) {
                let mut cp = path.clone();
                cp.steps.push(Step::Details(i));
                render_model_block(child, &cp, owner, &mut body_html, ctx)?;
            }
            let open_attr = if fold.open || !ctx.interactive_folds() {
                " open=\"\""
            } else {
                ""
            };
            out.push_str(&format!(
                "<details data-export-fold=\"\"{open_attr}>\n<summary>{sum_html}</summary>\n{body_html}</details>\n"
            ));
        }
        Block::Columns(cols) => {
            out.push_str("<div class=\"columns\">\n");
            for (c, col) in cols.iter().enumerate() {
                if let Some(w) = col.width_share() {
                    out.push_str(&format!("<div class=\"column\" style=\"--share: {w}\">\n"));
                } else {
                    out.push_str("<div class=\"column\">\n");
                }
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Column(c, i));
                    render_model_block(child, &cp, owner, out, ctx)?;
                }
                out.push_str("</div>\n");
            }
            out.push_str("</div>\n");
        }
        Block::MathDisplay { tex } => {
            let f = ctx.formulas.render(tex.trim(), true);
            if let Some(w) = f.warning {
                ctx.push_warning(w);
            }
            out.push_str(&format!("<div class=\"math-block\">{}</div>\n", f.html));
        }
        Block::Raw { kind, source, .. } => match kind {
            RawKind::Rule => out.push_str("<hr>\n"),
            RawKind::Code => {
                if let RawView::Code { lang, code } = rawview::parse(RawKind::Code, source) {
                    let lang_str = lang.unwrap_or_default();
                    let body = if !lang_str.is_empty() {
                        ctx.highlighter
                            .highlight(&lang_str, &code)
                            .unwrap_or_else(|| escape_html(&code))
                    } else {
                        escape_html(&code)
                    };
                    if lang_str.is_empty() {
                        out.push_str(&format!("<pre><code>{body}</code></pre>\n"));
                    } else {
                        out.push_str(&format!(
                            "<pre><code class=\"language-{}\">{body}</code></pre>\n",
                            escape_html(&lang_str)
                        ));
                    }
                } else {
                    out.push_str(&format!("<pre><code>{}</code></pre>\n", escape_html(source)));
                }
            }
            RawKind::Table => {
                if let RawView::Table(tbl) = rawview::parse(RawKind::Table, source) {
                    out.push_str(&render_model_table(&tbl, path, owner, ctx)?);
                } else {
                    out.push_str(&format!("<pre><code>{}</code></pre>\n", escape_html(source)));
                }
            }
            RawKind::Quote => {
                if let RawView::Quote(children) = rawview::parse(RawKind::Quote, source) {
                    let mut inner = String::new();
                    for (i, child) in children.iter().enumerate() {
                        let mut cp = path.clone();
                        cp.steps.push(Step::Quote(i));
                        render_model_block(child, &cp, owner, &mut inner, ctx)?;
                    }
                    if !inner.is_empty() {
                        out.push_str(&format!("<blockquote>\n{inner}</blockquote>\n"));
                    }
                }
            }
            RawKind::Html => {
                if ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH
                    && let RawView::Columns(cols) = rawview::parse(RawKind::Html, source)
                {
                    out.push_str("<div class=\"columns\">\n");
                    ctx.footnotes.column_depth += 1;
                    let res = (|| -> Result<(), ExportError> {
                        for (c, (w, blocks)) in cols.into_iter().enumerate() {
                            if let Some(w) = w {
                                out.push_str(&format!("<div class=\"column\" style=\"--share: {w}\">\n"));
                            } else {
                                out.push_str("<div class=\"column\">\n");
                            }
                            for (i, child) in blocks.iter().enumerate() {
                                let mut cp = path.clone();
                                cp.steps.push(Step::Column(c, i));
                                render_model_block(child, &cp, owner, out, ctx)?;
                            }
                            out.push_str("</div>\n");
                        }
                        Ok(())
                    })();
                    ctx.footnotes.column_depth -= 1;
                    res?;
                    out.push_str("</div>\n");
                } else {
                    let mut html_state = HtmlBlockState::default();
                    let mut rendered = render_html_block(
                        source,
                        0,
                        false,
                        &mut html_state,
                        HtmlBlockLoc::Direct(path.clone()),
                        ctx,
                    )?;
                    html_state.close_all(&mut rendered);
                    out.push_str(&rendered);
                }
            }
            RawKind::Other | RawKind::FrontMatter | RawKind::IndexRun => {}
        },
    }
    Ok(())
}
