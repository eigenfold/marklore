//! Footnote cursor tracking and direct model rendering for HTML export.
//! Every reference is looked up in `FootnoteIndex` by its `RefPlace` (full
//! `TextPath` in the body, or `(owner, path)` inside a footnote body); inline
//! footnote bodies are drawn directly from `FootnoteEntry::blocks` without
//! re-parsing their source text.

use std::collections::HashMap;
use std::sync::Arc;

use crate::edit::{Step, TextPath};
use crate::footnotes::{
    FootnoteIndex, FootnoteRef, RefPlace, parse_footnote_ref, parse_inline_footnote,
    split_def_header,
};
use crate::linktarget::{LinkTarget, Place};
use crate::model::{Block, Inline, Marks, RawKind};
use crate::rawview::{self, Align, InlineAtom, RawView};

use super::export_html::{
    HtmlBlockState, format_list, format_list_item, is_pdf_kept_href, is_safe_href,
    linkify_bare_urls, parse_export_img_tag, render_html_block,
};
use super::{ExportContext, ExportError, LinkAction, escape_html, is_anchor_only_inline};

#[derive(Clone, Copy)]
enum CursorStep {
    Top,
    Quote,
    DetailsBody,
    Column(usize),
    ListItem(usize),
}

struct BlockCursor {
    base: TextPath,
    blocks: Vec<Block>,
    pos: usize,
    step_kind: CursorStep,
}

impl BlockCursor {
    fn path_for(&self, idx: usize) -> TextPath {
        let mut p = self.base.clone();
        match self.step_kind {
            CursorStep::Top => p.block = idx,
            CursorStep::Quote => p.steps.push(Step::Quote(idx)),
            CursorStep::DetailsBody => p.steps.push(Step::Details(idx + 1)),
            CursorStep::Column(c) => p.steps.push(Step::Column(c, idx)),
            CursorStep::ListItem(item_ix) => p.steps.push(Step::List(item_ix, idx)),
        }
        p
    }

    fn is_details_body(&self) -> bool {
        matches!(self.step_kind, CursorStep::DetailsBody)
    }

    fn take_block(&mut self, pred: impl Fn(&Block) -> bool) -> Option<(TextPath, Block)> {
        while self.pos < self.blocks.len() && is_invisible(&self.blocks[self.pos]) {
            self.pos += 1;
        }
        if self.pos < self.blocks.len() && pred(&self.blocks[self.pos]) {
            let idx = self.pos;
            self.pos += 1;
            return Some((self.path_for(idx), self.blocks[idx].clone()));
        }
        for idx in self.pos..self.blocks.len() {
            if pred(&self.blocks[idx]) {
                self.pos = idx + 1;
                return Some((self.path_for(idx), self.blocks[idx].clone()));
            }
        }
        None
    }

    fn peek_next_visible(&mut self) -> Option<&Block> {
        while self.pos < self.blocks.len() && is_invisible(&self.blocks[self.pos]) {
            self.pos += 1;
        }
        self.blocks.get(self.pos)
    }
}

fn is_invisible(b: &Block) -> bool {
    matches!(
        b,
        Block::Raw {
            kind: RawKind::Other | RawKind::FrontMatter | RawKind::IndexRun,
            ..
        }
    )
}

pub(super) enum HtmlCursorResult {
    None,
    DetailsOpen(TextPath),
    DetailsClose,
    RawHtml(TextPath),
}

impl HtmlCursorResult {
    pub(super) fn details_summary_path(&self) -> Option<TextPath> {
        match self {
            Self::DetailsOpen(p) => Some(p.clone()),
            _ => None,
        }
    }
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
    cursors: Vec<BlockCursor>,
    active_place: Option<ActiveRefPlace>,
    active_owner: Option<usize>,
}

impl FootnoteState {
    pub(super) fn init(&mut self, index: FootnoteIndex, top_blocks: Vec<Block>) {
        self.cursors.clear();
        self.active_place = None;
        self.active_owner = None;
        if !index.is_empty() {
            self.cursors.push(BlockCursor {
                base: TextPath::top(0),
                blocks: top_blocks,
                pos: 0,
                step_kind: CursorStep::Top,
            });
        }
        self.index = index;
    }

    pub(super) fn pop_top_cursor(&mut self) {
        self.cursors.clear();
        self.active_place = None;
    }

    pub(super) fn cursor_depth(&self) -> usize {
        self.cursors.len()
    }

