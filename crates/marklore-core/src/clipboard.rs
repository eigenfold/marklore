//! Clipboard copy and paste matching the Marklore Electron editor
//! (`src/rich/editor.js::clipboardTextParser`, `src/rich/links.js::handlePaste`,
//! and `src/rich/markdown.js`).

use std::ops::Range;
use std::sync::Arc;

use crate::doc::Document;
use crate::edit::{Caret, Flat, Step, TextPath, block_at_mut, is_text};
use crate::export::escape_html;
use crate::model::{Block, Inline, Marks, RawKind, normalise_inlines};
use crate::rawview::{self, Align, HtmlBlock, HtmlInline, RawView};
use crate::read::parse_blocks;
use crate::refdefs::RefDefs;
use crate::select::{SelectionRange, TaskSel};
use crate::write::write_inlines;

/// Matches `src/rich/links.js::handlePaste`: a single token with no whitespace
/// that looks like a web URL, mailto, hash anchor, path, or `.md` note link.
pub fn is_paste_link_url(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return false;
    }
    let low = t.to_ascii_lowercase();
    if low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("mailto:")
        || low.starts_with('#')
        || low.starts_with('/')
        || low.starts_with("./")
        || low.starts_with("../")
    {
        return true;
    }
    // `^[\w%-]+\.md\b` (case-insensitive)
    let bytes = low.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'%' | b'-'))
    {
        i += 1;
    }
    if i == 0 || !low[i..].starts_with(".md") {
        return false;
    }
    let after = i + 3;
    after == bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_')
}

/// Serializes a resolved inline image through `write.rs` via an `Inline::Link`
/// model node so destination, title, and alt-text escaping match the editor writer.
fn write_inline_image(alt: &str, dest: String, title: String) -> String {
    let children = vec![Inline::Text { text: alt.to_string(), marks: Marks::default() }];
    let link = Inline::Link { dest, title, ref_label: None, children };
    let md = if alt.is_empty() || alt.contains(['[', ']']) {
        write_inlines(&[link], true)
    } else {
        write_inline_fragment(&[link])
    };
    format!("!{md}")
}

/// Resolves reference links and reference images in `inlines` using `defs`
/// into self-contained inline links/images, returning `true` if any changed.
pub(crate) fn inline_ref_links(inlines: &mut [Inline], defs: &Arc<RefDefs>) -> bool {
    if defs.is_empty() {
        return false;
    }
    let mut changed = false;
    for inline in inlines {
        match inline {
            Inline::Link { dest, title, ref_label, children } => {
                if inline_ref_links(children, defs) {
                    changed = true;
                }
                if let Some(lr) = ref_label.as_ref() {
                    if let Some((d, t)) = defs.get(lr.label()) {
                        *dest = d.to_string();
                        *title = t.to_string();
                        *ref_label = None;
                        changed = true;
                    }
                }
            }
            Inline::Html { children, .. } => {
                if inline_ref_links(children, defs) {
                    changed = true;
                }
            }
            Inline::Raw { source } => {
                if crate::images::is_ref_image_syntax(source) {
                    if let Some(spec) =
                        crate::read::with_ref_defs_arc(defs, || crate::images::parse_inline_image(source))
                    {
                        let title = spec.title.as_deref().unwrap_or_default().to_string();
                        *source = write_inline_image(&spec.alt, spec.src.to_string(), title);
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    }
    changed
}

pub(crate) fn inline_ref_links_in_block(block: &mut Block, defs: &Arc<RefDefs>) -> bool {
    if defs.is_empty() {
        return false;
    }
    match block {
        Block::Paragraph(inl) | Block::Heading { content: inl, .. } => inline_ref_links(inl, defs),
        Block::List { items, .. } => {
            let mut changed = false;
            for item in items {
                for b in &mut item.blocks {
                    if inline_ref_links_in_block(b, defs) {
                        changed = true;
                    }
                }
            }
            changed
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            let mut changed = false;
            for b in children {
                if inline_ref_links_in_block(b, defs) {
                    changed = true;
                }
            }
            changed
        }
        Block::Columns(cols) => {
            let mut changed = false;
            for col in cols {
                for b in &mut col.blocks {
                    if inline_ref_links_in_block(b, defs) {
                        changed = true;
                    }
                }
            }
            changed
        }
        Block::Raw { source, kind: RawKind::Table, .. } => {
            if let Some(updated) = crate::cell::inline_table_ref_links(source, defs) {
                *source = updated;
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Writes inline content unescaped when it parses back as the same inlines,
/// otherwise escaped (matching `write::checked` for inline fragments).
fn write_inline_fragment(inlines: &[Inline]) -> String {
    if inlines.is_empty() {
        return String::new();
    }
    let plain = write_inlines(inlines, false);
    if !plain.starts_with([' ', '\t'])
        && !plain.ends_with([' ', '\t'])
        && parse_blocks(&plain).as_slice() == [Block::Paragraph(inlines.to_vec())]
    {
        return plain;
    }
    write_inlines(inlines, true)
}

/// Rendered clipboard copy (`Ctrl+Shift+C`): HTML fragment + clean plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedCopy {
    pub html: String,
    pub text: String,
}

pub fn parse_task_box_fragment(html: &str, plain: &str) -> Option<(bool, bool)> {
    if !html.contains("task-list-item-checkbox") {
        return None;
    }
    match plain {
        "[x]" => Some((true, false)),
        "[ ]" => Some((false, false)),
        "[x] " => Some((true, true)),
        "[ ] " => Some((false, true)),
        _ => None,
    }
}

fn task_prefix_info(doc: &Document, path: &TextPath, task: TaskSel) -> Option<(String, bool, bool)> {
    if task == TaskSel::None {
        return None;
    }
    let (done, gap_removed) = doc.task_item_info(path)?;
    let gap = !gap_removed;
    let md = match task {
        TaskSel::None => return None,
        TaskSel::Gap => if gap { " ".to_string() } else { String::new() },
        TaskSel::Box => if done { "[x]".to_string() } else { "[ ]".to_string() },
        TaskSel::BoxAndGap => format!("[{}]{}", if done { 'x' } else { ' ' }, if gap { " " } else { "" }),
    };
    Some((md, done, gap))
}

fn trim_doc_end(d: &mut Document, range: &SelectionRange) {
    let b = &range.end;
    let max_block = b.path.block.min(d.blocks.len().saturating_sub(1));
    if !d.blocks.is_empty() {
        d.blocks.truncate(max_block + 1);
    }
    let b_leaves_after: Vec<TextPath> = d
        .leaf_paths()
        .into_iter()
        .filter(|p| p.block == b.path.block && *p > b.path)
        .collect();
    for p in b_leaves_after.iter().rev() {
        d.remove_text_block(p);
    }
    if !range.end_after {
        if b.at == 0 {
            if range.end_task != TaskSel::None {
                let len = d.flat(&b.path).map_or(0, |f| f.text.len());
                if len > 0 {
                    d.delete_range(&b.path, 0, len);
                }
                if range.end_task == TaskSel::Box {
                    d.set_task_gap_removed(&b.path, true);
                }
            } else {
                d.remove_text_block(&b.path);
            }
        } else if let Some(f) = d.flat(&b.path) {
            let len = f.text.len();
            d.delete_range(&b.path, b.at.min(len), len);
        }
    }
}

fn trim_doc_start(d: &mut Document, range: &SelectionRange) -> usize {
    let a = &range.start;
    let a_len = d.flat(&a.path).map_or(0, |f| f.text.len());
    let a_leaves_before: Vec<TextPath> = d
        .leaf_paths()
        .into_iter()
        .filter(|p| p.block == a.path.block && *p < a.path)
        .collect();
    let drop_a = !range.start_before
        && a.at >= a_len
        && (d.blocks.len() > 1 || (a.at > 0 && d.leaf_paths().len() > 1))
        && range.task == TaskSel::None;
    let before_len = d.blocks.len();
    if drop_a {
        d.remove_text_block(&a.path);
    } else if !range.start_before {
        if a.at > 0 {
            d.delete_range(&a.path, 0, a.at);
            if let Some(Block::Heading { content, .. }) = d.node(&a.path).cloned()
                && let Some(node) = d.node_mut(&a.path)
            {
                *node = Block::Paragraph(content);
            }
        }
        if d.task_item_info(&a.path).is_some() {
            let keep_box = range.includes_task_box(&a.path);
            let keep_gap = matches!(range.task, TaskSel::BoxAndGap | TaskSel::Gap);
            d.trim_start_task_prefix(&a.path, keep_box, keep_gap);
        }
    }
    for p in a_leaves_before.iter().rev() {
        d.remove_text_block(p);
    }

    let first_orig = if d.blocks.len() < before_len {
        a.path.block + 1
    } else {
        a.path.block
    };
    let drain_n = a.path.block.min(d.blocks.len());
    if drain_n > 0 {
        d.blocks.drain(..drain_n);
    }
    first_orig
}

/// Clones `doc` and trims it down to `range` across blocks, returning
/// the trimmed document and the original top-level block index of `trimmed.blocks[0]`.
fn trim_selection_doc(doc: &Document, range: &SelectionRange) -> (Document, usize) {
    let mut d = doc.clone();
    trim_doc_end(&mut d, range);
    let first_orig = trim_doc_start(&mut d, range);
    (d, first_orig)
}

fn trim_between_raw_html(
    doc: &Document,
    range: &SelectionRange,
    raw_a: Option<&TextPath>,
    raw_b: Option<&TextPath>,
) -> Option<(Document, usize)> {
    let mut d = doc.clone();
    if let Some(rb) = raw_b {
        let max_block = rb.block.min(d.blocks.len().saturating_sub(1));
        if !d.blocks.is_empty() {
            d.blocks.truncate(max_block + 1);
        }
        if rb.steps.is_empty() {
            if rb.block < d.blocks.len() {
                d.blocks.remove(rb.block);
            }
        } else {
            let doomed: Vec<TextPath> = d
                .leaf_paths()
                .into_iter()
                .filter(|p| p.block == rb.block && *p >= *rb)
                .collect();
            for p in doomed.iter().rev() {
                d.remove_text_block(p);
            }
        }
    } else {
        trim_doc_end(&mut d, range);
    }

    if d.blocks.is_empty() {
        return None;
    }

    let first_orig = if let Some(ra) = raw_a {
        if ra.steps.is_empty() {
            let drain_n = (ra.block + 1).min(d.blocks.len());
            d.blocks.drain(..drain_n);
            ra.block + 1
        } else {
            let before_len = d.blocks.len();
            let doomed: Vec<TextPath> = d
                .leaf_paths()
                .into_iter()
                .filter(|p| p.block == ra.block && *p <= *ra)
                .collect();
            for p in doomed.iter().rev() {
                d.remove_text_block(p);
            }
            let first = if d.blocks.len() < before_len { ra.block + 1 } else { ra.block };
            let drain_n = ra.block.min(d.blocks.len());
            if drain_n > 0 {
                d.blocks.drain(..drain_n);
            }
            first
        }
    } else {
        if range.start.path.block >= d.blocks.len() {
            return None;
        }
        trim_doc_start(&mut d, range)
    };
    (!d.blocks.is_empty()).then_some((d, first_orig))
}

fn save_trimmed_markdown(doc: &Document, mut d: Document) -> String {
    let defs = doc.ref_defs_arc();
    if !defs.is_empty() {
        for entry in &mut d.blocks {
            inline_ref_links_in_block(&mut entry.block, defs);
        }
    }
    d.save().trim_matches(['\n', '\r', '\u{feff}']).to_string()
}

fn join_non_empty(a: &str, b: &str, sep: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        (false, false) => format!("{a}{sep}{b}"),
    }
}

fn collect_raw_html_slices(
    doc: &Document,
    raw_path: &TextPath,
    start_slot: usize,
    start_at: usize,
    end_slot: Option<(usize, usize)>,
) -> (String, String) {
    use crate::rawview::HtmlSlotKind;
    let Some(texts) = doc.raw_html_slots(raw_path) else {
        return (String::new(), String::new());
    };
    let mut emitted: Vec<(HtmlSlotKind, String, String, bool)> = Vec::new();
    for (slot_ix, slot) in texts.slots.iter().enumerate() {
        if slot_ix < start_slot || end_slot.is_some_and(|(es, _)| slot_ix > es) {
            continue;
        }
        if doc.is_html_slot_hidden(raw_path, slot) {
            continue;
        }
        let orig_len = slot.flat.text.len();
        let from = if slot_ix == start_slot { start_at.min(orig_len) } else { 0 };
        let to = match end_slot {
            Some((es, ea)) if slot_ix == es => ea.min(orig_len).max(from),
            _ => orig_len,
        };
        if from >= to {
            continue;
        }
        let whole = from == 0 && to == orig_len;
        let (h, t) = if matches!(slot.kind, HtmlSlotKind::Code | HtmlSlotKind::Math) {
            let slice = &slot.flat.text[from..to];
            (escape_html(slice), slice.to_string())
        } else {
            let mut f = crate::edit::Flat::clone(&slot.flat);
            f.delete(to, orig_len);
            f.delete(0, from);
            let mut inlines = f.to_inlines();
            inline_ref_links(&mut inlines, doc.ref_defs_arc());
            let mut h = String::new();
            let mut t = String::new();
            render_inlines_rendered(&inlines, &mut h, &mut t);
            (h, t)
        };
        if !(h.is_empty() && t.is_empty()) {
            emitted.push((slot.kind, h, t, whole));
        }
    }
    if emitted.is_empty() {
        return (String::new(), String::new());
    }
    if emitted.len() == 1 {
        let (kind, h, t, whole) = emitted.into_iter().next().unwrap();
        let html = if matches!(kind, HtmlSlotKind::Code | HtmlSlotKind::Math) {
            if whole || t.contains('\n') {
                format!("<pre><code>{h}</code></pre>")
            } else {
                format!("<code>{h}</code>")
            }
        } else {
            h
        };
        return (t, html);
    }

    let mut plain = String::new();
    let mut prev_kind: Option<HtmlSlotKind> = None;
    for (kind, _, t, _) in &emitted {
        if !t.is_empty() {
            if !plain.is_empty() {
                let same_table_row = matches!(
                    (prev_kind, *kind),
                    (Some(HtmlSlotKind::TableCell { row: r0, .. }), HtmlSlotKind::TableCell { row: r1, .. }) if r0 == r1
                );
                plain.push(if same_table_row { '\t' } else { '\n' });
            }
            plain.push_str(t);
            prev_kind = Some(*kind);
        }
    }

    let mut html = String::new();
    let mut i = 0;
    while i < emitted.len() {
        if matches!(emitted[i].0, HtmlSlotKind::TableCell { .. }) {
            html.push_str("<table><tbody>");
            while i < emitted.len() {
                let HtmlSlotKind::TableCell { row: cur_row, .. } = emitted[i].0 else {
                    break;
                };
                html.push_str("<tr>");
                while i < emitted.len() {
                    let HtmlSlotKind::TableCell { row, header, .. } = emitted[i].0 else {
                        break;
                    };
                    if row != cur_row {
                        break;
                    }
                    let tag = if header { "th" } else { "td" };
                    html.push_str(&format!("<{tag}>{}</{tag}>", emitted[i].1));
                    i += 1;
                }
                html.push_str("</tr>");
            }
            html.push_str("</tbody></table>");
            continue;
        }
        let (kind, ref h, _, _) = emitted[i];
        match kind {
            HtmlSlotKind::Summary => html.push_str(&format!("<summary>{h}</summary>")),
            HtmlSlotKind::Heading(lvl) => {
                let lvl = lvl.clamp(1, 6);
                html.push_str(&format!("<h{lvl}>{h}</h{lvl}>"));
            }
            HtmlSlotKind::Flow { align } => match align {
                Align::None => html.push_str(&format!("<p>{h}</p>")),
                _ => html.push_str(&format!("<div{}><p>{h}</p></div>", align_style_attr(align))),
            },
            HtmlSlotKind::ListItem => html.push_str(&format!("<li>{h}</li>")),
            HtmlSlotKind::Quote => html.push_str(&format!("<blockquote><p>{h}</p></blockquote>")),
            HtmlSlotKind::Code | HtmlSlotKind::Math => html.push_str(&format!("<pre><code>{h}</code></pre>")),
            HtmlSlotKind::TableCell { .. } => {}
        }
        i += 1;
    }
    (plain, html)
}

fn collect_fm_card_slices(
    doc: &Document,
    fm_block: usize,
    start_slot: usize,
    start_at: usize,
    end_slot: Option<(usize, usize)>,
    fm_unfolded: bool,
    fm_more: bool,
) -> (String, String) {
    let slots = doc.frontmatter_card_slots(fm_block, fm_unfolded, fm_more);
    let mut plain = String::new();
    let mut html = String::new();
    let single_title_partial = end_slot.is_some_and(|(es, _)| start_slot == crate::edit::FM_TITLE_SLOT && es == crate::edit::FM_TITLE_SLOT)
        && slots
            .iter()
            .find(|s| s.slot == start_slot)
            .is_some_and(|s| start_at > 0 || end_slot.is_some_and(|(_, ea)| ea < s.text.len()));
    for s in slots {
        if s.slot < start_slot || end_slot.is_some_and(|(es, _)| s.slot > es) {
            continue;
        }
        let from = if s.slot == start_slot { start_at.min(s.text.len()) } else { 0 };
        let to = match end_slot {
            Some((es, ea)) if s.slot == es => ea.min(s.text.len()).max(from),
            _ => s.text.len(),
        };
        let slice = &s.text[from..to];
        if slice.is_empty() {
            continue;
        }
        if !plain.is_empty() {
            plain.push_str(if s.is_title || s.row_break { "\n" } else { " " });
        }
        plain.push_str(slice);
        if s.is_title && !single_title_partial {
            html.push_str(&format!(
                r#"<div class="fm-title" role="heading" aria-level="1">{}</div>"#,
                escape_html(slice)
            ));
        } else {
            if !html.is_empty() && s.row_break {
                html.push('\n');
            }
            html.push_str(&escape_html(slice));
        }
    }
    (plain, html)
}

/// The selection in `range` as Markdown: whole blocks inside as written,
/// partial first/last blocks as inline Markdown.
pub(crate) fn copy_markdown_range_impl(
    doc: &Document,
    range: &SelectionRange,
    fm_unfolded: bool,
    fm_more: bool,
) -> String {
    if range.is_empty() {
        return String::new();
    }
    let (a, b) = (&range.start, &range.end);
    let raw_a = doc.raw_html_slot(&a.path);
    let raw_b = doc.raw_html_slot(&b.path);
    if let (Some((ra, sa)), Some((rb, sb))) = (&raw_a, &raw_b)
        && ra == rb
    {
        return collect_raw_html_slices(doc, ra, *sa, a.at, Some((*sb, b.at))).0;
    }
    if let Some((fm_block, start_slot)) = doc.frontmatter_card_slot(&a.path) {
        if let Some((end_block, end_slot)) = doc.frontmatter_card_slot(&b.path)
            && end_block == fm_block
        {
            return collect_fm_card_slices(
                doc,
                fm_block,
                start_slot,
                a.at,
                Some((end_slot, b.at)),
                fm_unfolded,
                fm_more,
            )
            .0;
        }
        let (fm_plain, _) = collect_fm_card_slices(doc, fm_block, start_slot, a.at, None, fm_unfolded, fm_more);
        if b.path.block > fm_block {
            let fm_dummy = TextPath::top(fm_block);
            let mid = trim_between_raw_html(doc, range, Some(&fm_dummy), raw_b.as_ref().map(|(rb, _)| rb));
            let body_md = mid.map(|(d, _)| save_trimmed_markdown(doc, d)).unwrap_or_default();
            let end_plain = raw_b
                .as_ref()
                .map(|(rb, sb)| collect_raw_html_slices(doc, rb, 0, 0, Some((*sb, b.at))).0)
                .unwrap_or_default();
            let tail = join_non_empty(&body_md, &end_plain, "\n\n");
            return join_non_empty(&fm_plain, &tail, "\n\n");
        }
        return fm_plain;
    }
    if raw_a.is_some() || raw_b.is_some() {
        let start_plain = raw_a
            .as_ref()
            .map(|(ra, sa)| collect_raw_html_slices(doc, ra, *sa, a.at, None).0)
            .unwrap_or_default();
        let mid = trim_between_raw_html(doc, range, raw_a.as_ref().map(|(ra, _)| ra), raw_b.as_ref().map(|(rb, _)| rb));
        let mid_md = mid.map(|(d, _)| save_trimmed_markdown(doc, d)).unwrap_or_default();
        let end_plain = raw_b
            .as_ref()
            .map(|(rb, sb)| collect_raw_html_slices(doc, rb, 0, 0, Some((*sb, b.at))).0)
            .unwrap_or_default();
        let head = join_non_empty(&start_plain, &mid_md, "\n\n");
        return join_non_empty(&head, &end_plain, "\n\n");
    }
    if a.path == b.path {
        if range.start_before || range.end_after {
            return doc.copy_node(Some(&a.path));
        }
        let prefix = task_prefix_info(doc, &a.path, range.task).map(|(p, _, _)| p).unwrap_or_default();
        if doc.is_code(&a.path) || doc.is_frontmatter(&a.path) || doc.is_math_display(&a.path) {
            let Some(f) = doc.flat(&a.path) else {
                return prefix;
            };
            let from = a.at.min(f.text.len());
            let to = b.at.min(f.text.len()).max(from);
            return format!("{prefix}{}", &f.text[from..to]);
        }
        let Some(mut f) = doc.flat(&a.path) else {
            return prefix;
        };
        let to = b.at.min(f.text.len());
        let from = a.at.min(to);
        f.delete(to, f.text.len());
        f.delete(0, from);
        let mut inlines = f.to_inlines();
        inline_ref_links(&mut inlines, doc.ref_defs_arc());
        return format!("{prefix}{}", write_inline_fragment(&inlines));
    }

    // Over several blocks: the note cut down to the selection and saved,
    // so blocks wholly inside keep their bytes, and lists/quotes partly
    // inside keep their markers and structure.
    let (d, _) = trim_selection_doc(doc, range);
    save_trimmed_markdown(doc, d)
}

pub(crate) fn copy_read_all_markdown_impl(doc: &Document, fm_unfolded: bool, fm_more: bool) -> String {
    let Some(first) = doc.blocks.first() else {
        return String::new();
    };
    if !matches!(first.block, Block::Raw { kind: RawKind::FrontMatter, .. }) {
        return doc.copy_node(None);
    }
    let (fm_plain, _) =
        collect_fm_card_slices(doc, 0, crate::edit::FM_TITLE_SLOT, 0, None, fm_unfolded, fm_more);
    let mut d = doc.clone();
    d.blocks.drain(..1);
    let body_md = save_trimmed_markdown(doc, d);
    join_non_empty(&fm_plain, &body_md, "\n\n")
}

fn is_safe_href(href: &str) -> bool {
    let t = href.trim().to_ascii_lowercase();
    !(t.starts_with("javascript:") || t.starts_with("vbscript:") || t.starts_with("data:"))
}

fn wrap_marks_html(inner: &str, marks: Marks) -> String {
    let mut out = inner.to_string();
    if marks.strike {
        out = format!("<s>{out}</s>");
    }
    if marks.em {
        out = format!("<em>{out}</em>");
    }
    if marks.strong {
        out = format!("<strong>{out}</strong>");
    }
    out
}

fn parse_md_image(source: &str) -> Option<(String, String, Option<String>)> {
    let s = source.trim();
    let rest = s.strip_prefix("![")?;
    let close_alt = rest.find("](")?;
    let alt = rest[..close_alt].to_string();
    let inner = rest[close_alt + 2..].strip_suffix(')')?.trim();
    let (src_raw, title) = if let Some(after_lt) = inner.strip_prefix('<') {
        let gt = after_lt.find('>')?;
        let t = after_lt[gt + 1..].trim();
        let title = t
            .strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .or_else(|| t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
            .map(str::to_string);
        (&after_lt[..gt], title)
    } else if let Some((url_part, rest_part)) = inner.split_once(char::is_whitespace) {
        let t = rest_part.trim();
        let title = t
            .strip_prefix('"')
            .and_then(|x| x.strip_suffix('"'))
            .or_else(|| t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
            .map(str::to_string);
        (url_part, title)
    } else {
        (inner, None)
    };
    Some((alt, src_raw.to_string(), title))
}

fn render_img_html(src: &str, alt: &str, title: Option<&str>) -> String {
    let t_attr = title
        .filter(|t| !t.is_empty())
        .map(|t| format!(r#" title="{}""#, escape_html(t)))
        .unwrap_or_default();
    format!(r#"<img src="{}" alt="{}"{t_attr}>"#, escape_html(src), escape_html(alt))
}

const IMG_SRC: &str = "<img src=\"";
/// Between a changed address and the one the note has, which stays on the
/// picture for pasting back into Marklore.
const NOTE_SRC: &str = "\" data-marklore-src=\"";

/// Rendered HTML of a copy for other programs: the address of a picture that
/// `file_url` names a file for becomes that file's address, since theirs has
/// no note to be relative to.
pub fn with_picture_files(html: &str, file_url: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(IMG_SRC) {
        let start = at + IMG_SRC.len();
        let Some(len) = rest[start..].find('"') else { break };
        let written = &rest[start..start + len];
        out.push_str(&rest[..start]);
        if let Some(url) = file_url(&rawview::decode_entities(written)) {
            out.push_str(&escape_html(&url));
            out.push_str(NOTE_SRC);
        }
        out.push_str(written);
        rest = &rest[start + len..];
    }
    out.push_str(rest);
    out
}

/// Clipboard HTML with the pictures' addresses as the note they were copied
/// from has them (undoes [`with_picture_files`]).
pub fn with_note_picture_addresses(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(IMG_SRC) {
        let start = at + IMG_SRC.len();
        let Some(len) = rest[start..].find('"') else { break };
        out.push_str(&rest[..start]);
        let shown = &rest[start..start + len];
        rest = &rest[start + len..];
        match rest.strip_prefix(NOTE_SRC).and_then(|tail| Some((tail, tail.find('"')?))) {
            Some((tail, end)) => {
                out.push_str(&tail[..end]);
                rest = &tail[end..];
            }
            None => out.push_str(shown),
        }
    }
    out.push_str(rest);
    out
}

fn render_inlines_rendered(inlines: &[Inline], html: &mut String, text: &mut String) {
    for inline in inlines {
        match inline {
            Inline::Text { text: t, marks } => {
                html.push_str(&wrap_marks_html(&escape_html(t), *marks));
                text.push_str(t);
            }
            Inline::Code { text: t, marks } => {
                let code = format!("<code>{}</code>", escape_html(t));
                html.push_str(&wrap_marks_html(&code, *marks));
                text.push_str(t);
            }
            Inline::Math { tex, .. } => {
                html.push_str(&format!(
                    r#"<span class="formula"><span class="katex">{}</span></span>"#,
                    escape_html(tex)
                ));
                text.push_str(tex);
            }
            Inline::Link { dest, title, ref_label, children } => {
                let mut child_html = String::new();
                render_inlines_rendered(children, &mut child_html, text);
                let resolved = ref_label
                    .as_ref()
                    .and_then(|lr| crate::read::lookup_active_ref_def(lr.label()));
                let (dest, title) = match &resolved {
                    Some((d, t)) => (&**d, &**t),
                    None if ref_label.is_some() => ("", ""),
                    None => (dest.as_str(), title.as_str()),
                };
                if is_safe_href(dest) {
                    let t_attr = if title.is_empty() {
                        String::new()
                    } else {
                        format!(r#" title="{}""#, escape_html(title))
                    };
                    html.push_str(&format!(r#"<a href="{}"{t_attr}>{child_html}</a>"#, escape_html(dest)));
                } else {
                    html.push_str(&format!("<a>{child_html}</a>"));
                }
            }
            Inline::Html { mark, children } => {
                let mut child_html = String::new();
                render_inlines_rendered(children, &mut child_html, text);
                html.push_str(&mark.open);
                html.push_str(&child_html);
                html.push_str(&mark.close);
            }
            Inline::Raw { source } => {
                let trimmed = source.trim();
                if let Some(spec) = crate::images::parse_img_tag(trimmed) {
                    html.push_str(&render_img_html(&spec.src, &spec.alt, spec.title.as_deref()));
                    text.push_str(&spec.alt);
                } else if let Some((alt, src, title)) = parse_md_image(trimmed) {
                    html.push_str(&render_img_html(&src, &alt, title.as_deref()));
                    text.push_str(&alt);
                } else if let Some(spec) = crate::images::parse_inline_image(trimmed) {
                    html.push_str(&render_img_html(&spec.src, &spec.alt, spec.title.as_deref()));
                    text.push_str(&spec.alt);
                } else if trimmed.eq_ignore_ascii_case("<br>")
                    || trimmed.eq_ignore_ascii_case("<br/>")
                    || trimmed.eq_ignore_ascii_case("<br />")
                {
                    html.push_str("<br>");
                    text.push('\n');
                } else {
                    html.push_str(&escape_html(source));
                    text.push_str(source);
                }
            }
            Inline::SoftBreak => {
                html.push('\n');
                text.push(' ');
            }
            Inline::HardBreak => {
                html.push_str("<br>");
                text.push('\n');
            }
        }
    }
}

fn align_style_attr(align: Align) -> &'static str {
    match align {
        Align::Left => r#" style="text-align:left""#,
        Align::Center => r#" style="text-align:center""#,
        Align::Right => r#" style="text-align:right""#,
        Align::None => "",
    }
}

/// `row_header`: the body rows' first cells are row headers
/// (`<th scope="row">`).
fn render_table_rows_html_and_text<'a>(
    row_header: bool,
    header: Option<&[(&'a [Inline], Align)]>,
    body: &[Vec<(&'a [Inline], Align)>],
) -> RenderedCopy {
    let mut html = String::from("<table>");
    let mut lines = Vec::new();
    if let Some(hrow) = header {
        html.push_str("<thead><tr>");
        let mut cells_txt = Vec::with_capacity(hrow.len());
        for &(inlines, align) in hrow {
            let mut ch = String::new();
            let mut ct = String::new();
            render_inlines_rendered(inlines, &mut ch, &mut ct);
            html.push_str(&format!("<th{}>{ch}</th>", align_style_attr(align)));
            cells_txt.push(ct);
        }
        html.push_str("</tr></thead>");
        lines.push(cells_txt.join("\t"));
    }
    if !body.is_empty() {
        html.push_str("<tbody>");
        for row in body {
            html.push_str("<tr>");
            let mut cells_txt = Vec::with_capacity(row.len());
            for &(inlines, align) in row {
                let mut ch = String::new();
                let mut ct = String::new();
                render_inlines_rendered(inlines, &mut ch, &mut ct);
                if row_header && cells_txt.is_empty() {
                    html.push_str(&format!("<th scope=\"row\"{}>{ch}</th>", align_style_attr(align)));
                } else {
                    html.push_str(&format!("<td{}>{ch}</td>", align_style_attr(align)));
                }
                cells_txt.push(ct);
            }
            html.push_str("</tr>");
            lines.push(cells_txt.join("\t"));
        }
        html.push_str("</tbody>");
    }
    html.push_str("</table>");
    RenderedCopy {
        html,
        text: lines.join("\n"),
    }
}

fn render_table_rendered(source: &str, row_order: Option<&[usize]>) -> RenderedCopy {
    let Some(grid) = crate::cell::grid(source) else {
        return RenderedCopy {
            html: format!("<p>{}</p>", escape_html(source)),
            text: source.to_string(),
        };
    };
    let Some((h_cells, b_cells)) = grid.cells.split_first() else {
        return RenderedCopy {
            html: String::new(),
            text: String::new(),
        };
    };
    let h_meta = &grid.table.rows[0];
    let header: Vec<(&[Inline], Align)> = h_cells
        .iter()
        .enumerate()
        .map(|(c, inl)| (inl.as_slice(), h_meta.get(c).map_or(Align::None, |cell| cell.align)))
        .collect();
    let order: Vec<usize> = match row_order {
        Some(ord) if ord.len() == b_cells.len() => ord.to_vec(),
        _ => (0..b_cells.len()).collect(),
    };
    let body: Vec<Vec<(&[Inline], Align)>> = order
        .into_iter()
        .filter_map(|ri| {
            let row = b_cells.get(ri)?;
            let meta = grid.table.rows.get(ri + 1)?;
            Some(
                row.iter()
                    .enumerate()
                    .map(|(c, inl)| (inl.as_slice(), meta.get(c).map_or(Align::None, |cell| cell.align)))
                    .collect(),
            )
        })
        .collect();
    // A blank header row is left out, as in reading views and export.
    let header = (!grid.table.header_is_blank()).then_some(header);
    render_table_rows_html_and_text(crate::export::table_first_column_is_row_header(&grid.table), header.as_deref(), &body)
}

/// A fold's summary; none when it is empty, so that a browser shows its own word for it.
fn summary_html(inner: &str) -> String {
    if inner.is_empty() { String::new() } else { format!("<summary>{inner}</summary>") }
}

fn render_html_inlines_rendered(runs: &[HtmlInline], html: &mut String, text: &mut String) {
    for run in runs {
        match run {
            HtmlInline::Text { text: t, marks, sub, sup } => {
                let mut h = wrap_marks_html(&escape_html(t), *marks);
                if *sub {
                    h = format!("<sub>{h}</sub>");
                }
                if *sup {
                    h = format!("<sup>{h}</sup>");
                }
                html.push_str(&h);
                text.push_str(t);
            }
            HtmlInline::Break => {
                html.push_str("<br>");
                text.push('\n');
            }
            HtmlInline::Img { src, alt, title, .. } => {
                html.push_str(&render_img_html(src, alt, title.as_deref()));
                text.push_str(alt);
            }
        }
    }
}

fn render_html_blocks_rendered(blocks: &[HtmlBlock], html: &mut String, text_parts: &mut Vec<String>) {
    for b in blocks {
        match b {
            HtmlBlock::Flow(runs) => {
                let mut h = String::new();
                let mut t = String::new();
                render_html_inlines_rendered(runs, &mut h, &mut t);
                if !h.is_empty() {
                    html.push_str(&format!("<p>{h}</p>"));
                }
                if !t.is_empty() {
                    text_parts.push(t);
                }
            }
            HtmlBlock::Aligned { align, blocks: inner } => {
                let mut ih = String::new();
                let mut it = Vec::new();
                render_html_blocks_rendered(inner, &mut ih, &mut it);
                let attr = align_style_attr(*align);
                if !ih.is_empty() {
                    html.push_str(&format!("<div{attr}>{ih}</div>"));
                }
                text_parts.extend(it);
            }
            HtmlBlock::Details { open, summary, body, .. } => {
                let mut sh = String::new();
                let mut st = String::new();
                render_html_inlines_rendered(summary, &mut sh, &mut st);
                let mut bh = String::new();
                let mut bt = Vec::new();
                render_html_blocks_rendered(body, &mut bh, &mut bt);
                let open_attr = if *open { " open" } else { "" };
                html.push_str(&format!("<details{open_attr}>{}{bh}</details>", summary_html(&sh)));
                if !st.is_empty() {
                    text_parts.push(st);
                }
                text_parts.extend(bt);
            }
            HtmlBlock::Blocks(inner) => {
                for b in inner {
                    let rc = render_block_rendered(b, &TextPath::top(0), &|_| None);
                    html.push_str(&rc.html);
                    text_parts.extend((!rc.text.is_empty()).then_some(rc.text));
                }
            }
            HtmlBlock::CommentOnly => {}
        }
    }
}

fn render_code_block_rendered(source: &str) -> RenderedCopy {
    if let Some(cb) = crate::codeblock::parse(source) {
        let class = cb
            .lang()
            .map(|l| format!(r#" class="language-{}""#, escape_html(l)))
            .unwrap_or_default();
        RenderedCopy {
            html: format!("<pre><code{class}>{}</code></pre>", escape_html(&cb.text)),
            text: cb.text,
        }
    } else {
        RenderedCopy {
            html: format!("<pre><code>{}</code></pre>", escape_html(source)),
            text: source.to_string(),
        }
    }
}

fn render_block_rendered(
    block: &Block,
    orig_path: &TextPath,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    match block {
        Block::Paragraph(inl) => {
            let mut h = String::new();
            let mut t = String::new();
            render_inlines_rendered(inl, &mut h, &mut t);
            RenderedCopy {
                html: format!("<p>{h}</p>"),
                text: t,
            }
        }
        Block::Heading { level, content } => {
            let lvl = (*level).clamp(1, 6);
            let mut h = String::new();
            let mut t = String::new();
            render_inlines_rendered(content, &mut h, &mut t);
            RenderedCopy {
                html: format!("<h{lvl}>{h}</h{lvl}>"),
                text: t,
            }
        }
        Block::List { start, tight, items, .. } => {
            let tag = if start.is_some() { "ol" } else { "ul" };
            let start_attr = start
                .filter(|&n| n != 1)
                .map(|n| format!(r#" start="{n}""#))
                .unwrap_or_default();
            let mut html = format!("<{tag}{start_attr}>");
            let mut item_texts = Vec::new();
            for (ix, item) in items.iter().enumerate() {
                let li_attr = if item.task.is_some() {
                    r#" class="task-list-item""#
                } else {
                    ""
                };
                html.push_str(&format!("<li{li_attr}>"));
                if *tight && item.blocks.len() == 1 {
                    if let Block::Paragraph(inl) = &item.blocks[0] {
                        let mut ih = String::new();
                        let mut it = String::new();
                        render_inlines_rendered(inl, &mut ih, &mut it);
                        html.push_str(&ih);
                        if !it.is_empty() {
                            item_texts.push(it);
                        }
                        html.push_str("</li>");
                        continue;
                    }
                }
                let mut sub_texts = Vec::new();
                for (cix, child) in item.blocks.iter().enumerate() {
                    let mut cp = orig_path.clone();
                    cp.steps.push(Step::List(ix, cix));
                    let rc = render_block_rendered(child, &cp, sorted_tables);
                    html.push_str(&rc.html);
                    if !rc.text.is_empty() {
                        sub_texts.push(rc.text);
                    }
                }
                if !sub_texts.is_empty() {
                    item_texts.push(sub_texts.join("\n"));
                }
                html.push_str("</li>");
            }
            html.push_str(&format!("</{tag}>"));
            RenderedCopy {
                html,
                text: item_texts.join("\n"),
            }
        }
        Block::Quote(children) => {
            let mut html = String::from("<blockquote>");
            let mut parts = Vec::new();
            for (cix, child) in children.iter().enumerate() {
                let mut cp = orig_path.clone();
                cp.steps.push(Step::Quote(cix));
                let rc = render_block_rendered(child, &cp, sorted_tables);
                html.push_str(&rc.html);
                if !rc.text.is_empty() {
                    parts.push(rc.text);
                }
            }
            html.push_str("</blockquote>");
            RenderedCopy {
                html,
                text: parts.join("\n\n"),
            }
        }
        Block::Details { fold, children } => {
            let open_attr = if fold.open { " open" } else { "" };
            let mut html = format!("<details{open_attr}>");
            let mut parts = Vec::new();
            for (cix, child) in children.iter().enumerate() {
                if cix == 0 {
                    if let Block::Paragraph(inl) = child {
                        let mut sh = String::new();
                        let mut st = String::new();
                        render_inlines_rendered(inl, &mut sh, &mut st);
                        html.push_str(&summary_html(&sh));
                        if !st.is_empty() {
                            parts.push(st);
                        }
                        continue;
                    }
                }
                let mut cp = orig_path.clone();
                cp.steps.push(Step::Details(cix));
                let rc = render_block_rendered(child, &cp, sorted_tables);
                html.push_str(&rc.html);
                if !rc.text.is_empty() {
                    parts.push(rc.text);
                }
            }
            html.push_str("</details>");
            RenderedCopy {
                html,
                text: parts.join("\n"),
            }
        }
        Block::Columns(cols) => {
            let mut html = String::from("<div class=\"columns\">");
            let mut parts = Vec::new();
            for (cix, col) in cols.iter().enumerate() {
                html.push_str("<div class=\"column\">");
                for (bix, child) in col.blocks.iter().enumerate() {
                    let mut cp = orig_path.clone();
                    cp.steps.push(Step::Column(cix, bix));
                    let rc = render_block_rendered(child, &cp, sorted_tables);
                    html.push_str(&rc.html);
                    if !rc.text.is_empty() {
                        parts.push(rc.text);
                    }
                }
                html.push_str("</div>");
            }
            html.push_str("</div>");
            RenderedCopy {
                html,
                text: parts.join("\n\n"),
            }
        }
        Block::MathDisplay { tex } => RenderedCopy {
            html: format!(
                r#"<div class="math-block"><span class="katex-display"><span class="katex">{}</span></span></div>"#,
                escape_html(tex)
            ),
            text: tex.clone(),
        },
        Block::Raw { source, kind, .. } => match kind {
            RawKind::Code => render_code_block_rendered(source),
            RawKind::Table => render_table_rendered(source, sorted_tables(orig_path).as_deref()),
            RawKind::Rule => RenderedCopy {
                html: "<hr>".to_string(),
                text: String::new(),
            },
            RawKind::FrontMatter => RenderedCopy {
                html: format!("<pre><code>{}</code></pre>", escape_html(source)),
                text: source.clone(),
            },
            RawKind::Html => match rawview::parse(RawKind::Html, source) {
                RawView::Html(blocks) => {
                    let mut html = String::new();
                    let mut parts = Vec::new();
                    render_html_blocks_rendered(&blocks, &mut html, &mut parts);
                    RenderedCopy {
                        html,
                        text: parts.join("\n"),
                    }
                }
                RawView::Table(tv) => {
                    let hdr = (!tv.header.is_empty()).then(|| {
                        tv.header
                            .iter()
                            .enumerate()
                            .map(|(c, inl)| (inl.as_slice(), tv.align.get(c).copied().unwrap_or(Align::None)))
                            .collect::<Vec<_>>()
                    });
                    let body: Vec<Vec<(&[Inline], Align)>> = tv
                        .rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .enumerate()
                                .map(|(c, inl)| (inl.as_slice(), tv.align.get(c).copied().unwrap_or(Align::None)))
                                .collect()
                        })
                        .collect();
                    render_table_rows_html_and_text(false, hdr.as_deref(), &body)
                }
                _ => RenderedCopy {
                    html: format!("<pre><code>{}</code></pre>", escape_html(source)),
                    text: source.clone(),
                },
            },
            RawKind::Quote => {
                let inner = match rawview::parse(RawKind::Quote, source) {
                    RawView::Quote(blocks) => blocks,
                    _ => Vec::new(),
                };
                let mut html = String::from("<blockquote>");
                let mut parts = Vec::new();
                for child in &inner {
                    let rc = render_block_rendered(child, orig_path, sorted_tables);
                    html.push_str(&rc.html);
                    if !rc.text.is_empty() {
                        parts.push(rc.text);
                    }
                }
                html.push_str("</blockquote>");
                RenderedCopy {
                    html,
                    text: parts.join("\n\n"),
                }
            }
            RawKind::IndexRun | RawKind::Other => RenderedCopy {
                html: format!("<pre><code>{}</code></pre>", escape_html(source)),
                text: source.clone(),
            },
        },
    }
}

fn render_blocks_rendered<'a>(
    blocks: impl Iterator<Item = (usize, &'a Block)>,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    let mut html = String::new();
    let mut texts = Vec::new();
    for (idx, block) in blocks {
        let rc = render_block_rendered(block, &TextPath::top(idx), sorted_tables);
        html.push_str(&rc.html);
        if !rc.text.is_empty() {
            texts.push(rc.text);
        }
    }
    RenderedCopy {
        html,
        text: texts.join("\n\n"),
    }
}

/// The block or whole note (`None`) rendered as HTML plus clean plain text (`Ctrl+Shift+C`).
pub(crate) fn copy_node_rendered_impl(
    doc: &Document,
    p: Option<&TextPath>,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || match p {
        Some(p) => {
            let path = TextPath { cell: None, ..p.clone() };
            doc.node(&path)
                .map(|b| render_block_rendered(b, &path, sorted_tables))
                .unwrap_or(RenderedCopy { html: String::new(), text: String::new() })
        }
        None => render_blocks_rendered(doc.blocks.iter().enumerate().map(|(i, e)| (i, &e.block)), sorted_tables),
    })
}

/// Whole note in Read view rendered as HTML plus clean plain text (`Ctrl+A` then `Ctrl+Shift+C`).
pub(crate) fn copy_read_all_rendered_impl(
    doc: &Document,
    fm_unfolded: bool,
    fm_more: bool,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    let Some(first) = doc.blocks.first() else {
        return RenderedCopy { html: String::new(), text: String::new() };
    };
    if !matches!(first.block, Block::Raw { kind: RawKind::FrontMatter, .. }) {
        return copy_node_rendered_impl(doc, None, sorted_tables);
    }
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        let (fm_plain, fm_html) =
            collect_fm_card_slices(doc, 0, crate::edit::FM_TITLE_SLOT, 0, None, fm_unfolded, fm_more);
        let body = render_blocks_rendered(
            doc.blocks.iter().enumerate().skip(1).map(|(i, e)| (i, &e.block)),
            sorted_tables,
        );
        RenderedCopy {
            html: format!("{fm_html}{}", body.html),
            text: join_non_empty(&fm_plain, &body.text, "\n\n"),
        }
    })
}

/// The selection in `range` rendered as HTML plus clean plain text (`Ctrl+Shift+C`).
pub(crate) fn copy_rendered_range_impl(
    doc: &Document,
    range: &SelectionRange,
    fm_unfolded: bool,
    fm_more: bool,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        copy_rendered_inner(doc, range, fm_unfolded, fm_more, sorted_tables)
    })
}

fn copy_rendered_inner(
    doc: &Document,
    range: &SelectionRange,
    fm_unfolded: bool,
    fm_more: bool,
    sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
) -> RenderedCopy {
    if range.is_empty() {
        return RenderedCopy { html: String::new(), text: String::new() };
    }
    let (a, b) = (&range.start, &range.end);
    let raw_a = doc.raw_html_slot(&a.path);
    let raw_b = doc.raw_html_slot(&b.path);
    if let (Some((ra, sa)), Some((rb, sb))) = (&raw_a, &raw_b)
        && ra == rb
    {
        let (text, html) = collect_raw_html_slices(doc, ra, *sa, a.at, Some((*sb, b.at)));
        return RenderedCopy { html, text };
    }
    if let Some((fm_block, start_slot)) = doc.frontmatter_card_slot(&a.path) {
        if let Some((end_block, end_slot)) = doc.frontmatter_card_slot(&b.path)
            && end_block == fm_block
        {
            let (text, html) = collect_fm_card_slices(
                doc,
                fm_block,
                start_slot,
                a.at,
                Some((end_slot, b.at)),
                fm_unfolded,
                fm_more,
            );
            return RenderedCopy { html, text };
        }
        let (fm_plain, fm_html) =
            collect_fm_card_slices(doc, fm_block, start_slot, a.at, None, fm_unfolded, fm_more);
        if b.path.block > fm_block {
            let fm_dummy = TextPath::top(fm_block);
            let body = trim_between_raw_html(doc, range, Some(&fm_dummy), raw_b.as_ref().map(|(rb, _)| rb))
                .map(|(d, first_orig)| {
                    render_blocks_rendered(
                        d.blocks
                            .iter()
                            .enumerate()
                            .map(|(idx, entry)| (entry.origin.unwrap_or(first_orig + idx), &entry.block)),
                        sorted_tables,
                    )
                })
                .unwrap_or(RenderedCopy { html: String::new(), text: String::new() });
            let (end_text, end_html) = raw_b
                .as_ref()
                .map(|(rb, sb)| collect_raw_html_slices(doc, rb, 0, 0, Some((*sb, b.at))))
                .unwrap_or_default();
            let tail_text = join_non_empty(&body.text, &end_text, "\n\n");
            return RenderedCopy {
                html: format!("{fm_html}{}{end_html}", body.html),
                text: join_non_empty(&fm_plain, &tail_text, "\n\n"),
            };
        }
        return RenderedCopy { html: fm_html, text: fm_plain };
    }
    if raw_a.is_some() || raw_b.is_some() {
        let (start_text, start_html) = raw_a
            .as_ref()
            .map(|(ra, sa)| collect_raw_html_slices(doc, ra, *sa, a.at, None))
            .unwrap_or_default();
        let body = trim_between_raw_html(doc, range, raw_a.as_ref().map(|(ra, _)| ra), raw_b.as_ref().map(|(rb, _)| rb))
            .map(|(d, first_orig)| {
                render_blocks_rendered(
                    d.blocks
                        .iter()
                        .enumerate()
                        .map(|(idx, entry)| (entry.origin.unwrap_or(first_orig + idx), &entry.block)),
                    sorted_tables,
                )
            })
            .unwrap_or(RenderedCopy { html: String::new(), text: String::new() });
        let (end_text, end_html) = raw_b
            .as_ref()
            .map(|(rb, sb)| collect_raw_html_slices(doc, rb, 0, 0, Some((*sb, b.at))))
            .unwrap_or_default();
        let head_text = join_non_empty(&start_text, &body.text, "\n\n");
        return RenderedCopy {
            html: format!("{start_html}{}{end_html}", body.html),
            text: join_non_empty(&head_text, &end_text, "\n\n"),
        };
    }
    if a.path == b.path {
        if range.start_before || range.end_after {
            return copy_node_rendered_impl(doc, Some(&a.path), sorted_tables);
        }
        let (task_html, task_text) = match task_prefix_info(doc, &a.path, range.task) {
            Some((md, done, gap)) => {
                let h = if range.task == TaskSel::Gap {
                    md.clone()
                } else {
                    let checked = if done { " checked" } else { "" };
                    let sp = if range.task == TaskSel::BoxAndGap && gap { " " } else { "" };
                    format!(r#"<input type="checkbox" class="task-list-item-checkbox"{checked}>{sp}"#)
                };
                (h, md)
            }
            None => (String::new(), String::new()),
        };
        let Some(mut f) = doc.flat(&a.path) else {
            return RenderedCopy {
                html: task_html,
                text: task_text,
            };
        };
        let orig_len = f.text.len();
        let to = b.at.min(orig_len);
        let from = a.at.min(to);
        if doc.is_code(&a.path) {
            let slice = &f.text[from..to];
            let lang_class = match doc.node(&a.path) {
                Some(Block::Raw { source, kind: RawKind::Code, .. }) => crate::codeblock::parse(source)
                    .and_then(|cb| cb.lang().map(|l| format!(r#" class="language-{}""#, escape_html(l))))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let html = if (from == 0 && to == orig_len) || slice.contains('\n') {
                format!("<pre><code{lang_class}>{}</code></pre>", escape_html(slice))
            } else {
                format!("<code>{}</code>", escape_html(slice))
            };
            return RenderedCopy {
                html,
                text: slice.to_string(),
            };
        }
        if doc.is_frontmatter(&a.path) {
            let slice = &f.text[from..to];
            return RenderedCopy {
                html: format!("<pre><code>{}</code></pre>", escape_html(slice)),
                text: slice.to_string(),
            };
        }
        if doc.is_math_display(&a.path) {
            let slice = &f.text[from..to];
            return RenderedCopy {
                html: format!(
                    r#"<div class="math-block"><span class="katex-display"><span class="katex">{}</span></span></div>"#,
                    escape_html(slice)
                ),
                text: slice.to_string(),
            };
        }
        f.delete(to, orig_len);
        f.delete(0, from);
        let inlines = f.to_inlines();
        let mut h = task_html;
        let mut t = task_text;
        render_inlines_rendered(&inlines, &mut h, &mut t);
        if a.path.cell.is_none() && from == 0 && to == orig_len && range.task == TaskSel::None {
            match doc.node(&a.path) {
                Some(Block::Heading { level, .. }) => {
                    let lvl = (*level).clamp(1, 6);
                    h = format!("<h{lvl}>{h}</h{lvl}>");
                }
                Some(Block::Paragraph(_)) => {
                    h = format!("<p>{h}</p>");
                }
                _ => {}
            }
        }
        return RenderedCopy { html: h, text: t };
    }

    let (d, first_orig) = trim_selection_doc(doc, range);
    render_blocks_rendered(
        d.blocks.iter().enumerate().map(|(idx, entry)| (entry.origin.unwrap_or(first_orig + idx), &entry.block)),
        sorted_tables,
    )
}

/// Selected rectangular table cells rendered as `<table>` HTML + tab-separated plain text.
pub(crate) fn copy_cells_rendered_impl(doc: &Document, rect: &crate::cell::CellRect) -> Option<RenderedCopy> {
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || copy_cells_rendered_inner(doc, rect))
}

fn copy_cells_rendered_inner(doc: &Document, rect: &crate::cell::CellRect) -> Option<RenderedCopy> {
    let source = match doc.node(&rect.table) {
        Some(Block::Raw { source, kind: RawKind::Table, .. }) => source.as_str(),
        _ => return None,
    };
    let table = doc.table_at(&rect.table)?;
    let cells = if let Some(t) = doc.cell_trees.get(source) {
        t.clone()
    } else {
        crate::cell::grid(source)?.cells.clone()
    };
    let rows_range: Vec<usize> = rect.rows().collect();
    let cols_range: Vec<usize> = rect.cols().collect();
    let first_is_header = rows_range.first() == Some(&0);
    let row_header = cols_range.first() == Some(&0) && crate::export::table_first_column_is_row_header(&table);
    let skip_blank_header = first_is_header && table.header_is_blank();
    let mut header_row = None;
    let mut body_rows = Vec::new();
    for (pos, r) in rows_range.into_iter().enumerate() {
        if pos == 0 && skip_blank_header {
            continue;
        }
        let mut row_cells = Vec::with_capacity(cols_range.len());
        for &c in &cols_range {
            let inl = cells.get(r)?.get(c)?.as_slice();
            let align = table.rows.get(r).and_then(|row| row.get(c)).map_or(Align::None, |cell| cell.align);
            row_cells.push((inl, align));
        }
        if pos == 0 && first_is_header {
            header_row = Some(row_cells);
        } else {
            body_rows.push(row_cells);
        }
    }
    Some(render_table_rows_html_and_text(row_header, header_row.as_deref(), &body_rows))
}

fn end_caret_in_block(block: &Block, path: &TextPath) -> Option<Caret> {
    match block {
        Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
            let f = Flat::from_inlines(inl);
            Some(Caret {
                path: path.clone(),
                at: f.text.len(),
            })
        }
        Block::List { items, .. } => {
            let item_ix = items.len().checked_sub(1)?;
            let child_ix = items[item_ix].blocks.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::List(item_ix, child_ix));
            end_caret_in_block(&items[item_ix].blocks[child_ix], &p)
        }
        Block::Details { children, .. } => {
            let child_ix = children.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::Details(child_ix));
            end_caret_in_block(&children[child_ix], &p)
        }
        Block::Columns(cols) => {
            let col_ix = cols.len().checked_sub(1)?;
            let child_ix = cols[col_ix].blocks.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::Column(col_ix, child_ix));
            end_caret_in_block(&cols[col_ix].blocks[child_ix], &p)
        }
        Block::Quote(children) => {
            let child_ix = children.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::Quote(child_ix));
            end_caret_in_block(&children[child_ix], &p)
        }
        Block::MathDisplay { tex } => Some(Caret {
            path: path.clone(),
            at: tex.len(),
        }),
        Block::Raw {
            source,
            kind: crate::model::RawKind::Code,
            ..
        } => crate::codeblock::parse(source).map(|cb| Caret {
            path: path.clone(),
            at: cb.text.len(),
        }),
        Block::Raw {
            source,
            kind: crate::model::RawKind::Table,
            ..
        } => crate::cell::grid(source).filter(|g| g.editable).and_then(|g| {
            let r = g.table.height().checked_sub(1)?;
            let c = g.table.width().checked_sub(1)?;
            let mut p = path.clone();
            p.cell = Some((r, c));
            let f = Flat::from_inlines(g.cells.get(r)?.get(c)?);
            Some(Caret {
                path: p,
                at: f.text.len(),
            })
        }),
        Block::Raw { .. } => None,
    }
}

fn append_tail_into_block(block: &mut Block, path: &TextPath, tail: &Flat) -> Option<Caret> {
    match block {
        Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
            let mut f = Flat::from_inlines(inl);
            let end = f.text.len();
            f.append(tail);
            *inl = f.to_inlines();
            Some(Caret {
                path: path.clone(),
                at: end,
            })
        }
        Block::List { items, .. } => {
            let item_ix = items.len().checked_sub(1)?;
            let child_ix = items[item_ix].blocks.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::List(item_ix, child_ix));
            append_tail_into_block(&mut items[item_ix].blocks[child_ix], &p, tail)
        }
        Block::Quote(children) => {
            let child_ix = children.len().checked_sub(1)?;
            let mut p = path.clone();
            p.steps.push(Step::Quote(child_ix));
            append_tail_into_block(&mut children[child_ix], &p, tail)
        }
        _ => None,
    }
}

fn paste_list_into_list(
    doc: &mut Document,
    caret: &Caret,
    mut head: Flat,
    tail: Flat,
    mut list_items: Vec<crate::model::ListItem>,
    mut extra_blocks: Vec<Block>,
) -> Caret {
    let p = &caret.path;
    let Some(&Step::List(item_ix, 0)) = p.steps.last() else {
        unreachable!("caller verified Step::List(_, 0)");
    };
    let parent_steps = &p.steps[..p.steps.len() - 1];

    let first_item = list_items.remove(0);
    let mut first_blocks = first_item.into_blocks_with_box().0.into_iter();
    let mut head_extra: Vec<Block> = Vec::new();
    if let Some(b0) = first_blocks.next() {
        match b0 {
            Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
                head.append(&Flat::from_inlines(&inl));
            }
            other => head_extra.push(other),
        }
    }
    head_extra.extend(first_blocks);

    let solo_single_item = list_items.is_empty() && extra_blocks.is_empty() && head_extra.is_empty();
    if solo_single_item {
        let end = head.text.len();
        head.append(&tail);
        doc.set_flat(p, &head);
        return Caret {
            path: p.clone(),
            at: end,
        };
    }

    if list_items.is_empty() && extra_blocks.is_empty() {
        // Only extra blocks within the same item.
        doc.set_flat(p, &head);
        let tail_empty = tail.text.is_empty();
        let mut c_out = None;
        if !tail_empty {
            let last_path = Document::sibling_after(p, head_extra.len());
            if let Some(last) = head_extra.last_mut() {
                c_out = append_tail_into_block(last, &last_path, &tail);
            }
            if c_out.is_none() {
                head_extra.push(Block::Paragraph(tail.to_inlines()));
                c_out = Some(Caret {
                    path: Document::sibling_after(p, head_extra.len()),
                    at: 0,
                });
            }
        }
        let n = head_extra.len();
        doc.insert_after_block(p, head_extra);
        return c_out.unwrap_or_else(|| {
            let last_path = Document::sibling_after(p, n);
            doc.node(&last_path)
                .and_then(|b| end_caret_in_block(b, &last_path))
                .unwrap_or_else(|| caret.clone())
        });
    }

    doc.set_flat(p, &head);
    if !head_extra.is_empty() {
        doc.insert_after_block(p, head_extra);
    }

    let list_path = TextPath {
        block: p.block,
        steps: parent_steps.to_vec(),
        cell: None,
    };

    let tail_empty = tail.text.is_empty();
    if extra_blocks.is_empty() {
        let mut c_out = None;
        let spliced_count = list_items.len();
        if !tail_empty {
            if let Some(last_item) = list_items.last_mut() {
                let mut last_item_path = list_path.clone();
                last_item_path
                    .steps
                    .push(Step::List(item_ix + spliced_count, last_item.blocks.len() - 1));
                if let Some(last_b) = last_item.blocks.last_mut() {
                    c_out = append_tail_into_block(last_b, &last_item_path, &tail);
                }
                if c_out.is_none() {
                    last_item.blocks.push(Block::Paragraph(tail.to_inlines()));
                    let mut np = list_path.clone();
                    np.steps
                        .push(Step::List(item_ix + spliced_count, last_item.blocks.len() - 1));
                    c_out = Some(Caret { path: np, at: 0 });
                }
            }
        }
        if let Some(Block::List { items, .. }) =
            block_at_mut(&mut doc.blocks[p.block].block, parent_steps)
        {
            let at = item_ix + 1;
            items.splice(at..at, list_items);
        }
        if let Some(c) = c_out {
            return c;
        }
        let mut last_item_path = list_path;
        let last_ix = item_ix + spliced_count;
        if let Some(Block::List { items, .. }) = doc.node(&TextPath {
            block: p.block,
            steps: parent_steps.to_vec(),
            cell: None,
        }) {
            if let Some(it) = items.get(last_ix) {
                let cix = it.blocks.len().saturating_sub(1);
                last_item_path.steps.push(Step::List(last_ix, cix));
                if let Some(c) = end_caret_in_block(&it.blocks[cix], &last_item_path) {
                    return c;
                }
            }
        }
        return caret.clone();
    }

    // `extra_blocks` follow the list: split remaining items after `item_ix`?
    // Insert spliced items into current list, and `extra_blocks` right after the list.
    if let Some(Block::List { items, .. }) =
        block_at_mut(&mut doc.blocks[p.block].block, parent_steps)
    {
        let at = item_ix + 1;
        items.splice(at..at, list_items);
    }
    let mut c_out = None;
    if !tail_empty {
        let last_path = Document::sibling_after(&list_path, extra_blocks.len());
        if let Some(last_b) = extra_blocks.last_mut() {
            c_out = append_tail_into_block(last_b, &last_path, &tail);
        }
        if c_out.is_none() {
            extra_blocks.push(Block::Paragraph(tail.to_inlines()));
            c_out = Some(Caret {
                path: Document::sibling_after(&list_path, extra_blocks.len()),
                at: 0,
            });
        }
    }
    let n = extra_blocks.len();
    doc.insert_after_block(&list_path, extra_blocks);
    c_out.unwrap_or_else(|| {
        let last_path = Document::sibling_after(&list_path, n);
        doc.node(&last_path)
            .and_then(|b| end_caret_in_block(b, &last_path))
            .unwrap_or_else(|| caret.clone())
    })
}

impl Document {
    /// Checks the Markdown paste on a trial document. `before` is the note
    /// before preparing a selection replacement or materializing a gap.
    pub fn table_paste_round_trips(self, before: &Self, caret: &Caret, text: &str) -> bool {
        self.prepare_table_paste(before, caret, text).is_some()
    }

    /// Returns the exact trial and caret that passed the reopen check.
    pub fn prepare_table_paste(mut self, before: &Self, caret: &Caret, text: &str) -> Option<(Self, Caret)> {
        let end = try_paste(&mut self, caret, text, true, Some(before))?;
        Some((self, end))
    }

    /// Prepares a mixed Markdown paste on a trial, which the caller can use
    /// directly after it passes the table edit's reopen check.
    pub fn prepare_table_cell_paste(mut self, before: &Self, caret: &Caret, text: &str) -> Option<(Self, Caret)> {
        let (row, col) = caret.path.cell?;
        let upper = TextPath { cell: None, ..caret.path.clone() };
        let Block::Raw { source, kind: RawKind::Table, .. } = self.node(&upper)? else { return None };
        let original = source.clone();
        let width = crate::table::Table::parse(&original)?.width();
        let mut lines = original.lines();
        let header = lines.next()?;
        lines.next()?; // The delimiter is not a row.
        let mut rows = std::iter::once(header).chain(lines).skip(row);
        let split = rows.next()?;
        let overflows = |line: &str| crate::table::row_cell_byte_spans(line).len() > width;
        // The split row and any row promoted to a header must fit the live grid.
        // Extra cells are absent from the tree the reopen check compares.
        if overflows(split) || (col + 1 == width && rows.next().is_some_and(overflows)) {
            return None;
        }
        let orig_links = cell_empty_label_links(split, col, self.ref_defs());
        let end = self.paste_into_cell_with(caret, text, true).0;
        if end.path.cell.is_some() {
            return None;
        }
        let lower = Self::sibling_after(&end.path, 1);
        let mut carried = self.clone();
        let carried = carried.carry_split_table_source(&upper, &lower, (row, col), width, &original)
            .map(|()| carried);
        if let Some(carried) = carried && carried.table_insert_round_trips(before) {
            if !orig_links.is_empty() && !carried.split_cell_keeps_links(&upper, (row, col), &orig_links) {
                return None;
            }
            return Some((carried, end));
        }
        if !orig_links.is_empty() && !self.split_cell_keeps_links(&upper, (row, col), &orig_links) {
            return None;
        }
        self.table_insert_round_trips(before).then_some((self, end))
    }

    fn split_cell_keeps_links(&self, upper: &TextPath, (row, col): (usize, usize), orig_links: &[String]) -> bool {
        let Some(Block::Raw { source, kind: RawKind::Table, .. }) = self.node(upper) else { return false };
        let mut lines = source.lines();
        let Some(header) = lines.next() else { return false };
        let _ = lines.next();
        let Some(target_row) = std::iter::once(header).chain(lines).nth(row) else { return false };
        let kept = cell_empty_label_links(target_row, col, self.ref_defs());
        keeps_all_links(orig_links, &kept)
    }

    fn carry_split_table_source(
        &mut self, upper: &TextPath, lower: &TextPath, (row, col): (usize, usize), width: usize,
        original: &str,
    ) -> Option<()> {
        let mut lines = original.split_inclusive('\n');
        let header = lines.next()?;
        let delimiter = lines.next()?;
        let mut rows = vec![header];
        // The list writer supplies the continuation indent. Keep any
        // additional indentation that belongs to an individual table row.
        let indent = if upper.steps.iter().any(|s| matches!(s, Step::List(..))) {
            &delimiter[..delimiter.len() - delimiter.trim_start_matches([' ', '\t']).len()]
        } else {
            ""
        };
        for line in lines {
            rows.push(line.strip_prefix(indent)?);
        }
        let split_row = rows.get(row)?;
        let spans = crate::table::row_cell_byte_spans(split_row);

        let carry_cells = |line: &str, original: &str, spans: &[Range<usize>], cols: Range<usize>| {
            let target = crate::table::row_cell_byte_spans(line);
            let mut written = line.to_owned();
            for col in cols.rev() {
                if let Some(span) = spans.get(col) {
                    written.replace_range(target.get(col)?.clone(), &original[span.clone()]);
                }
            }
            Some(written)
        };
        let eol = if split_row.ends_with("\r\n") || (!split_row.ends_with('\n') && header.ends_with("\r\n")) {
            "\r\n"
        } else {
            "\n"
        };

        let top = {
            let Block::Raw { source, kind: RawKind::Table, .. } = self.node(upper)? else { return None };
            let mut lines = source.split_inclusive('\n');
            let head = crate::match_crlf(eol, lines.next()?);
            let rule_raw = lines.next()?;
            let rule = crate::match_crlf(eol, rule_raw.strip_prefix(indent).unwrap_or(rule_raw));
            let carry_active_cell = |line: &str| -> Option<String> {
                let Some(orig_span) = spans.get(col) else { return Some(line.to_owned()) };
                let orig_raw = &split_row[orig_span.clone()];
                let orig_trimmed = orig_raw.trim();
                if orig_trimmed.is_empty() {
                    return Some(line.to_owned());
                }
                let target = crate::table::row_cell_byte_spans(line);
                let target_span = target.get(col)?;
                let target_raw = &line[target_span.clone()];
                let cur_cell = target_raw.trim();
                let refs = self.ref_defs_arc();
                let upper_inlines = crate::read::with_ref_defs_arc(refs, || {
                    crate::cell::grid(source)?.cells.get(row)?.get(col).cloned()
                })?;
                if self
                    .cell_trees
                    .get(source)
                    .and_then(|rows| rows.get(row)?.get(col))
                    .is_some_and(|live| live != &upper_inlines)
                {
                    return Some(line.to_owned());
                }
                let orig_inlines = crate::read::with_ref_defs_arc(refs, || crate::cell::cell_inlines(orig_trimmed));
                let carried = [false, true].into_iter().find_map(|escape| {
                    let before = crate::write::write_cell(&orig_inlines, escape);
                    let after = crate::write::write_cell(&upper_inlines, escape);
                    crate::merge::splices(orig_trimmed, &before, &after)
                        .into_iter()
                        .find(|cand| {
                            crate::table::row_cell_byte_spans(&format!("| {cand} |")).len() == 1
                                && crate::read::with_ref_defs_arc(refs, || {
                                    crate::cell::cell_inlines(cand) == upper_inlines
                                })
                        })
                });
                let Some(carried) = carried else { return Some(line.to_owned()) };
                if carried == cur_cell {
                    return Some(line.to_owned());
                }
                let mut written = line.to_owned();
                if cur_cell.is_empty() {
                    let lead = &orig_raw[..orig_raw.len() - orig_raw.trim_start().len()];
                    let trail = &orig_raw[orig_raw.trim_end().len()..];
                    written.replace_range(target_span.clone(), &format!("{lead}{carried}{trail}"));
                } else {
                    let lead = target_raw.len() - target_raw.trim_start().len();
                    let trail = target_raw.len() - target_raw.trim_end().len();
                    written.replace_range((target_span.start + lead)..(target_span.end - trail), &carried);
                }
                Some(written)
            };
            if row == 0 {
                let mut top = carry_cells(&head, split_row, &spans, 0..col)?;
                top = carry_active_cell(&top)?;
                top.push_str(&rule);
                top
            } else {
                let mut top = rows[0].to_owned();
                top.push_str(&rule);
                if !top.ends_with('\n') {
                    top.push_str(eol);
                }
                for line in &rows[1..row] {
                    top.push_str(line);
                }
                let split_raw = lines.nth(row - 1)?;
                let split_line = crate::match_crlf(eol, split_raw.strip_prefix(indent).unwrap_or(split_raw));
                let mut split_carried = carry_cells(&split_line, split_row, &spans, 0..col)?;
                split_carried = carry_active_cell(&split_carried)?;
                top.push_str(&split_carried);
                top
            }
        };
        self.set_split_table_source(upper, top)?;

        let after = &rows[row + 1..];
        if col + 1 < width || !after.is_empty() {
            let bottom = {
                let Block::Raw { source, kind: RawKind::Table, .. } = self.node(lower)? else { return None };
                let mut lines = source.split_inclusive('\n');
                let header = crate::match_crlf(eol, lines.next()?);
                let rule = crate::match_crlf(eol, lines.next()?);
                let (mut bottom, body) = if col + 1 < width {
                    (carry_cells(&header, split_row, &spans, col + 1..width)?, after)
                } else {
                    let (promoted, body) = after.split_first()?;
                    let cells = crate::table::row_cell_byte_spans(promoted);
                    let promoted = if cells.len() == width {
                        promoted.to_string()
                    } else {
                        // The generated header already has empty cells for the
                        // missing columns. Carry the original cells into it.
                        carry_cells(&header, promoted, &cells, 0..cells.len())?
                    };
                    (promoted, body)
                };
                if !bottom.ends_with('\n') {
                    bottom.push_str(eol);
                }
                bottom.push_str(&rule);
                if !body.is_empty() && !bottom.ends_with('\n') {
                    bottom.push_str(eol);
                }
                for line in body {
                    bottom.push_str(line);
                }
                bottom
            };
            self.set_split_table_source(lower, bottom)?;
        }
        Some(())
    }

    fn set_split_table_source(&mut self, path: &TextPath, written: String) -> Option<()> {
        let Block::Raw { source, kind: RawKind::Table, .. } = self.node(path)? else { return None };
        let original = source.clone();
        let (generated, carried) = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || {
            Some((crate::cell::grid(&original)?, crate::cell::grid(&written)?))
        })?;
        let mut table = self.table_at(path)?;
        if (carried.table.height(), carried.table.width()) != (table.height(), table.width())
            || generated.editable != carried.editable
            || generated.table.padded != carried.table.padded
            || !generated.table.rows.iter().flatten().map(|cell| (cell.align, cell.header))
                .eq(carried.table.rows.iter().flatten().map(|cell| (cell.align, cell.header)))
        {
            return None;
        }
        for (cells, parsed) in table.rows.iter_mut().zip(&carried.table.rows) {
            for (cell, parsed) in cells.iter_mut().zip(parsed) {
                cell.text.clone_from(&parsed.text);
            }
        }
        let cells = self.cell_trees.get(&original).unwrap_or(&generated.cells);
        let cells = (cells != &carried.cells).then(|| cells.clone());
        let Block::Raw { source, .. } = self.node_mut(path)? else { return None };
        *source = written.clone();
        if let Some(cells) = cells {
            self.cell_trees.insert(written.clone(), cells);
        } else {
            self.cell_trees.remove(&written);
        }
        self.tables.insert(written, table);
        self.table_writes += 1;
        Some(())
    }

    fn carry_merged_paragraph_suffix(&mut self, before: &Self, from: &TextPath, to: &TextPath, tail: &Block) -> bool {
        let Some(old @ Block::Paragraph(_)) = before.node(from) else { return true };
        let (before_saved, before_ranges) = before.save_with_ranges();
        let source = &before_saved[before_ranges[from.block].clone()];
        if !from.steps.is_empty() {
            return from.block == to.block;
        }
        let Some(merged) = self.blocks.get(to.block).map(|e| &e.block) else { return false };
        let Some(slice) = crate::read::with_ref_defs_arc(before.ref_defs_arc(), || {
            crate::merge::paragraph_merged_suffix(source, old, tail, merged)
        }) else { return false };
        if let Some(slot) = self.matching_slot(to.block) {
            return slot.text.as_deref() == Some(slice.as_str());
        }
        if slice == crate::write::write_block(merged) && !source.contains("\r\n") {
            return true;
        }
        if let Some(origin) = before.blocks[from.block].origin
            && let Some(slot) = before.slots().get(origin)
            && let Some(text) = slot.text.as_deref()
            && crate::read::with_ref_defs_arc(before.ref_defs_arc(), || {
                crate::merge::merge(text, &slot.node, merged)
            }) == slice
        {
            self.blocks[to.block].origin = Some(origin);
            return true;
        }
        slice == crate::write::write_block(merged)
    }

    fn keeps_empty_links(&self, from_block: usize, to_block: usize, orig_links: &[String]) -> bool {
        let (saved, ranges) = self.save_with_ranges();
        let (Some(start), Some(stop)) = (ranges.get(from_block), ranges.get(to_block)) else { return false };
        if start.start > stop.end {
            return false;
        }
        let after = crate::merge::empty_label_links(&saved[start.start..stop.end], self.ref_defs());
        keeps_all_links(orig_links, &after)
    }
}

fn keeps_all_links(expected: &[String], actual: &[String]) -> bool {
    let mut iter = actual.iter();
    expected.iter().all(|want| iter.any(|got| got == want))
}

fn cell_empty_label_links(row_line: &str, col: usize, defs: &RefDefs) -> Vec<String> {
    let spans = crate::table::row_cell_byte_spans(row_line);
    let Some(span) = spans.get(col) else { return Vec::new() };
    let trimmed = row_line[span.clone()].trim();
    if trimmed.is_empty() || !trimmed.contains('[') {
        return Vec::new();
    }
    crate::merge::empty_label_links(&format!("x {}", crate::cell::unescape_pipes(trimmed)), defs)
}

/// Pastes text at the caret, read as Markdown as the Electron editor
/// does (`clipboardTextParser`); with `markdown` off (typing Markdown
/// turned off), each line as a paragraph of plain text, as ProseMirror
/// reads plain text.
pub(crate) fn paste_impl(doc: &mut Document, caret: &Caret, text: &str, markdown: bool) -> Caret {
    try_paste(doc, caret, text, markdown, None).unwrap_or_else(|| caret.clone())
}

fn is_mixed_table_paste(text: &str) -> bool {
    text.contains('|') && Document::pasted_cells(text).is_none()
        && parse_blocks(text).iter().any(crate::merge::contains_table)
}

fn try_paste(
    doc: &mut Document, caret: &Caret, text: &str, markdown: bool, before: Option<&Document>,
) -> Option<Caret> {
    let finish = |doc: &Document, end| {
        before.is_none_or(|before| doc.table_insert_round_trips(before)).then_some(end)
    };
    if caret.path.cell.is_some() {
        if markdown && is_mixed_table_paste(text) {
            let (trial, end) = doc.clone().prepare_table_cell_paste(before.unwrap_or(doc), caret, text)?;
            *doc = trial;
            return Some(end);
        }
        let end = doc.paste_in_cell(caret, text);
        return finish(doc, end);
    }
    if doc.is_code(&caret.path)
        || doc.is_frontmatter(&caret.path)
        || doc.is_math_display(&caret.path)
        || doc.is_local_raw_block(&caret.path)
    {
        let end = doc.replace_raw_range(&caret.path, caret.at, caret.at, text);
        return finish(doc, end);
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let Some(head) = doc.flat(&caret.path) else {
        return finish(doc, caret.clone());
    };
    let at = caret.at.min(head.text.len());
    let pasted_defs = Arc::new(if markdown { crate::refdefs::extract(&text) } else { Default::default() });
    let mut blocks = if markdown {
        crate::read::with_ref_defs_arc(&pasted_defs, || parse_blocks(&text))
    } else {
        let line = |l: &str| Block::Paragraph(vec![Inline::Text { text: l.to_string(), marks: Marks::default() }]);
        text.split('\n').filter(|l| !l.is_empty()).map(line).collect()
    };
    if !pasted_defs.is_empty() {
        for b in &mut blocks {
            inline_ref_links_in_block(b, &pasted_defs);
        }
    }
    if blocks.is_empty() {
        let ws: String = text.chars().filter(|&c| c != '\n').collect();
        if ws.is_empty() {
            return finish(doc, caret.clone());
        }
        let mut head = head;
        let tail = head.split_off(at);
        let end = head.text.len() + ws.len();
        head.insert(head.text.len(), &ws);
        head.append(&tail);
        doc.set_flat(&caret.path, &head);
        return finish(doc, Caret {
            path: caret.path.clone(),
            at: end,
        });
    }

    // Within a single paragraph: spaces around the pasted text are kept
    // (`/^([ \t]*)[\s\S]*?([ \t]*)$/`).
    if blocks.len() == 1 && markdown {
        if let Block::Paragraph(inl) = &mut blocks[0] {
            let lead_len = text.len() - text.trim_start_matches([' ', '\t']).len();
            let trail_start = text.trim_end_matches([' ', '\t']).len();
            let lead = &text[..lead_len];
            let trail = &text[trail_start..];
            if !lead.is_empty() {
                inl.insert(
                    0,
                    Inline::Text {
                        text: lead.to_string(),
                        marks: Marks::default(),
                    },
                );
            }
            if !trail.is_empty() {
                inl.push(Inline::Text {
                    text: trail.to_string(),
                    marks: Marks::default(),
                });
            }
            normalise_inlines(inl);
        }
    }

    let has_table = blocks.iter().any(crate::merge::contains_table);
    let split_para = matches!(doc.node(&caret.path), Some(Block::Paragraph(_)))
        && (at < head.text.len() || head.text.is_empty())
        && (blocks.len() > 1 || !matches!(blocks.first(), Some(Block::Paragraph(_))));
    let original = split_para.then(|| doc.clone());
    let tail_block = split_para.then(|| {
        let mut h = head;
        let t = h.split_off(at);
        Block::Paragraph(t.to_inlines())
    });
    let end = paste_blocks_impl(doc, caret, blocks);
    let Some(original) = original else { return finish(doc, end) };
    let orig_links = {
        let (orig_saved, orig_ranges) = original.save_with_ranges();
        crate::merge::empty_label_links(&orig_saved[orig_ranges[caret.path.block].clone()], original.ref_defs())
    };
    let replaced_origin = caret.path.steps.is_empty()
        && doc.blocks.get(caret.path.block).map(|e| e.origin) != original.blocks.get(caret.path.block).map(|e| e.origin);
    let carried = if let Some(tail_block) = &tail_block
        && (end.path != caret.path || replaced_origin)
    {
        let mut candidate = doc.clone();
        if candidate.carry_merged_paragraph_suffix(&original, &caret.path, &end.path, tail_block) {
            Some(candidate)
        } else if let Some(origin) = original.crlf_text_origin(&caret.path)
            && end.path.steps.is_empty()
            && matches!(doc.node(&end.path), Some(Block::Paragraph(_) | Block::Heading { .. }))
        {
            let mut candidate = doc.clone();
            candidate.blocks[end.path.block].origin = Some(origin);
            Some(candidate)
        } else {
            None
        }
    } else {
        None
    };
    if has_table {
        let target_before = before.unwrap_or(&original);
        if let Some(carried) = carried
            && (orig_links.is_empty() || carried.keeps_empty_links(caret.path.block, end.path.block, &orig_links))
            && carried.table_insert_round_trips(target_before)
        {
            *doc = carried;
            return Some(end);
        }
        if (orig_links.is_empty() || doc.keeps_empty_links(caret.path.block, end.path.block, &orig_links))
            && doc.table_insert_round_trips(target_before)
        {
            return Some(end);
        }
        *doc = original;
        return None;
    }
    if let Some(carried) = carried
        && (orig_links.is_empty() || carried.keeps_empty_links(caret.path.block, end.path.block, &orig_links))
    {
        *doc = carried;
        return finish(doc, end);
    }
    if !orig_links.is_empty() && !doc.keeps_empty_links(caret.path.block, end.path.block, &orig_links) {
        *doc = original;
        return None;
    }
    finish(doc, end)
}

pub(crate) fn paste_blocks_impl(doc: &mut Document, caret: &Caret, mut blocks: Vec<Block>) -> Caret {
    if blocks.is_empty() {
        return caret.clone();
    }
    let Some(mut head) = doc.flat(&caret.path) else {
        return caret.clone();
    };
    let at = caret.at.min(head.text.len());
    let tail = head.split_off(at);

    let head_empty = head.text.is_empty();
    let tail_empty = tail.text.is_empty();
    let in_paragraph = matches!(doc.node(&caret.path), Some(Block::Paragraph(_)));

    // Pasting a list inside an existing list item's first paragraph merges
    // items into the enclosing list (Electron `Slice.maxOpen`).
    if matches!(caret.path.steps.last(), Some(Step::List(_, 0)))
        && matches!(blocks.first(), Some(Block::List { items, .. }) if !items.is_empty())
    {
        let mut it = blocks.into_iter();
        let Some(Block::List { items, .. }) = it.next() else {
            unreachable!()
        };
        let extra: Vec<Block> = it.collect();
        return paste_list_into_list(doc, caret, head, tail, items, extra);
    }

    // At the start of a paragraph (or an empty paragraph): replace the
    // paragraph directly with the pasted blocks so no phantom blank line stays.
    if head_empty && in_paragraph && !matches!(blocks.first(), Some(Block::Paragraph(_))) {
        let mut c_out = None;
        if !tail_empty {
            let last_ix = blocks.len() - 1;
            let last_path = Document::sibling_after(&caret.path, last_ix);
            if let Some(last_b) = blocks.last_mut() {
                c_out = append_tail_into_block(last_b, &last_path, &tail);
            }
            if c_out.is_none() {
                blocks.push(Block::Paragraph(tail.to_inlines()));
                c_out = Some(Caret {
                    path: Document::sibling_after(&caret.path, blocks.len() - 1),
                    at: 0,
                });
            }
        } else if let Some(last_b) = blocks.last() {
            let last_path = Document::sibling_after(&caret.path, blocks.len() - 1);
            c_out = end_caret_in_block(last_b, &last_path);
            if c_out.is_none() {
                blocks.push(Block::empty_paragraph());
                c_out = Some(Caret {
                    path: Document::sibling_after(&caret.path, blocks.len() - 1),
                    at: 0,
                });
            }
        }
        doc.replace_block_with(&caret.path, blocks);
        return c_out.unwrap_or_else(|| caret.clone());
    }

    let mut iter = blocks.into_iter();
    let mut rest: Vec<Block> = Vec::new();
    let first = iter.next().unwrap();
    match first {
        Block::Paragraph(inl) => head.append(&Flat::from_inlines(&inl)),
        Block::Heading { content, .. } if !head_empty => head.append(&Flat::from_inlines(&content)),
        Block::List { mut items, start, marker, tight } if !head_empty => {
            let mut merged = false;
            if let Some(first_item) = items.first_mut() {
                if let Some(Block::Paragraph(inl)) = first_item.blocks.first() {
                    head.append(&Flat::from_inlines(inl));
                    first_item.blocks.remove(0);
                    merged = true;
                }
            }
            if merged {
                if let Some(first_item) = items.first_mut() {
                    if !first_item.blocks.is_empty() {
                        rest.append(&mut first_item.blocks);
                    }
                }
                if items.len() > 1 {
                    rest.push(Block::List {
                        start,
                        marker,
                        tight,
                        items: items.into_iter().skip(1).collect(),
                    });
                }
            } else {
                rest.push(Block::List {
                    start,
                    marker,
                    tight,
                    items,
                });
            }
        }
        other => rest.push(other),
    }
    rest.extend(iter);

    if rest.is_empty() {
        let end = head.text.len();
        head.append(&tail);
        doc.set_flat(&caret.path, &head);
        return Caret {
            path: caret.path.clone(),
            at: end,
        };
    }

    let mut c_out = None;
    if !tail_empty {
        // Merge `tail` into the last pasted text block / list / quote; after a
        // non-mergeable block (table, display formula, code), `tail` becomes a
        // paragraph of its own.
        let last_path = Document::sibling_after(&caret.path, rest.len());
        if let Some(last_b) = rest.last_mut() {
            if matches!(last_b, Block::Paragraph(_) | Block::Heading { .. } | Block::List { .. } | Block::Quote(_))
                || is_text(last_b)
            {
                c_out = append_tail_into_block(last_b, &last_path, &tail);
            }
        }
        if c_out.is_none() {
            rest.push(Block::Paragraph(tail.to_inlines()));
            c_out = Some(Caret {
                path: Document::sibling_after(&caret.path, rest.len()),
                at: 0,
            });
        }
    } else if let Some(last_b) = rest.last() {
        let last_path = Document::sibling_after(&caret.path, rest.len());
        c_out = end_caret_in_block(last_b, &last_path);
        if c_out.is_none() {
            rest.push(Block::empty_paragraph());
            c_out = Some(Caret {
                path: Document::sibling_after(&caret.path, rest.len()),
                at: 0,
            });
        }
    }

    doc.set_flat(&caret.path, &head);
    doc.insert_after_block(&caret.path, rest);
    c_out.unwrap_or_else(|| caret.clone())
}

/// Pastes an HTML clipboard flavour with plain-text fallback (Item 11).
pub(crate) fn paste_html_impl(
    doc: &mut Document,
    caret: &Caret,
    html: &str,
    plain: &str,
    markdown: bool,
) -> (Caret, Option<crate::cell::CellRect>) {
    if doc.is_code(&caret.path)
        || doc.is_frontmatter(&caret.path)
        || doc.is_math_display(&caret.path)
        || doc.is_local_raw_block(&caret.path)
    {
        return (doc.replace_raw_range(&caret.path, caret.at, caret.at, plain), None);
    }
    if let Some(blocks) = crate::rawview::parse_clipboard_html(html) {
        if caret.path.cell.is_some() {
            return doc.paste_blocks_into_cell(caret, blocks);
        }
        return (paste_blocks_impl(doc, caret, blocks), None);
    }
    if caret.path.cell.is_some() {
        return doc.paste_into_cell_with(caret, plain, markdown);
    }
    (paste_impl(doc, caret, plain, markdown), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caret_on(doc: &Document, needle: &str, after: bool) -> Caret {
        for p in doc.leaf_paths() {
            if let Some(f) = doc.flat(&p) {
                if let Some(i) = f.text.find(needle) {
                    return Caret {
                        path: p,
                        at: if after { i + needle.len() } else { i },
                    };
                }
            }
        }
        panic!("{needle} not found")
    }

    #[test]
    fn paste_link_url_detection_matches_electron() {
        assert!(is_paste_link_url("https://example.com/a?b=1"));
        assert!(is_paste_link_url("  http://localhost:3000  "));
        assert!(is_paste_link_url("mailto:a@b.com"));
        assert!(is_paste_link_url("#heading"));
        assert!(is_paste_link_url("./sub/note.md"));
        assert!(is_paste_link_url("../note.md"));
        assert!(is_paste_link_url("/root/path"));
        assert!(is_paste_link_url("my-note.md"));
        assert!(is_paste_link_url("note.md#sec"));
        assert!(!is_paste_link_url("hello world"));
        assert!(!is_paste_link_url("https://a.com b"));
        assert!(!is_paste_link_url("plain.txt"));
        assert!(!is_paste_link_url(""));
    }

    #[test]
    fn copy_single_block_avoids_spurious_escapes_and_keeps_needed_ones() {
        let doc = Document::open("plain a * b and foo_bar and \\*lit\\*\n");
        let (a, b) = (caret_on(&doc, "a * b", false), caret_on(&doc, "foo_bar", true));
        assert_eq!(doc.copy_markdown(&a, &b), "a * b and foo_bar");

        let (c, d) = (caret_on(&doc, "*lit*", false), caret_on(&doc, "*lit*", true));
        assert_eq!(doc.copy_markdown(&c, &d), "\\*lit\\*");
    }

    #[test]
    fn copy_across_heading_table_code_and_math_matches_electron() {
        let src = "## Title One\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```rs\nlet x = 1;\n```\n\n$$\nx^2\n$$\n\nAfter.\n";
        let doc = Document::open(src);

        // Partial heading start drops `## `, ends before `After.` cleanly.
        let a = caret_on(&doc, "One", false);
        let b = caret_on(&doc, "After.", false);
        assert_eq!(
            doc.copy_markdown(&a, &b),
            "One\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```rs\nlet x = 1;\n```\n\n$$\nx^2\n$$"
        );

        // Whole heading from start keeps `## `.
        let a2 = caret_on(&doc, "Title", false);
        assert_eq!(
            doc.copy_markdown(&a2, &b),
            "## Title One\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```rs\nlet x = 1;\n```\n\n$$\nx^2\n$$"
        );
    }

    #[test]
    fn copy_inside_code_and_table_cell() {
        let doc = Document::open("```rs\nfn a() {}\nfn b() {}\n```\n\n| col |\n| --- |\n| **hi** `x` |\n");
        let code_p = TextPath::top(0);
        assert_eq!(
            doc.copy_markdown(
                &Caret { path: code_p.clone(), at: 3 },
                &Caret { path: code_p, at: 14 },
            ),
            "a() {}\nfn b"
        );
        let cell_p = TextPath {
            block: 1,
            steps: Vec::new(),
            cell: Some((1, 0)),
        };
        let len = doc.flat(&cell_p).unwrap().text.len();
        assert_eq!(
            doc.copy_markdown(&Caret { path: cell_p.clone(), at: 0 }, &Caret { path: cell_p, at: len }),
            "**hi** `x`"
        );
    }

    #[test]
    fn paste_into_empty_note_replaces_empty_paragraph() {
        for (clip, expected) in [
            ("## Title", "## Title\n"),
            ("- a\n- b", "- a\n- b\n"),
            ("```js\nconst x = 1;\n```", "```js\nconst x = 1;\n```\n"),
            ("| A | B |\n| --- | --- |\n| 1 | 2 |", "| A | B |\n| --- | --- |\n| 1 | 2 |\n"),
            ("$$\nx^2\n$$", "$$\nx^2\n$$\n"),
            ("> q1\n>\n> q2", "> q1\n>\n> q2\n"),
            ("p1\n\np2", "p1\n\np2\n"),
        ] {
            let mut doc = Document::open("\n");
            doc.paste(&Caret { path: TextPath::top(0), at: 0 }, clip);
            assert_eq!(doc.save(), expected, "clip={clip:?}");
        }

        let blank = Document::open("");
        let caret = Caret { path: TextPath::top(0), at: 0 };
        assert!(blank.clone().table_paste_round_trips(&blank, &caret, "| A |\n| --- |"));
    }

    #[test]
    fn paste_spaces_and_mid_paragraph_blocks_match_electron() {
        let mut d_ws = Document::open("ab\n");
        let c = d_ws.paste(&caret_on(&d_ws, "b", false), "   ");
        assert_eq!(d_ws.save(), "a   b\n");
        assert_eq!(c.at, 4);

        let mut d_hd = Document::open("headtail\n");
        d_hd.paste(&caret_on(&d_hd, "tail", false), "## Title");
        assert_eq!(d_hd.save(), "headTitletail\n");

        let mut d_ls = Document::open("headtail\n");
        d_ls.paste(&caret_on(&d_ls, "tail", false), "- a\n- b");
        assert_eq!(d_ls.save(), "heada\n\n- btail\n");

        let mut d_pl = Document::open("headtail\n");
        d_pl.paste(&caret_on(&d_pl, "tail", false), "one\n\n- two");
        assert_eq!(d_pl.save(), "headone\n\n- twotail\n");

        let mut d_math = Document::open("headtail\n");
        d_math.paste(&caret_on(&d_math, "tail", false), "$$\nx^2\n$$");
        assert_eq!(d_math.save(), "head\n\n$$\nx^2\n$$\n\ntail\n");

        let mut d_start_list = Document::open("tail\n");
        d_start_list.paste(&caret_on(&d_start_list, "tail", false), "- a\n- b");
        assert_eq!(d_start_list.save(), "- a\n- btail\n");

        let mut d_ll = Document::open("- item1\n- item2\n");
        d_ll.paste(&caret_on(&d_ll, "1", true), "- a\n- b");
        assert_eq!(d_ll.save(), "- item1a\n- b\n- item2\n");
    }

    #[test]
    fn table_paste_round_trips_after_a_cross_block_cut() {
        let source = concat!(
            "# Clipboard Test\n\nAlpha **bold** `code` $x^2$ omega.\n\n",
            "## Second Heading\n\n- item one\n- item two\n\n> quote line one\n>\n> quote line two\n\n",
            "```rust\nfn main() {}\n```\n\n| ColA | ColB |\n| --- | --- |\n| c1 | c2 |\n\n$$\na + b\n$$\n\n",
            "SlotA.\n\nSlotB.\n\nSlotC.\n\nSlotD.\n\nSlotE.\n\nTail paragraph.\n",
        );
        let table = "| X | Y |\n| --- | --- |\n| 1 | 2 |";
        let mut doc = Document::open(source);
        let start = caret_on(&doc, "Heading", false);
        let end = caret_on(&doc, "quote line one", true);
        doc.delete_selection(&SelectionRange::between(&start, &end));
        let cut = doc.save();
        let reopened = Document::open(&cut);
        assert!(doc.blocks.len() != reopened.blocks.len() || doc.blocks.iter().zip(&reopened.blocks).any(|(a, b)| {
            !crate::merge::same_table_edit(&a.block, &b.block)
        }));

        let before_tail = caret_on(&doc, "SlotE.", true);
        assert!(!doc.clone().table_paste_round_trips(&doc, &before_tail, &format!("{table}\n\n~~~\ncode")));

        let caret = caret_on(&doc, "Tail paragraph.", true);
        assert!(doc.clone().table_paste_round_trips(&doc, &caret, table));
        doc.paste(&caret, table);
        let saved = doc.save();
        assert_eq!(saved, format!("{}\n\n{table}\n", cut.trim_end_matches('\n')));
        let reopened = Document::open(&saved);
        let tail = caret_on(&reopened, "Tail paragraph.", true);
        let placed = Document::sibling_after(&tail.path, 1);
        assert_eq!(reopened.table_at(&placed).unwrap().rows[1][0].text, "1");
    }

    #[test]
    fn table_paste_reopens_the_split_paragraph_suffix() {
        let table = "| New |\n| --- |";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        for markup in ["_right_", "*right*"] {
            let source = format!("left/{markup}\n");
            let mut doc = Document::open(&source);
            let suffix = TextPath::top(2);
            assert!(doc.clone().table_paste_round_trips(&doc, &caret, table));
            assert_eq!(doc.paste(&caret, table), Caret { path: suffix.clone(), at: 0 });
            let saved = doc.save();
            assert_eq!(saved, format!("left/\n\n{table}\n\n{markup}\n"));
            let reopened = Document::open(&saved);
            assert_eq!(reopened.blocks.len(), 3);
            assert_eq!(reopened.node(&suffix), doc.node(&suffix));
            let right = reopened.flat(&suffix).unwrap();
            assert_eq!(right.text, "right");
            assert!(right.marks_at(1).em);
        }
    }

    #[test]
    fn table_paste_preserves_crlf_inside_a_split_paragraph_suffix() {
        let mut doc = Document::open("left/right\r\ncontinuation\r\n");
        let table = "| New |\n| --- |";
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        assert!(doc.clone().table_paste_round_trips(&doc, &caret, table));
        assert_eq!(doc.paste(&caret, table), Caret { path: TextPath::top(2), at: 0 });
        let saved = doc.save();
        assert_eq!(saved, format!("left/\r\n\r\n{table}\r\n\r\nright\r\ncontinuation\r\n"));
        assert!(Document::open(&saved).table_at(&TextPath::top(1)).is_some());
    }

    #[test]
    fn mixed_table_paste_promotes_a_short_body_row() {
        let clip = "| New |\n| --- |\n\nNote";
        let caret = Caret { path: TextPath { cell: Some((0, 1)), ..TextPath::top(0) }, at: 1 };
        for row in ["| Next |", "|Next|"] {
            let mut doc = Document::open(&format!("| A | B |\n| --- | --- |\n{row}"));
            assert!(doc.clone().table_paste_round_trips(&doc, &caret, clip));
            assert_eq!(doc.paste(&caret, clip), Caret { path: TextPath::top(2), at: "Note".len() });

            let saved = doc.save();
            assert!(saved.ends_with(&format!("\n\n{row}   |\n| --- | --- |")), "{saved:?}");
            let reopened = Document::open(&saved);
            let lower = reopened.table_at(&TextPath::top(3)).unwrap();
            assert_eq!(lower.height(), 1);
            assert_eq!(lower.width(), 2);
            assert!(lower.rows[0].iter().all(|cell| cell.header));
            assert_eq!(lower.rows[0][0].text, "Next");
            assert_eq!(lower.rows[0][1].text, "");
        }
    }

    #[test]
    fn paste_inside_code_and_cell_stays_plain_or_inline() {
        let mut d_code = Document::open("```rs\nfn main() {}\n```\n");
        let p = TextPath::top(0);
        d_code.paste(&Caret { path: p, at: 11 }, "- **not md**");
        assert_eq!(d_code.save(), "```rs\nfn main() {- **not md**}\n```\n");

        let mut d_cell = Document::open("| a |\n| --- |\n| xy |\n");
        let cp = TextPath {
            block: 0,
            steps: Vec::new(),
            cell: Some((1, 0)),
        };
        d_cell.paste(&Caret { path: cp, at: 1 }, "**b**");
        assert_eq!(d_cell.save(), "| a |\n| --- |\n| x**b**y |\n");
    }

    #[test]
    fn paste_into_a_footnote_definition_stays_in_its_source() {
        // Review item 24.
        let mut doc = Document::open("Text[^n].\n\n[^n]: note\n");
        let p = TextPath::top(1);
        let end = doc.flat(&p).unwrap().text.len();
        doc.paste(&Caret { path: p, at: end }, " first\n\nsecond");
        assert_eq!(doc.blocks.len(), 2);
        assert!(doc.save().starts_with("Text[^n].\n\n[^n]: note first\n\nsecond"), "{}", doc.save());
    }

    #[test]
    fn paste_without_typing_markdown_keeps_the_text() {
        // Review item 11 (paste side).
        let mut doc = Document::open("a\n\nb\n");
        doc.paste_plain(&caret_on(&doc, "b", true), " **x**");
        assert_eq!(doc.flat(&TextPath::top(1)).unwrap().text, "b **x**");
        doc.paste_plain(&caret_on(&doc, "a", true), "1\n\n- 2");
        assert_eq!(doc.text_paths().len(), 3);
        assert_eq!(doc.flat(&TextPath::top(1)).unwrap().text, "- 2");
    }

    #[test]
    fn copy_rendered_paragraphs_emphasis_links_and_math() {
        let doc = Document::open(
            "# Heading *One*\n\nHello **bold** and *italic* and ~~del~~ and `code` with [link](https://example.com \"T\") and $x^2$.\n",
        );
        let no_sort = |_: &TextPath| None;

        // Partial paragraph selection returns inline HTML + clean text (without `$` markers).
        let a = caret_on(&doc, "bold", false);
        let b = caret_on(&doc, "link", true);
        let partial = doc.copy_rendered(&a, &b, &no_sort);
        assert_eq!(
            partial.html,
            r#"<strong>bold</strong> and <em>italic</em> and <s>del</s> and <code>code</code> with <a href="https://example.com" title="T">link</a>"#
        );
        assert_eq!(partial.text, "bold and italic and del and code with link");

        // Whole paragraph including math wraps in <p> and renders formula HTML + tex text.
        let p_path = TextPath::top(1);
        let p_len = doc.flat(&p_path).unwrap().text.len();
        let whole_p = doc.copy_rendered(
            &Caret { path: p_path.clone(), at: 0 },
            &Caret { path: p_path, at: p_len },
            &no_sort,
        );
        assert!(whole_p.html.starts_with("<p>Hello <strong>bold</strong>"));
        assert!(whole_p.html.contains(r#"<span class="formula"><span class="katex">x^2</span></span>"#));
        assert!(whole_p.html.ends_with(".</p>"));
        assert_eq!(whole_p.text, "Hello bold and italic and del and code with link and x^2.");

        // Whole heading + paragraph multi-block selection.
        let h_start = Caret { path: TextPath::top(0), at: 0 };
        let p_end = Caret { path: TextPath::top(1), at: p_len };
        let multi = doc.copy_rendered(&h_start, &p_end, &no_sort);
        assert!(multi.html.starts_with("<h1>Heading <em>One</em></h1><p>Hello "));
        assert!(multi.text.starts_with("Heading One\n\nHello bold"));
    }

    #[test]
    fn copy_rendered_lists_tasks_code_quote_and_display_math() {
        let src = "- one\n- [x] done\n\n3. third\n4. fourth\n\n> quoted **word**\n\n```rust\nlet a = 1 < 2;\n```\n\n$$\n\\frac{1}{2}\n$$\n\nAfter\n";
        let doc = Document::open(src);
        let no_sort = |_: &TextPath| None;

        let a = caret_on(&doc, "one", false);
        let b = caret_on(&doc, "After", true);
        let rc = doc.copy_rendered(&a, &b, &no_sort);
        assert!(rc.html.contains("<ul><li>one</li><li class=\"task-list-item\">done</li></ul>"));
        assert!(rc.html.contains("<ol start=\"3\"><li>third</li><li>fourth</li></ol>"));
        assert!(rc.html.contains("<blockquote><p>quoted <strong>word</strong></p></blockquote>"));
        assert!(rc.html.contains(r#"<pre><code class="language-rust">let a = 1 &lt; 2;</code></pre>"#));
        assert!(rc.html.contains(r#"<div class="math-block"><span class="katex-display"><span class="katex">\frac{1}{2}</span></span></div>"#));
        assert!(rc.html.contains("<p>After</p>"));
        assert!(!rc.html.contains("<input"));
        assert!(rc.text.contains("one\ndone"));
        assert!(rc.text.contains("third\nfourth"));
        assert!(rc.text.contains("quoted word"));
        assert!(rc.text.contains("let a = 1 < 2;"));
        assert!(rc.text.contains("\\frac{1}{2}"));

        // Single-block partial code selection emits inline <code>.
        let code_p = TextPath::top(3);
        let part_code = doc.copy_rendered(
            &Caret { path: code_p.clone(), at: 4 },
            &Caret { path: code_p, at: 9 },
            &no_sort,
        );
        assert_eq!(part_code.html, "<code>a = 1</code>");
        assert_eq!(part_code.text, "a = 1");
    }

    #[test]
    fn copy_rendered_table_respects_view_sort_and_cell_selection() {
        let src = "Intro\n\n| Name | Score |\n| :--- | ---: |\n| **B** | 2 |\n| A | 10 |\n\nOutro\n";
        let doc = Document::open(src);
        let a = caret_on(&doc, "Intro", false);
        let b = caret_on(&doc, "Outro", true);

        // Unsorted: B then A.
        let unsorted = doc.copy_rendered(&a, &b, &|_| None);
        assert!(unsorted.html.contains(
            r#"<table><thead><tr><th style="text-align:left">Name</th><th style="text-align:right">Score</th></tr></thead><tbody><tr><td style="text-align:left"><strong>B</strong></td><td style="text-align:right">2</td></tr><tr><td style="text-align:left">A</td><td style="text-align:right">10</td></tr></tbody></table>"#
        ));
        assert!(unsorted.text.contains("Name\tScore\nB\t2\nA\t10"));

        // Sorted in view (row 1 before row 0): A then B.
        let sorted = doc.copy_rendered(&a, &b, &|p| {
            (p.block == 1 && p.steps.is_empty()).then(|| vec![1, 0])
        });
        assert!(sorted.html.contains(
            r#"<tbody><tr><td style="text-align:left">A</td><td style="text-align:right">10</td></tr><tr><td style="text-align:left"><strong>B</strong></td><td style="text-align:right">2</td></tr></tbody>"#
        ));
        assert!(sorted.text.contains("Name\tScore\nA\t10\nB\t2"));

        // Rectangular cell selection copy.
        let rect = crate::cell::CellRect {
            table: TextPath::top(1),
            anchor: (0, 0),
            head: (1, 1),
        };
        let cells = doc.copy_cells_rendered(&rect).unwrap();
        assert_eq!(
            cells.html,
            r#"<table><thead><tr><th style="text-align:left">Name</th><th style="text-align:right">Score</th></tr></thead><tbody><tr><td style="text-align:left"><strong>B</strong></td><td style="text-align:right">2</td></tr></tbody></table>"#
        );
        assert_eq!(cells.text, "Name\tScore\nB\t2");
    }

    #[test]
    fn copy_rendered_table_drops_blank_header_and_marks_row_headers() {
        let src = "Intro\n\n|   |   |\n| --- | --- |\n| **行 1** | 2 |\n| **行 2** | 10 |\n\nOutro\n";
        let doc = Document::open(src);
        let a = caret_on(&doc, "Intro", false);
        let b = caret_on(&doc, "Outro", true);
        let whole = doc.copy_rendered(&a, &b, &|_| None);
        assert!(!whole.html.contains("<thead>"), "{}", whole.html);
        assert!(
            whole.html.contains(
                r#"<table><tbody><tr><th scope="row"><strong>行 1</strong></th><td>2</td></tr><tr><th scope="row"><strong>行 2</strong></th><td>10</td></tr></tbody></table>"#
            ),
            "{}",
            whole.html
        );
        assert!(whole.text.contains("行 1\t2\n行 2\t10"), "{}", whole.text);

        // Cells from the blank header row down: no header row either.
        let rect = crate::cell::CellRect { table: TextPath::top(1), anchor: (0, 0), head: (1, 1) };
        let cells = doc.copy_cells_rendered(&rect).unwrap();
        assert_eq!(cells.html, r#"<table><tbody><tr><th scope="row"><strong>行 1</strong></th><td>2</td></tr></tbody></table>"#);
        // Cells away from the first column stay data cells.
        let rect = crate::cell::CellRect { table: TextPath::top(1), anchor: (1, 1), head: (2, 1) };
        let cells = doc.copy_cells_rendered(&rect).unwrap();
        assert_eq!(cells.html, "<table><tbody><tr><td>2</td></tr><tr><td>10</td></tr></tbody></table>");

        // A header with text stays.
        let doc = Document::open("Intro\n\n| A | B |\n| --- | --- |\n| x | 2 |\n\nOutro\n");
        let whole = doc.copy_rendered(&caret_on(&doc, "Intro", false), &caret_on(&doc, "Outro", true), &|_| None);
        assert!(whole.html.contains("<thead><tr><th>A</th><th>B</th></tr></thead>"), "{}", whole.html);

        // Tables in a quote and in a list, bold inside italics, and a raw
        // table tag in a row header.
        for src in [
            "Intro\n\n> |   |   |\n> | --- | --- |\n> | *__x__* | 1 |\n> | **a </th> b** | 2 |\n\nOutro\n",
            "Intro\n\n- item\n\n  |   |   |\n  | --- | --- |\n  | *__x__* | 1 |\n  | **a </th> b** | 2 |\n\nOutro\n",
        ] {
            let doc = Document::open(src);
            let whole = doc.copy_rendered(&caret_on(&doc, "Intro", false), &caret_on(&doc, "Outro", true), &|_| None);
            assert!(!whole.html.contains("<thead>"), "{src:?}: {}", whole.html);
            assert_eq!(whole.html.matches(r#"<tr><th scope="row">"#).count(), 2, "{src:?}: {}", whole.html);
            assert!(whole.html.contains("&lt;/th&gt;"), "{src:?}: {}", whole.html);
            assert_eq!(whole.html.matches("</th>").count(), 2, "{src:?}: {}", whole.html);
        }
    }

    #[test]
    fn copy_rendered_table_row_headers_agree_with_export() {
        let check = |src: &str, expect_row_header: bool, body_rows: usize| {
            let html = crate::export::export_html_document(
                src,
                &crate::export::ExportOptions::default(),
                &mut crate::export::PlainFormulaRenderer,
                &crate::export::NoopHighlighter,
            )
            .unwrap()
            .html;
            let article = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
            let export_has_rh = article.contains(r#"<th scope="row">"#);
            assert_eq!(export_has_rh, expect_row_header, "export mismatch for {src:?}\n{article}");

            let doc = Document::open(src);
            let whole = doc.copy_node_rendered(Some(&TextPath::top(0)), &|_| None);
            assert_eq!(
                whole.html.contains(r#"<th scope="row">"#),
                export_has_rh,
                "copy_node_rendered mismatch for {src:?}\n{}",
                whole.html
            );

            let rect = crate::cell::CellRect {
                table: TextPath::top(0),
                anchor: (0, 0),
                head: (body_rows, 1),
            };
            let cells = doc.copy_cells_rendered(&rect).unwrap();
            assert_eq!(
                cells.html.contains(r#"<th scope="row">"#),
                export_has_rh,
                "copy_cells_rendered mismatch for {src:?}\n{}",
                cells.html
            );
        };

        // Plain cases keeping existing behavior.
        check("| Col A | Col B |\n| --- | --- |\n| **Row 1** | 1 |\n| __Row 2__ | 2 |\n", true, 2);
        check("| Col A | Col B |\n| --- | --- |\n| **Row 1** | 1 |\n| Plain | 2 |\n", false, 2);

        // Reference-style links resolved from note definitions.
        check(
            "| Col A | Col B |\n| --- | --- |\n| **[Label][ref]** | 1 |\n| [**Other**][ref] | 2 |\n\n[ref]: https://example.com\n",
            true,
            2,
        );
        check(
            "| Col A | Col B |\n| --- | --- |\n| [**Other**][missing] | 1 |\n| **Plain** | 2 |\n",
            false,
            2,
        );

        // CJK emphasis with the toggle enabled.
        crate::read::with_cjk_emphasis(true, || {
            check(
                "| 列 A | 列 B |\n| --- | --- |\n| **定义：**foo**重点** | 1 |\n| **外*内：*外** | 2 |\n",
                true,
                2,
            );
            check(
                "| 列 A | 列 B |\n| --- | --- |\n| **定义：****foo** | 1 |\n| **条目：** | 2 |\n",
                false,
                2,
            );
            check(
                "| 列 A | 列 B |\n| --- | --- |\n| **定义：**其中 | 1 |\n| **粗体**文字 | 2 |\n",
                false,
                2,
            );
        });

        // `\(…\)` math containing `*` must not act as bold delimiters.
        check(
            "| Col A | Col B |\n| --- | --- |\n| \\(a*b\\) | 1 |\n| \\(**c**\\) | 2 |\n",
            false,
            2,
        );
        check(
            "| Col A | Col B |\n| --- | --- |\n| **\\(a**b\\)** | 1 |\n| **\\(c*d\\)** | 2 |\n",
            true,
            2,
        );
    }

    #[test]
    fn copy_rendered_strips_unsafe_link_href() {
        let doc = Document::open("[click](javascript:alert(1))\n");
        let len = doc.flat(&TextPath::top(0)).unwrap().text.len();
        let rc = doc.copy_rendered(
            &Caret { path: TextPath::top(0), at: 0 },
            &Caret { path: TextPath::top(0), at: len },
            &|_| None,
        );
        assert_eq!(rc.html, "<p><a>click</a></p>");
        assert_eq!(rc.text, "click");
    }

    #[test]
    fn copied_pictures_name_their_files_and_get_the_note_address_back() {
        let doc = Document::open(
            "![A \"q\"](a%20b.png \"T\") and ![web](https://example.com/w.png) and ![gone](gone.png) and \\<img src=\"x.png\">\n",
        );
        let copied = doc.copy_node_rendered(None, &|_| None).html;
        let asked = std::cell::RefCell::new(Vec::new());
        let html = with_picture_files(&copied, |src| {
            asked.borrow_mut().push(src.to_string());
            (src == "a%20b.png").then(|| "file:///C:/Notes/a%20b&c.png".to_string())
        });
        assert_eq!(*asked.borrow(), ["a%20b.png", "https://example.com/w.png", "gone.png"]);
        assert!(
            html.contains(r#"<img src="file:///C:/Notes/a%20b&amp;c.png" data-marklore-src="a%20b.png" alt="#),
            "{html}"
        );
        assert!(html.contains(r#"<img src="https://example.com/w.png" alt="web">"#), "{html}");
        assert!(html.contains(r#"<img src="gone.png" alt="gone">"#), "{html}");
        assert_eq!(with_note_picture_addresses(&html), copied);
        assert_eq!(with_note_picture_addresses(&copied), copied);
    }

    #[test]
    fn copy_and_paste_reference_links_are_self_contained() {
        let src_a = "See [Guide][g], [Col][], [Short], and ![Plot][p] end.\n\n| Ref |\n| --- |\n| [Guide][g] |\n\n[g]: guide.md \"G\"\n[col]: col.md\n[short]: short.md\n[p]: plot.png\n";
        let doc_a = Document::open(src_a);

        // Single-block copy resolves full, collapsed, shortcut links and ref image.
        let a1 = caret_on(&doc_a, "Guide", false);
        let b1 = caret_on(&doc_a, " end.", false);
        let copied_single = doc_a.copy_markdown(&a1, &b1);
        assert_eq!(
            copied_single,
            "[Guide](guide.md \"G\"), [Col](col.md), [Short](short.md), and ![Plot](plot.png)"
        );

        // Pasting copied text into a note with a different [g] keeps guide.md and leaves target [Old][g] intact.
        let mut doc_b = Document::open("Here  and [Old][g].\n\n[g]: other.md\n");
        let g_clip = doc_a.copy_markdown(&caret_on(&doc_a, "Guide", false), &caret_on(&doc_a, "Guide", true));
        assert_eq!(g_clip, "[Guide](guide.md \"G\")");
        doc_b.paste(&caret_on(&doc_b, " and", false), &g_clip);
        assert_eq!(doc_b.save(), "Here [Guide](guide.md \"G\") and [Old][g].\n\n[g]: other.md\n");

        // Multi-block copy spanning paragraph + table (without definitions) writes inline links in both.
        let multi = doc_a.copy_markdown(&a1, &Caret { path: TextPath::top(2), at: 0 });
        assert!(multi.contains("[Guide](guide.md \"G\")"));
        assert!(multi.contains("| [Guide](guide.md \"G\") |"));

        // Pasting ref link with its own definition works both in a note without defs and one with conflicting defs.
        for (initial, expected) in [
            ("Before  after.\n", "Before [Guide](guide.md) after.\n"),
            ("Before  after.\n\n[g]: other.md\n", "Before [Guide](guide.md) after.\n\n[g]: other.md\n"),
        ] {
            let mut d = Document::open(initial);
            d.paste(&caret_on(&d, " after.", false), "[Guide][g]\n\n[g]: guide.md");
            assert_eq!(d.save(), expected);
        }

        // Pasting a bare undefined reference link does NOT adopt the target note's definition.
        let mut d_bare = Document::open("Before  after.\n\n[g]: other.md\n");
        d_bare.paste(&caret_on(&d_bare, " after.", false), "[Guide][g]");
        let saved_bare = d_bare.save();
        assert!(!saved_bare.contains("(other.md)"));
        assert_eq!(saved_bare, "Before \\[Guide\\]\\[g\\] after.\n\n[g]: other.md\n");

        // Table cells: copy_cells, paste_into_cell, pasted_cells.
        let cell_rect = crate::cell::CellRect {
            table: TextPath::top(1),
            anchor: (0, 0),
            head: (1, 0),
        };
        let copied_cells = doc_a.copy_cells(&cell_rect).unwrap();
        assert!(copied_cells.contains("| [Guide](guide.md \"G\") |"));

        let mut tbl_doc = Document::open("| Col |\n| --- |\n| xy |\n\n[g]: other.md\n");
        let cell_p = TextPath { block: 0, steps: Vec::new(), cell: Some((1, 0)) };
        tbl_doc.paste_into_cell(&Caret { path: cell_p.clone(), at: 1 }, "[Guide][g]\n\n[g]: guide.md");
        assert_eq!(tbl_doc.save(), "| Col |\n| --- |\n| x[Guide](guide.md)y |\n\n[g]: other.md\n");
        let parsed_cells = Document::pasted_cells("| H |\n| --- |\n| [Guide][g] |\n\n[g]: guide.md").unwrap();
        assert!(matches!(
            parsed_cells[1][0].0.first(),
            Some(Inline::Link { dest, ref_label: None, .. }) if dest == "guide.md"
        ));

        // Edit-in-place still keeps authored reference labels in their own note.
        let mut d_inplace = Document::open("Hi [Guide][g].\n\n[g]: guide.md\n");
        d_inplace.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "Now ");
        assert_eq!(d_inplace.save(), "Now Hi [Guide][g].\n\n[g]: guide.md\n");
    }

    #[test]
    fn clipboard_ref_conversion_round_trips_pipes_backslashes_and_alt() {
        // 1. Table cell pipe in destination/title/image keeps 2 columns and reparses identically.
        let mut tdoc = Document::open("Before.\n");
        let clip_tbl = "| Col | Keep |\n| --- | --- |\n| [Guide][g] | keep |\n\n[g]: <docs/a|b.md> \"t|1\"";
        tdoc.paste(&Caret { path: TextPath::top(0), at: 0 }, clip_tbl);
        let reopened = Document::open(&tdoc.save());
        assert_eq!(reopened.table_cells(&TextPath::top(0)), Some((2, 2)));
        assert_eq!(
            reopened.flat(&TextPath { block: 0, steps: vec![], cell: Some((1, 1)) }).unwrap().text,
            "keep"
        );
        let Block::Raw { source, kind: RawKind::Table, .. } = &reopened.blocks[0].block else {
            panic!("expected table");
        };
        let cell_inls = crate::cell::grid(source).unwrap().cells[1][0].clone();
        assert!(matches!(
            cell_inls.first(),
            Some(Inline::Link { dest, title, ref_label: None, .. }) if dest == "docs/a|b.md" && title == "t|1"
        ));

        let mut tidoc = Document::open("Before.\n");
        tidoc.paste(
            &Caret { path: TextPath::top(0), at: 0 },
            "| Img | Keep |\n| --- | --- |\n| ![\\*Plot\\*][p] | keep |\n\n[p]: <docs/a|b.png> \"t|1\"",
        );
        let ti_reopened = Document::open(&tidoc.save());
        assert_eq!(ti_reopened.table_cells(&TextPath::top(0)), Some((2, 2)));
        let Block::Raw { source: tisrc, .. } = &ti_reopened.blocks[0].block else { panic!("table") };
        let Some(Inline::Raw { source: raw_img }) = crate::cell::grid(tisrc).unwrap().cells[1][0].first().cloned() else {
            panic!("expected raw image");
        };
        let spec_tbl = crate::images::parse_inline_image(&raw_img).unwrap();
        assert_eq!(&*spec_tbl.src, "docs/a|b.png");
        assert_eq!(spec_tbl.alt, "*Plot*");
        assert_eq!(spec_tbl.title.as_deref(), Some("t|1"));

        // Single table cell copy with pipe in destination -> paste into paragraph & cell.
        let src_tbl = Document::open("| Col |\n| --- |\n| [Guide][g] |\n\n[g]: <docs/a|b.md>\n");
        let cell_p = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        let cell_len = src_tbl.flat(&cell_p).unwrap().text.len();
        let cell_clip = src_tbl.copy_markdown(
            &Caret { path: cell_p.clone(), at: 0 },
            &Caret { path: cell_p, at: cell_len },
        );
        let mut p_dst = Document::open("Here .\n");
        p_dst.paste(&caret_on(&p_dst, ".", false), &cell_clip);
        let p_re = Document::open(&p_dst.save());
        let Block::Paragraph(pinls) = &p_re.blocks[0].block else { panic!("para") };
        assert!(pinls.iter().any(|i| matches!(i, Inline::Link { dest, .. } if dest == "docs/a|b.md")));

        let mut c_dst = Document::open("| Col | Keep |\n| --- | --- |\n|  | keep |\n");
        c_dst.paste_into_cell(&Caret { path: TextPath { block: 0, steps: vec![], cell: Some((1, 0)) }, at: 0 }, &cell_clip);
        let c_re = Document::open(&c_dst.save());
        assert_eq!(c_re.table_cells(&TextPath::top(0)), Some((2, 2)));

        // 2. Backslash in destination & title reparses to exact same strings.
        let mut bs_doc = Document::open("See [Guide][g] and .\n\n[g]: <docs\\\\_draft.md> \"T \\\"q\\\" \\\\_z\"\n");
        let bs_clip = bs_doc.copy_markdown(&caret_on(&bs_doc, "Guide", false), &caret_on(&bs_doc, "Guide", true));
        bs_doc.paste(&caret_on(&bs_doc, ".", false), &bs_clip);
        let bs_re = Document::open(&bs_doc.save());
        let Block::Paragraph(bs_inls) = &bs_re.blocks[0].block else { panic!("para") };
        let pasted_link = bs_inls.iter().rev().find(|i| matches!(i, Inline::Link { .. })).unwrap();
        assert!(matches!(
            pasted_link,
            Inline::Link { dest, title, ref_label: None, .. }
                if dest == "docs\\_draft.md" && title == "T \"q\" \\_z"
        ));

        // 3. Reference image alt text escaping (`\*Plot\*`, `[1]`, empty) reparses identically.
        let img_doc = Document::open(
            "![\\*Plot\\*][p] ![Plot [1]][p] ![][p] end\n\n[p]: <my dir/a(1).png> \"T \\\"q\\\"\"\n",
        );
        let len0 = img_doc.flat(&TextPath::top(0)).unwrap().text.len();
        let img_clip = img_doc.copy_markdown(
            &Caret { path: TextPath::top(0), at: 0 },
            &Caret { path: TextPath::top(0), at: len0 - 4 },
        );
        let mut img_dst = Document::open("Here .\n\n[1]: other.md\n");
        img_dst.paste(&caret_on(&img_dst, ".", false), &img_clip);
        let img_re = Document::open(&img_dst.save());
        let Block::Paragraph(im_inls) = &img_re.blocks[0].block else { panic!("para") };
        let specs: Vec<_> = im_inls
            .iter()
            .filter_map(|i| match i {
                Inline::Raw { source } => crate::images::parse_inline_image(source),
                _ => None,
            })
            .collect();
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].alt, "*Plot*");
        assert_eq!(specs[1].alt, "Plot [1]");
        assert_eq!(specs[2].alt, "");
        for s in &specs {
            assert_eq!(&*s.src, "my dir/a(1).png");
            assert_eq!(s.title.as_deref(), Some("T \"q\""));
        }
    }

    #[test]
    fn copy_1000_ref_images_with_1000_defs_shares_arc_fast() {
        let mut src = String::with_capacity(64 * 1024);
        for k in 0..1000 {
            src.push_str(&format!("![Img {k}][p{k}] "));
        }
        src.push_str("\n\n");
        for k in 0..1000 {
            src.push_str(&format!("[p{k}]: img_{k}.png\n"));
        }
        let doc = Document::open(&src);
        let len = doc.flat(&TextPath::top(0)).unwrap().text.len();
        let t0 = std::time::Instant::now();
        let copied = doc.copy_markdown(
            &Caret { path: TextPath::top(0), at: 0 },
            &Caret { path: TextPath::top(0), at: len },
        );
        assert!(t0.elapsed().as_millis() < 1000);
        assert!(copied.contains("![Img 0](img_0.png)"));
        assert!(copied.contains("![Img 999](img_999.png)"));
    }

    #[test]
    fn paren_destinations_use_angle_brackets_in_tables_and_links() {
        let mut doc = Document::open("Before.\n");
        doc.paste(
            &Caret { path: TextPath::top(0), at: 0 },
            "| A | Mid | B |\n| --- | --- | --- |\n| ![A][a] | keep | ![B][b] |\n\n[a]: <a(.png>\n[b]: <b).png>",
        );
        let saved = doc.save();
        assert!(saved.contains("![A](<a(.png>)"), "saved={saved:?}");
        assert!(saved.contains("![B](<b).png>)"), "saved={saved:?}");
        assert!(!saved.contains("\\(") && !saved.contains("\\)"), "saved={saved:?}");

        let reopened = Document::open(&saved);
        assert_eq!(reopened.table_cells(&TextPath::top(0)), Some((2, 3)));
        assert_eq!(
            reopened.flat(&TextPath { block: 0, steps: vec![], cell: Some((1, 1)) }).unwrap().text,
            "keep"
        );
        let Block::Raw { source, kind: RawKind::Table, .. } = &reopened.blocks[0].block else {
            panic!("expected table");
        };
        let grid = crate::cell::grid(source).unwrap();
        let Some(Inline::Raw { source: img_a }) = grid.cells[1][0].first() else {
            panic!("expected left image");
        };
        let spec_a = crate::images::parse_inline_image(img_a).unwrap();
        assert_eq!(&*spec_a.src, "a(.png");
        assert_eq!(spec_a.alt, "A");
        let Some(Inline::Raw { source: img_b }) = grid.cells[1][2].first() else {
            panic!("expected right image");
        };
        let spec_b = crate::images::parse_inline_image(img_b).unwrap();
        assert_eq!(&*spec_b.src, "b).png");
        assert_eq!(spec_b.alt, "B");

        // Plain link to Note (2).md and paren-only Note(2).md.
        for target in ["Note (2).md", "Note(2).md"] {
            let mut ldoc = Document::open("See Guide.\n");
            let p = TextPath::top(0);
            assert!(ldoc.set_link(&p, 4, 9, target, ""));
            let lsaved = ldoc.save();
            assert_eq!(lsaved, format!("See [Guide](<{target}>).\n"));
            let lre = Document::open(&lsaved);
            let Block::Paragraph(inls) = &lre.blocks[0].block else { panic!("expected paragraph") };
            assert!(inls.iter().any(|i| matches!(i, Inline::Link { dest, .. } if dest == target)));
        }
        let mut pdoc = Document::open("See .\n");
        pdoc.paste(&caret_on(&pdoc, ".", false), "[Guide][n]\n\n[n]: <Note (2).md>");
        let psaved = pdoc.save();
        assert_eq!(psaved, "See [Guide](<Note (2).md>).\n");
        let pre = Document::open(&psaved);
        let Block::Paragraph(pinls) = &pre.blocks[0].block else { panic!("expected paragraph") };
        assert!(pinls.iter().any(|i| matches!(i, Inline::Link { dest, .. } if dest == "Note (2).md")));
    }

    #[test]
    fn partial_cell_copy_with_html_img_pipe_preserves_alt_in_paragraph_and_cell() {
        let doc = Document::open("| Col | Keep |\n| --- | --- |\n| See <img src=\"plot.png\" alt=\"A\\|B\"> tail | keep |\n");
        let cell_p = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        let flat = doc.flat(&cell_p).unwrap();
        assert!(flat.text.ends_with(" tail"), "flat={:?}", flat.text);
        let end = flat.text.len() - " tail".len();
        let clip = doc.copy_markdown(
            &Caret { path: cell_p.clone(), at: 0 },
            &Caret { path: cell_p, at: end },
        );
        assert_eq!(clip, r#"See <img src="plot.png" alt="A|B">"#);

        // Pasting into a paragraph keeps alt="A|B" without a literal backslash.
        let mut pdoc = Document::open("Here .\n");
        pdoc.paste(&caret_on(&pdoc, ".", false), &clip);
        let psaved = pdoc.save();
        assert!(psaved.contains(r#"<img src="plot.png" alt="A|B">"#), "psaved={psaved:?}");
        assert!(!psaved.contains(r#"A\|B"#), "psaved={psaved:?}");
        let pre = Document::open(&psaved);
        let Block::Paragraph(pinls) = &pre.blocks[0].block else { panic!("expected paragraph") };
        let spec_p = pinls
            .iter()
            .find_map(|i| match i {
                Inline::Raw { source } => crate::images::parse_inline_image(source),
                _ => None,
            })
            .expect("pasted image in paragraph");
        assert_eq!(&*spec_p.src, "plot.png");
        assert_eq!(spec_p.alt, "A|B");

        // Pasting into another table cell writes the whole row cleanly with pipe escaping.
        let mut cdoc = Document::open("| Col | Keep |\n| --- | --- |\n|  | keep |\n");
        let dst_cell = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        cdoc.paste_into_cell(&Caret { path: dst_cell, at: 0 }, &clip);
        let cre = Document::open(&cdoc.save());
        assert_eq!(cre.table_cells(&TextPath::top(0)), Some((2, 2)));
        let Block::Raw { source: csrc, .. } = &cre.blocks[0].block else { panic!("expected table") };
        let spec_c = crate::cell::grid(csrc).unwrap().cells[1][0]
            .iter()
            .find_map(|i| match i {
                Inline::Raw { source } => crate::images::parse_inline_image(source),
                _ => None,
            })
            .expect("pasted image in cell");
        assert_eq!(&*spec_c.src, "plot.png");
        assert_eq!(spec_c.alt, "A|B");

        // Whole-row copy still escapes pipes when serializing complete table rows.
        let whole_row = doc
            .copy_cells(&crate::cell::CellRect {
                table: TextPath::top(0),
                anchor: (0, 0),
                head: (1, 1),
            })
            .unwrap();
        assert!(whole_row.contains(r#"alt="A\|B""#), "whole_row={whole_row:?}");
        let wre = Document::open(&whole_row);
        assert_eq!(wre.table_cells(&TextPath::top(0)), Some((2, 2)));
        let Block::Raw { source: wsrc, .. } = &wre.blocks[0].block else { panic!("expected table") };
        let spec_w = crate::cell::grid(wsrc).unwrap().cells[1][0]
            .iter()
            .find_map(|i| match i {
                Inline::Raw { source } => crate::images::parse_inline_image(source),
                _ => None,
            })
            .expect("whole-row image");
        assert_eq!(spec_w.alt, "A|B");
    }

    #[test]
    fn code_span_backslashes_before_pipe_survive_cell_and_paragraph_paste() {
        let codes = |inls: &[Inline]| -> Vec<String> {
            inls.iter().filter_map(|i| if let Inline::Code { text, .. } = i { Some(text.clone()) } else { None }).collect()
        };
        let want = vec![r"a\\|b".to_string()];
        let cell = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        let cell_code = |saved: &str| {
            let re = Document::open(saved);
            assert_eq!(re.table_cells(&TextPath::top(0)), Some((2, 2)), "saved={saved:?}");
            let Block::Raw { source, .. } = &re.blocks[0].block else { panic!("expected table") };
            codes(&crate::cell::grid(source).unwrap().cells[1][0])
        };
        let table = "| Col | Keep |\n| --- | --- |\n| `a\\\\\\|b` | keep |\n";
        assert_eq!(cell_code(table), want);
        let doc = Document::open(table);
        let end = doc.flat(&cell).unwrap().text.len();
        let clip = doc.copy_markdown(&Caret { path: cell.clone(), at: 0 }, &Caret { path: cell.clone(), at: end });
        assert_eq!(clip, r"`a\\|b`");

        // Cell to cell: saved escaped as the row requires, reopened the same.
        let mut cdoc = Document::open("| Col | Keep |\n| --- | --- |\n|  | keep |\n");
        cdoc.paste_into_cell(&Caret { path: cell.clone(), at: 0 }, &clip);
        let csaved = cdoc.save();
        assert!(csaved.contains(r"| `a\\\|b`"), "csaved={csaved:?}");
        assert_eq!(cell_code(&csaved), want);

        // Cell to paragraph.
        let mut pdoc = Document::open("Here .\n");
        pdoc.paste(&caret_on(&pdoc, ".", false), &clip);
        let pre = Document::open(&pdoc.save());
        let Block::Paragraph(pinls) = &pre.blocks[0].block else { panic!("expected paragraph") };
        assert_eq!(codes(pinls), want);

        // Paragraph to cell.
        let para = Document::open("x `a\\\\|b` y\n");
        let p = caret_on(&para, "a", false);
        let pclip = para.copy_markdown(&p, &Caret { path: p.path.clone(), at: p.at + r"a\\|b".len() });
        assert_eq!(pclip, clip);
        let mut cdoc = Document::open("| Col | Keep |\n| --- | --- |\n|  | keep |\n");
        cdoc.paste_into_cell(&Caret { path: cell.clone(), at: 0 }, &pclip);
        assert_eq!(cell_code(&cdoc.save()), want);
    }

    #[test]
    fn open_footnote_def_survives_paste_and_backspace_and_bracket_repair() {
        let mut doc = Document::open("[^n]: note\n");
        let p = TextPath::top(0);
        doc.set_open_footnote_def(Some(0));
        let c = doc.paste(&Caret { path: p.clone(), at: 2 }, "\n\n");
        assert!(doc.is_footnote_def(&p));
        let f = doc.flat(&p).unwrap();
        let prev = f.prev(c.at);
        let c = doc.delete_range(&p, prev, c.at);
        assert_eq!(c.at, 3);
        let f = doc.flat(&p).unwrap();
        let prev = f.prev(c.at);
        let c = doc.delete_range(&p, prev, c.at);
        assert_eq!(doc.flat(&p).unwrap().text, "[^n]: note");
        assert_eq!(c.at, 2);

        // Deleting `[` and typing `[` back repairs the definition while open.
        let c = doc.delete_range(&p, 0, 1);
        assert_eq!(doc.flat(&p).unwrap().text, "^n]: note");
        assert!(doc.is_footnote_def(&p));
        doc.insert_text(&c, "[");
        doc.set_open_footnote_def(None);
        assert!(doc.is_footnote_def(&p));
        assert_eq!(doc.save(), "[^n]: note\n");
    }

    #[test]
    fn copy_node_rendered_covers_whole_note_and_single_node() {
        let doc = Document::open("hello **world**\n\n---\n\n$$x^2$$\n");
        let whole = doc.copy_node_rendered(None, &|_| None);
        assert!(whole.html.contains("<strong>world</strong>"), "html={:?}", whole.html);
        assert!(whole.html.contains("<hr>"), "html={:?}", whole.html);
        assert!(whole.text.contains("hello world"), "text={:?}", whole.text);
        let rule = doc.copy_node_rendered(Some(&TextPath::top(1)), &|_| None);
        assert_eq!(rule.html, "<hr>");
        let math = doc.copy_node_rendered(Some(&TextPath::top(2)), &|_| None);
        assert!(math.html.contains("x^2"), "html={:?}", math.html);
        assert_eq!(math.text, "x^2");
    }

    #[test]
    fn paste_html_formats_prose_cells_and_falls_back_to_plain_in_code() {
        let mut doc = Document::open("a\n\nb\n");
        doc.paste_html(&Caret { path: TextPath::top(1), at: 1 }, "<strong>x</strong>", "x", false);
        assert_eq!(doc.save(), "a\n\nb**x**\n");

        let mut doc = Document::open("| H |\n| --- |\n| a |\n");
        let cell = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        doc.paste_html(&Caret { path: cell.clone(), at: 1 }, "<em>hi</em>", "hi", false);
        assert_eq!(doc.save(), "| H |\n| --- |\n| a*hi* |\n");

        // `type_markdown == false` keeps `**x**` literal in plain-text cell paste.
        doc.paste_into_cell_with(&Caret { path: cell.clone(), at: 3 }, "**x**", false);
        assert_eq!(doc.flat(&cell).unwrap().text, "ahi**x**");
        assert!(doc.save().contains(r"\*\*x\*\*"));

        // Inside code, HTML paste falls back to the plain-text flavour.
        let mut doc = Document::open("```\ncode\n```\n");
        doc.paste_html(&Caret { path: TextPath::top(0), at: 4 }, "<strong>x</strong>", "x", true);
        assert_eq!(doc.save(), "```\ncodex\n```\n");
    }

    /// Excel's fragment starts after the `<table>` tag: the cells keep their
    /// rows and columns in a note and in the cells of a table.
    #[test]
    fn html_that_begins_inside_a_table_pastes_as_that_table() {
        let excel = concat!(
            "\r\n <col width=64 span=2 style='width:48pt'>\r\n",
            " <tr height=20 style='height:15.0pt'>\r\n",
            "  <td height=20 class=xl65 width=64 style='height:15.0pt;width:48pt'>Name</td>\r\n",
            "  <td class=xl65 width=64 style='width:48pt'>Qty</td>\r\n </tr>\r\n",
            " <tr height=20 style='height:15.0pt'>\r\n",
            "  <td height=20 style='height:15.0pt'>Nut</td>\r\n",
            "  <td>&nbsp;</td>\r\n </tr>\r\n",
        );
        let plain = "Name\tQty\r\nNut\t\r\n";
        let cells = |doc: &Document| -> Vec<Vec<String>> {
            let reopened = Document::open(&doc.save());
            let table = TextPath::top(0);
            let (rows, cols) = reopened.table_cells(&table).expect("a table");
            let texts = reopened.cell_texts(&table).expect("a table");
            (0..rows).map(|r| (0..cols).map(|c| texts.flat(r, c).unwrap().text).collect()).collect()
        };

        let mut doc = Document::open("\n");
        doc.paste_html(&Caret { path: TextPath::top(0), at: 0 }, excel, plain, true);
        assert_eq!(cells(&doc), [["Name", "Qty"], ["Nut", ""]]);

        let mut doc = Document::open("| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n");
        let cell = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        let (_, rect) = doc.paste_html(&Caret { path: cell, at: 1 }, excel, plain, true);
        assert!(rect.is_some());
        assert_eq!(cells(&doc), [["A", "B"], ["Name", "Qty"], ["Nut", ""]]);

        let parse = crate::rawview::parse_clipboard_html;
        for (part, whole) in [
            ("<td>a</td><td>b</td>", "<table><tr><td>a</td><td>b</td></tr></table>"),
            ("<td>a</td></tr><tr><td>b</td></tr>", "<table><tr><td>a</td></tr><tr><td>b</td></tr></table>"),
            (
                "<!--x--> <thead><tr><th>a</th></tr></thead><tbody><tr><td>b</td></tr></tbody>",
                "<table><thead><tr><th>a</th></tr></thead><tbody><tr><td>b</td></tr></tbody></table>",
            ),
            ("<tr><td>a</td><td>b</td></tr></table><p>c</p>", "<table><tr><td>a</td><td>b</td></tr></table><p>c</p>"),
        ] {
            let read = parse(part);
            assert!(matches!(read.as_deref(), Some([Block::Raw { kind: RawKind::Table, .. }, ..])), "{part}: {read:?}");
            assert_eq!(read, parse(whole), "{part}");
        }
        // One cell alone is its text.
        assert_eq!(parse("<col width=64>\r\n <tr>\r\n  <td>42</td>\r\n </tr>\r\n"), parse("<p>42</p>"));
    }

    #[test]
    fn frontmatter_title_and_values_copy_cleanly_in_read_order() {
        let note_a = concat!(
            "---\n",
            "title: \"学习的本质：从模仿到理解\"\n",
            "created: 2026-03-14 14:32\n",
            "notebook: 学习笔记\n",
            "tags: [阅读, 思考]\n",
            "---\n\n",
            "> 一段引用文字。\n\n",
            "这里有一段**加粗**的正文。\n",
        );
        let doc = Document::open(note_a);
        let title_path = Document::frontmatter_card_path(0, crate::edit::FM_TITLE_SLOT);
        let title_flat = doc.flat(&title_path).unwrap();
        assert_eq!(title_flat.text, "学习的本质：从模仿到理解");

        // Partial title copy (plain + rendered).
        let s0 = title_flat.text.find("模仿").unwrap();
        let e0 = title_flat.text.find("理解").unwrap() + "理解".len();
        let r_part = SelectionRange::between(
            &Caret { path: title_path.clone(), at: s0 },
            &Caret { path: title_path.clone(), at: e0 },
        );
        assert_eq!(doc.copy_markdown_range_with_fm(&r_part, false, false), "模仿到理解");
        assert_eq!(
            doc.copy_rendered_range_with_fm(&r_part, false, false, &|_| None),
            RenderedCopy { html: "模仿到理解".into(), text: "模仿到理解".into() }
        );

        // Full title copy wraps in .fm-title for rendered HTML.
        let r_full = SelectionRange::between(
            &Caret { path: title_path.clone(), at: 0 },
            &Caret { path: title_path.clone(), at: title_flat.text.len() },
        );
        assert_eq!(
            doc.copy_rendered_range_with_fm(&r_full, false, false, &|_| None).html,
            r#"<div class="fm-title" role="heading" aria-level="1">学习的本质：从模仿到理解</div>"#
        );

        // Title -> body and reversed body -> title produce identical document-order copy.
        let body_path = TextPath::top(2);
        let body_flat = doc.flat(&body_path).unwrap();
        let bold_end = body_flat.text.find("的正文").unwrap();
        let c_title = Caret { path: title_path.clone(), at: s0 };
        let c_body = Caret { path: body_path.clone(), at: bold_end };
        let fwd = SelectionRange::between(&c_title, &c_body);
        let rev = SelectionRange::between(&c_body, &c_title);
        assert_eq!(fwd, rev);
        assert_eq!(
            doc.copy_markdown_range_with_fm(&fwd, false, false),
            "模仿到理解\n\n> 一段引用文字。\n\n这里有一段**加粗**"
        );
        let rc = doc.copy_rendered_range_with_fm(&fwd, false, false, &|_| None);
        assert!(rc.html.starts_with(r#"<div class="fm-title" role="heading" aria-level="1">模仿到理解</div><blockquote>"#), "html={}", rc.html);
        assert_eq!(rc.text, "模仿到理解\n\n一段引用文字。\n\n这里有一段加粗");

        // Unfolded property values respect `more_open`, and raw YAML copy stays intact.
        let slots_shown = doc.frontmatter_card_slots(0, true, false);
        assert_eq!(slots_shown.len(), 4); // title, created, 阅读, 思考
        let slots_more = doc.frontmatter_card_slots(0, true, true);
        assert_eq!(slots_more.len(), 5); // + 学习笔记
        let val_range = SelectionRange::between(
            &Caret { path: Document::frontmatter_card_path(0, 1), at: 0 },
            &Caret { path: Document::frontmatter_card_path(0, 3), at: "思考".len() },
        );
        assert_eq!(
            doc.copy_markdown_range_with_fm(&val_range, true, false),
            "2026年3月14日 14:32\n阅读 思考"
        );
        let raw_path = TextPath::top(0);
        let raw_flat = doc.flat(&raw_path).unwrap();
        assert!(raw_flat.text.starts_with("---\ntitle:"));
        let raw_range = SelectionRange::between(
            &Caret { path: raw_path.clone(), at: 0 },
            &Caret { path: raw_path, at: 3 },
        );
        assert_eq!(doc.copy_markdown_range_with_fm(&raw_range, false, false), "---");

        // Read-mode Ctrl+A excludes raw YAML and includes title + body in order.
        let all_read = doc.copy_read_all_markdown(false, false);
        assert!(!all_read.contains("---"));
        assert!(all_read.starts_with("学习的本质：从模仿到理解\n\n> 一段引用文字。"));

        // Leading H1 suppresses slot 0 title; `title` becomes an ordinary card row.
        let note_b = "---\ntitle: Hidden\ncreated: 2026-03-14\n---\n\n# Heading\n";
        let doc_b = Document::open(note_b);
        let slots_b = doc_b.frontmatter_card_slots(0, true, false);
        assert_eq!(slots_b.len(), 2);
        assert!(slots_b.iter().all(|s| !s.is_title));
        assert_eq!(slots_b[0].slot, 1);
        assert_eq!(slots_b[0].text, "Hidden");
    }

    #[test]
    fn raw_html_text_slots_copy_text_and_rendered_html_and_round_trip() {
        let src = "Before **para**.\n\n\
                   <details open>\n<summary>Tight <b>sum</b></summary>\nTight body text.\n</details>\n\n\
                   <details>\n<summary>Closed sum</summary>\nHidden body.\n</details>\n\n\
                   <div><span style=\"color:#c00\">Styled</span> plain.</div>\n\n\
                   <center>Centered line</center>\n\n\
                   <table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>\n\n\
                   After para.\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);

        // Tight <details open> summary partial & cross into body.
        let p_sum = Document::raw_html_path(&TextPath::top(1), 0);
        let p_body = Document::raw_html_path(&TextPath::top(1), 1);
        let r_sum = SelectionRange::between(&Caret { path: p_sum.clone(), at: 6 }, &Caret { path: p_sum.clone(), at: 9 });
        assert_eq!(doc.copy_markdown_range(&r_sum), "sum");
        assert_eq!(doc.copy_rendered(&r_sum.start, &r_sum.end, &|_| None), RenderedCopy { html: "<strong>sum</strong>".into(), text: "sum".into() });

        let r_both = SelectionRange::between(&Caret { path: p_sum.clone(), at: 0 }, &Caret { path: p_body.clone(), at: 10 });
        assert_eq!(doc.copy_markdown_range(&r_both), "Tight sum\nTight body");
        assert_eq!(
            doc.copy_rendered(&r_both.start, &r_both.end, &|_| None),
            RenderedCopy { html: "<summary>Tight <strong>sum</strong></summary><p>Tight body</p>".into(), text: "Tight sum\nTight body".into() }
        );

        // Closed tight <details>: hidden body excluded when toggled closed.
        let closed_sum = Document::raw_html_path(&TextPath::top(2), 0);
        let closed_body = Document::raw_html_path(&TextPath::top(2), 1);
        assert!(doc.is_folded_away(&closed_body));
        let r_closed = SelectionRange::between(&Caret { path: closed_sum.clone(), at: 0 }, &Caret { path: closed_body.clone(), at: 6 });
        assert_eq!(doc.copy_markdown_range(&r_closed), "Closed sum");
        assert!(doc.toggle_html_details(&TextPath::top(2), 0, false));
        assert!(!doc.is_folded_away(&closed_body));
        assert_eq!(doc.copy_markdown_range(&r_closed), "Closed sum\nHidden");
        assert_eq!(doc.save(), src);

        // <span style> keeps style on Ctrl+Shift+C.
        let span_p = Document::raw_html_path(&TextPath::top(3), 0);
        let r_span = SelectionRange::between(&Caret { path: span_p.clone(), at: 0 }, &Caret { path: span_p, at: 6 });
        assert_eq!(doc.copy_markdown_range(&r_span), "Styled");
        assert_eq!(
            doc.copy_rendered(&r_span.start, &r_span.end, &|_| None),
            RenderedCopy { html: "<span style=\"color:#c00\">Styled</span>".into(), text: "Styled".into() }
        );

        // HTML table across cells in same row (\t) and rows (\n).
        let h1 = Document::raw_html_path(&TextPath::top(5), 0);
        let c2 = Document::raw_html_path(&TextPath::top(5), 3);
        let r_tbl = SelectionRange::between(&Caret { path: h1, at: 0 }, &Caret { path: c2, at: 2 });
        assert_eq!(doc.copy_markdown_range(&r_tbl), "H1\tH2\nC1\tC2");
        assert_eq!(
            doc.copy_rendered(&r_tbl.start, &r_tbl.end, &|_| None).html,
            "<table><tbody><tr><th>H1</th><th>H2</th></tr><tr><td>C1</td><td>C2</td></tr></tbody></table>"
        );

        // Cross-block: markdown para -> raw HTML summary, and raw HTML -> trailing para.
        let r_cross1 = SelectionRange::between(&Caret { path: TextPath::top(0), at: 7 }, &Caret { path: p_sum, at: 5 });
        assert_eq!(doc.copy_markdown_range(&r_cross1), "**para**.\n\nTight");
        assert_eq!(
            doc.copy_rendered(&r_cross1.start, &r_cross1.end, &|_| None),
            RenderedCopy { html: "<p><strong>para</strong>.</p>Tight".into(), text: "para.\n\nTight".into() }
        );

        let r_cross2 = SelectionRange::between(&Caret { path: p_body, at: 6 }, &Caret { path: TextPath::top(6), at: 5 });
        assert_eq!(doc.copy_markdown_range(&r_cross2), "body text.\n\n<details>\n<summary>Closed sum</summary>\nHidden body.\n</details>\n\n<div><span style=\"color:#c00\">Styled</span> plain.</div>\n\n<center>Centered line</center>\n\n<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>\n\nAfter");
    }

    #[test]
    fn empty_label_link_survives_paste_ending_in_prose() {
        let source = "see [](agenda.md) here\n\nKeep _untouched_.\n";
        for (at, clip, expected_end_block, expected_at, expected_saved) in [
            (
                "see".len(),
                "| New |\n| --- |\n\nNote",
                2,
                "Note".len(),
                "see\n\n| New |\n| --- |\n\nNote [](agenda.md) here\n\nKeep _untouched_.\n",
            ),
            (
                "se".len(),
                "| New |\n| --- |\n\nNote",
                2,
                "Note".len(),
                "se\n\n| New |\n| --- |\n\nNotee [](agenda.md) here\n\nKeep _untouched_.\n",
            ),
            (
                0,
                "| New |\n| --- |\n\nNote",
                1,
                "Note".len(),
                "| New |\n| --- |\n\nNotesee [](agenda.md) here\n\nKeep _untouched_.\n",
            ),
            (
                "see".len(),
                "first\n\nsecond",
                1,
                "second".len(),
                "seefirst\n\nsecond [](agenda.md) here\n\nKeep _untouched_.\n",
            ),
            (
                "see".len(),
                "added ",
                0,
                "seeadded ".len(),
                "seeadded  [](agenda.md) here\n\nKeep _untouched_.\n",
            ),
        ] {
            let mut doc = Document::open(source);
            let caret = Caret { path: TextPath::top(0), at };
            assert!(doc.clone().table_paste_round_trips(&doc, &caret, clip), "at={at} clip={clip:?}");
            let end = doc.paste(&caret, clip);
            assert_eq!(end, Caret { path: TextPath::top(expected_end_block), at: expected_at }, "at={at} clip={clip:?}");
            let saved = doc.save();
            assert_eq!(saved, expected_saved, "at={at} clip={clip:?}");
            assert!(saved.contains("[](agenda.md)"), "saved={saved:?}");
            assert_eq!(Document::open(&saved).save(), saved);
        }

        // Pasting a table + blockquote keeps `[](agenda.md)` inside the carried quote.
        let quote_src = "see [](agenda.md) here\n";
        let mut qdoc = Document::open(quote_src);
        let qcaret = Caret { path: TextPath::top(0), at: "see".len() };
        let qclip = "| New |\n| --- |\n\n> quoted";
        assert!(qdoc.clone().table_paste_round_trips(&qdoc, &qcaret, qclip));
        let qend = qdoc.paste(&qcaret, qclip);
        assert_eq!(qend, Caret { path: TextPath { block: 2, steps: vec![Step::Quote(0)], cell: None }, at: "quoted".len() });
        let qsaved = qdoc.save();
        assert_eq!(qsaved, "see\n\n| New |\n| --- |\n\n> quoted [](agenda.md) here\n");
        assert_eq!(Document::open(&qsaved).save(), qsaved);

        // When an earlier edit prevents carrying the original slot into the merged block, refuse instead of dropping `[](agenda.md)`.
        let mut refuse_doc = Document::open(quote_src);
        refuse_doc.insert_text(&Caret { path: TextPath::top(0), at: "see  here".len() }, "!");
        let edited = refuse_doc.save();
        assert_eq!(edited, "see [](agenda.md) here!\n");
        let rcaret = Caret { path: TextPath::top(0), at: "see".len() };
        let rclip = "| New |\n| --- |\n\nNote";
        assert!(!refuse_doc.clone().table_paste_round_trips(&refuse_doc, &rcaret, rclip));
        assert_eq!(refuse_doc.paste(&rcaret, rclip), rcaret);
        assert_eq!(refuse_doc.save(), edited);
    }

    #[test]
    fn mixed_table_cell_paste_preserves_empty_label_link() {
        let cell_1_0 = TextPath { block: 0, steps: vec![], cell: Some((1, 0)) };
        for table in [
            "| A | B |\n| --- | --- |\n| [](agenda.md) | keep |\n| r2a | r2b |\n",
            "| A | B |\n| :--- | ---: |\n| [](agenda.md) | keep |\n| r2a | r2b |\n",
        ] {
            for (clip, expect_cell, expect_outro) in [
                ("intro\n\n| X |\n| --- |", "| [](agenda.md)intro |", false),
                ("| X |\n| --- |\n\noutro", "| [](agenda.md) |", true),
                ("intro\n\n| X |\n| --- |\n\noutro", "| [](agenda.md)intro |", true),
            ] {
                let mut doc = Document::open(table);
                let caret = Caret { path: cell_1_0.clone(), at: 0 };
                assert!(doc.clone().table_paste_round_trips(&doc, &caret, clip), "clip={clip:?}");
                let end = doc.paste(&caret, clip);
                assert!(end.path.cell.is_none(), "end={end:?}");
                let saved = doc.save();
                assert!(saved.contains(expect_cell), "saved={saved:?}");
                assert!(saved.contains("| keep |\n"), "saved={saved:?}");
                assert!(saved.contains("| r2a | r2b |\n"), "saved={saved:?}");
                if expect_outro {
                    assert!(saved.contains("\n\noutro\n\n"), "saved={saved:?}");
                }
                assert_eq!(Document::open(&saved).save(), saved);
            }
        }

        // Caret after the link keeps the retained prefix; caret before it refuses rather than dropping it.
        let src = "| A | B |\n| --- | --- |\n| see [](agenda.md) here | keep |\n";
        let clip = "intro\n\n| X |\n| --- |\n\noutro";
        let mut ok_doc = Document::open(src);
        let ok_caret = Caret { path: cell_1_0.clone(), at: "see  h".len() };
        assert!(ok_doc.clone().table_paste_round_trips(&ok_doc, &ok_caret, clip));
        ok_doc.paste(&ok_caret, clip);
        let ok_saved = ok_doc.save();
        assert!(ok_saved.contains("| see [](agenda.md) hintro |"), "ok_saved={ok_saved:?}");
        assert!(ok_saved.contains("\n\noutroere\n\n"), "ok_saved={ok_saved:?}");
        assert_eq!(Document::open(&ok_saved).save(), ok_saved);

        let mut refuse_doc = Document::open(src);
        let refuse_caret = Caret { path: cell_1_0, at: "see".len() };
        assert!(!refuse_doc.clone().table_paste_round_trips(&refuse_doc, &refuse_caret, clip));
        assert_eq!(refuse_doc.paste(&refuse_caret, clip), refuse_caret);
        assert_eq!(refuse_doc.save(), src);

        // A mixed cell paste whose active-cell head changes meaning on reopen must still be refused.
        let entity_src = "| A | B | C |\n| --- | --- | ---: |\n| Keep | &amp;copy;AlphaBeta | Tail |";
        let entity_caret = Caret { path: TextPath { cell: Some((1, 1)), ..TextPath::top(0) }, at: "&copy;Alpha".len() };
        let entity_clip = "| New |\n| --- |\n\nNote";
        let mut entity_doc = Document::open(entity_src);
        assert!(!entity_doc.clone().table_paste_round_trips(&entity_doc, &entity_caret, entity_clip));
        assert_eq!(entity_doc.paste(&entity_caret, entity_clip), entity_caret);
        assert_eq!(entity_doc.save(), entity_src);
    }

    #[test]
    fn mixed_cell_paste_into_crlf_table_keeps_crlf_with_multiple_rows_below() {
        let assert_all_crlf = |s: &str, ctx: &str| {
            let bytes = s.as_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                if b == b'\n' {
                    assert!(i > 0 && bytes[i - 1] == b'\r', "{ctx}: bare \\n at {i} in {s:?}");
                } else if b == b'\r' {
                    assert!(bytes.get(i + 1) == Some(&b'\n'), "{ctx}: bare \\r at {i} in {s:?}");
                }
            }
        };

        let two_rows_lf = "| A | B |\n| --- | --- |\n| r1a | r1b |\n| r2a | r2b |\n";
        let three_rows_lf = "| A | B |\n| --- | --- |\n| r1a | r1b |\n| r2a | r2b |\n| r3a | r3b |\n";

        for (rows_label, table_lf, has_row3) in [
            ("two-rows", two_rows_lf, false),
            ("three-rows", three_rows_lf, true),
        ] {
            let table_crlf = table_lf.replace('\n', "\r\n");
            let details_crlf = format!("<details open>\r\n<summary>S</summary>\r\n\r\n{table_crlf}\r\n</details>\r\n");
            for (kind, src, expect_crlf) in [
                ("top-crlf", table_crlf.as_str(), true),
                ("details-crlf", details_crlf.as_str(), true),
                ("top-lf", table_lf, false),
            ] {
                for col in [0usize, 1usize] {
                    for clip in ["| X |\n| --- |\n\nNote", "intro\n\n| X |\n| --- |\n\nNote"] {
                        let mut doc = Document::open(src);
                        let path = doc.places_in(0).into_iter().find(|p| p.cell == Some((0, col))).unwrap();
                        let caret = Caret { path, at: 1 };
                        let ctx = format!("{rows_label}/{kind}/col={col}/clip={clip:?}");
                        assert!(doc.clone().table_paste_round_trips(&doc, &caret, clip), "{ctx}");
                        let end = doc.paste(&caret, clip);
                        assert!(end.path.cell.is_none(), "{ctx}: end={end:?}");
                        let saved = doc.save();
                        if expect_crlf {
                            assert_all_crlf(&saved, &ctx);
                            assert!(saved.contains("| r1a | r1b |\r\n"), "{ctx}: {saved:?}");
                            assert!(saved.contains("| r2a | r2b |\r\n"), "{ctx}: {saved:?}");
                            if has_row3 {
                                assert!(saved.contains("| r3a | r3b |\r\n"), "{ctx}: {saved:?}");
                            }
                        } else {
                            assert!(!saved.contains('\r'), "{ctx}: {saved:?}");
                            assert!(saved.contains("| r1a | r1b |\n"), "{ctx}: {saved:?}");
                            assert!(saved.contains("| r2a | r2b |\n"), "{ctx}: {saved:?}");
                            if has_row3 {
                                assert!(saved.contains("| r3a | r3b |\n"), "{ctx}: {saved:?}");
                            }
                        }
                        assert_eq!(Document::open(&saved).save(), saved, "{ctx}: roundtrip");
                    }
                }
            }
        }
    }
}