    pub(super) fn truncate_cursors(&mut self, depth: usize) {
        self.cursors.truncate(depth);
    }

    pub(super) fn enter_footnote_body(&mut self, owner: usize, blocks: Vec<Block>) {
        self.active_owner = Some(owner);
        self.active_place = None;
        self.cursors.clear();
        self.cursors.push(BlockCursor {
            base: TextPath::top(0),
            blocks,
            pos: 0,
            step_kind: CursorStep::Top,
        });
    }

    pub(super) fn leave_footnote_body(&mut self) {
        self.cursors.clear();
        self.active_place = None;
        self.active_owner = None;
    }

    pub(super) fn make_place(&self, path: TextPath) -> RefPlace {
        match self.active_owner {
            Some(owner) => RefPlace::InFootnote { owner, path },
            None => RefPlace::Body(path),
        }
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

    pub(super) fn skip_footnote_def(&mut self) {
        let Some(top) = self.cursors.last_mut() else {
            return;
        };
        if let Some(Block::Raw {
            kind: RawKind::Other,
            source,
            ..
        }) = top.blocks.get(top.pos)
            && split_def_header(source).is_some()
        {
            top.pos += 1;
        }
    }

    pub(super) fn take_paragraph_path(&mut self) -> Option<TextPath> {
        self.cursors
            .last_mut()?
            .take_block(|b| matches!(b, Block::Paragraph(_)))
            .map(|(p, _)| p)
    }

    pub(super) fn take_heading_path(&mut self) -> Option<TextPath> {
        self.cursors
            .last_mut()?
            .take_block(|b| matches!(b, Block::Heading { .. }))
            .map(|(p, _)| p)
    }

    pub(super) fn take_table_path(&mut self) -> Option<TextPath> {
        self.cursors
            .last_mut()?
            .take_block(|b| {
                matches!(b, Block::Raw { kind: RawKind::Table, .. })
            })
            .map(|(p, _)| p)
    }

    pub(super) fn advance_math_display(&mut self) {
        if let Some(top) = self.cursors.last_mut() {
            top.take_block(|b| matches!(b, Block::MathDisplay { .. }));
        }
    }

    pub(super) fn advance_code_or_rule(&mut self, is_code: bool) {
        if let Some(top) = self.cursors.last_mut() {
            let want = if is_code { RawKind::Code } else { RawKind::Rule };
            top.take_block(|b| matches!(b, Block::Raw { kind, .. } if *kind == want));
        }
    }

    pub(super) fn take_columns(&mut self) -> Option<(TextPath, Vec<Vec<Block>>)> {
        let (p, b) = self.cursors.last_mut()?.take_block(|b| {
            matches!(b, Block::Columns(_))
                || matches!(b, Block::Raw { kind: RawKind::Html, source, .. } if crate::columns::is_columns(source))
        })?;
        match b {
            Block::Columns(cols) => Some((p, cols.into_iter().map(|c| c.blocks).collect())),
            Block::Raw {
                kind: RawKind::Html,
                source,
                ..
            } => match rawview::parse(RawKind::Html, &source) {
                RawView::Columns(cols) => {
                    Some((p, cols.into_iter().map(|(_, blocks)| blocks).collect()))
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn take_quote(&mut self, peel_layers: usize) -> Option<(TextPath, Vec<Block>)> {
        let (mut p, b) = self.cursors.last_mut()?.take_block(|b| {
            matches!(b, Block::Quote(_))
                || matches!(b, Block::Raw { kind: RawKind::Quote, .. })
        })?;
        let mut children = match b {
            Block::Quote(children) => children,
            Block::Raw {
                kind: RawKind::Quote,
                source,
                ..
            } => match rawview::parse(RawKind::Quote, &source) {
                RawView::Quote(blocks) => blocks,
                _ => return None,
            },
            _ => return None,
        };
        for _ in 1..peel_layers {
            if children.len() == 1 {
                let first = children.remove(0);
                match first {
                    Block::Quote(inner) => {
                        p.steps.push(Step::Quote(0));
                        children = inner;
                    }
                    Block::Raw {
                        kind: RawKind::Quote,
                        source,
                        ..
                    } => {
                        if let RawView::Quote(inner) = rawview::parse(RawKind::Quote, &source) {
                            p.steps.push(Step::Quote(0));
                            children = inner;
                        } else {
                            children.push(Block::raw(source, RawKind::Quote));
                            break;
                        }
                    }
                    other => {
                        children.push(other);
                        break;
                    }
                }
            } else {
                break;
            }
        }
        Some((p, children))
    }

    pub(super) fn push_quote(&mut self, peel_layers: usize) -> bool {
        if let Some((p, blocks)) = self.take_quote(peel_layers) {
            self.cursors.push(BlockCursor {
                base: p,
                blocks,
                pos: 0,
                step_kind: CursorStep::Quote,
            });
            true
        } else {
            false
        }
    }

    pub(super) fn take_list(&mut self) -> Option<(TextPath, Vec<Vec<Block>>)> {
        let (p, b) = self
            .cursors
            .last_mut()?
            .take_block(|b| matches!(b, Block::List { .. }))?;
        match b {
            Block::List { items, .. } => Some((p, items.into_iter().map(|it| it.blocks).collect())),
            _ => None,
        }
    }

    pub(super) fn push_list_item(&mut self, list_path: &TextPath, item_ix: usize, blocks: Vec<Block>) {
        self.cursors.push(BlockCursor {
            base: list_path.clone(),
            blocks,
            pos: 0,
            step_kind: CursorStep::ListItem(item_ix),
        });
    }

    pub(super) fn push_column(&mut self, col_base: &TextPath, col_ix: usize, blocks: Vec<Block>) {
        self.cursors.push(BlockCursor {
            base: col_base.clone(),
            blocks,
            pos: 0,
            step_kind: CursorStep::Column(col_ix),
        });
    }

    pub(super) fn pop_cursor(&mut self) {
        self.cursors.pop();
    }

    pub(super) fn take_html_or_details(
        &mut self,
        raw: &str,
        markdown_label: bool,
        joined_count: usize,
    ) -> HtmlCursorResult {
        let Some(top) = self.cursors.last_mut() else {
            return HtmlCursorResult::None;
        };
        if top.is_details_body() && crate::details::is_close(raw) {
            self.cursors.pop();
            return HtmlCursorResult::DetailsClose;
        }
        let next_is_details = top
            .peek_next_visible()
            .is_some_and(|b| matches!(b, Block::Details { .. }));
        if (markdown_label || next_is_details) && crate::details::match_open(raw).is_some()
            && let Some((p, Block::Details { children, .. })) =
                top.take_block(|b| matches!(b, Block::Details { .. }))
        {
            let mut summary_path = p.clone();
            summary_path.steps.push(Step::Details(0));
            let body = if children.len() > 1 {
                children[1..].to_vec()
            } else {
                Vec::new()
            };
            self.cursors.push(BlockCursor {
                base: p,
                blocks: body,
                pos: 0,
                step_kind: CursorStep::DetailsBody,
            });
            return HtmlCursorResult::DetailsOpen(summary_path);
        }
        let res = top
            .take_block(|b| matches!(b, Block::Raw { kind: RawKind::Html, .. }))
            .map_or(HtmlCursorResult::None, |(p, _)| HtmlCursorResult::RawHtml(p));
        if joined_count > 1 {
            for _ in 1..joined_count {
                top.take_block(|b| matches!(b, Block::Raw { kind: RawKind::Html, .. }));
            }
        }
        res
    }
}

fn resolve_footnote_link(dest: String, ctx: &mut ExportContext<'_>) -> Option<String> {
    let raw_href = if ctx.link_resolver.is_none() {
        let link = LinkTarget::read(&dest);
        if link.place == Place::Own
            && let Some(anchor) = link.anchor.as_deref()
            && !anchor.is_empty()
            && !anchor.starts_with("fn")
            && !ctx.own_authored_ids.contains(anchor)
            && let Some(real) = ctx.own_anchor_lookup.as_ref().and_then(|m| m.resolve(anchor))
        {
            format!("#{real}")
        } else {
            dest
        }
    } else {
        dest
    };
    if let Some(resolver) = ctx.link_resolver.as_deref_mut() {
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
                let resolved = resolve_footnote_link(eff_dest, ctx);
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
                            if let Some(href) = resolve_footnote_link(dest, ctx) {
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
            if is_anchor_only_inline(&html) {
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
                let mut html_state = HtmlBlockState::default();
                let mut rendered = render_html_block(
                    source,
                    0,
                    false,
                    &mut html_state,
                    HtmlCursorResult::RawHtml(path.clone()),
                    ctx,
                )?;
                html_state.close_all(&mut rendered);
                out.push_str(&rendered);
            }
            RawKind::Other | RawKind::FrontMatter | RawKind::IndexRun => {}
        },
    }
    Ok(())
}
