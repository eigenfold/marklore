//! Context-menu helpers in `marklore-core`: default-property template
//! expansion and merging (`src/properties.js`), front-matter insertion on
//! notes without properties (`src/rich/properties.js`), and heading/anchor
//! target resolution and file-link formatting (`desktop/slug.mjs`,
//! `src/backlinks.js`, `src/link-here.js`).

use std::collections::HashSet;
use std::path::Path;

use crate::doc::{Document, Entry};
use crate::edit::{Step, TextPath};
use crate::i18n::t;
use crate::model::{Block, Inline, RawKind, label_text, plain};
use crate::properties::{
    PropKind, WriteKind, field_lines, frontmatter_is_blank, is_yaml_number, read_properties,
    split_frontmatter_block, split_lines,
};
use crate::slug::{Slugger, for_each_heading, heading_slug, heading_text, walk_blocks};

/// Default template from `desktop/settings-schema.mjs::DEFAULT_TEMPLATE`.
pub const DEFAULT_PROPERTY_TEMPLATE: &str = "title: {title}\ncreated: {datetime}\ntags: []";

/// Local date/time stamp used for `{date}`, `{time}`, `{datetime}` template
/// expansion (`src/properties.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimestamp {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl LocalTimestamp {
    /// Current local wall-clock time without external date/time crates.
    pub fn now() -> Self {
        #[cfg(windows)]
        {
            #[repr(C)]
            struct SystemTime {
                w_year: u16,
                w_month: u16,
                w_day_of_week: u16,
                w_day: u16,
                w_hour: u16,
                w_minute: u16,
                w_second: u16,
                w_milliseconds: u16,
            }
            unsafe extern "system" {
                fn GetLocalTime(lp_system_time: *mut SystemTime);
            }
            let mut st = SystemTime {
                w_year: 0,
                w_month: 0,
                w_day_of_week: 0,
                w_day: 0,
                w_hour: 0,
                w_minute: 0,
                w_second: 0,
                w_milliseconds: 0,
            };
            unsafe { GetLocalTime(&mut st) };
            return Self {
                year: i32::from(st.w_year),
                month: u32::from(st.w_month),
                day: u32::from(st.w_day),
                hour: u32::from(st.w_hour),
                minute: u32::from(st.w_minute),
            };
        }
        #[cfg(unix)]
        {
            #[repr(C, align(8))]
            struct TmBuf {
                // POSIX `struct tm` begins with:
                // tm_sec, tm_min, tm_hour, tm_mday, tm_mon, tm_year (all c_int / i32).
                fields: [i32; 32],
            }
            unsafe extern "C" {
                fn time(tloc: *mut i64) -> i64;
                fn localtime_r(timep: *const i64, result: *mut TmBuf) -> *mut TmBuf;
            }
            let mut t: i64 = 0;
            let mut tm = TmBuf { fields: [0; 32] };
            unsafe {
                time(&mut t);
                if !localtime_r(&t, &mut tm).is_null() {
                    return Self {
                        year: tm.fields[5] + 1900,
                        month: (tm.fields[4] + 1) as u32,
                        day: tm.fields[3] as u32,
                        hour: tm.fields[2] as u32,
                        minute: tm.fields[1] as u32,
                    };
                }
            }
        }
        #[allow(unreachable_code)]
        Self {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
        }
    }

    /// Parses `"YYYY-MM-DD HH:MM"` (or `"YYYY-MM-DDTHH:MM"`), used by scripts/tests.
    pub fn parse_datetime(s: &str) -> Option<Self> {
        let s = s.trim();
        let b = s.as_bytes();
        if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || (b[10] != b' ' && b[10] != b'T') || b[13] != b':' {
            return None;
        }
        Some(Self {
            year: s[0..4].parse().ok()?,
            month: s[5..7].parse().ok()?,
            day: s[8..10].parse().ok()?,
            hour: s[11..13].parse().ok()?,
            minute: s[14..16].parse().ok()?,
        })
    }

    pub fn date_string(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn time_string(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn datetime_string(self) -> String {
        format!("{} {}", self.date_string(), self.time_string())
    }
}

/// Expands `{title}`, `{date}`, `{time}`, `{datetime}` placeholders in a single pass
/// (`src/properties.js::expandTemplate`), so placeholders inside `title` are not re-expanded.
pub fn expand_template(value: &str, title: &str, now: LocalTimestamp) -> String {
    let date = now.date_string();
    let time = now.time_string();
    let datetime = now.datetime_string();
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(pos) = rest.find('{') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("{title}") {
            out.push_str(title);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{date}") {
            out.push_str(&date);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{time}") {
            out.push_str(&time);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{datetime}") {
            out.push_str(&datetime);
            rest = after;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Builds a new note's initial text from `template` (empty if the template
/// yields no properties), ending with a blank line below the front matter
/// (`src/properties.js::templateNote`).
pub fn template_note(template: &str, title: &str, now: LocalTimestamp) -> String {
    let yaml = merge_template("", template, title, now);
    if yaml.is_empty() {
        String::new()
    } else {
        format!("---\n{yaml}\n---\n\n")
    }
}

/// Adds template properties whose keys (case-insensitive) are absent from `yaml`,
/// leaving existing properties untouched (`src/properties.js::mergeTemplate`).
pub fn merge_template(yaml: &str, template: &str, title: &str, now: LocalTimestamp) -> String {
    let mut have: HashSet<String> = read_properties(yaml)
        .into_iter()
        .map(|f| f.key.to_ascii_lowercase())
        .collect();
    let source = split_lines(template);
    let mut added: Vec<String> = Vec::new();
    for f in read_properties(template) {
        let key = f.key.to_ascii_lowercase();
        if !have.insert(key) {
            continue;
        }
        match f.kind {
            PropKind::List => {
                let items: Vec<String> = f
                    .items
                    .iter()
                    .map(|item| expand_template(item, title, now))
                    .collect();
                added.extend(field_lines(&f.key, WriteKind::List, &items.join(", "), f.block));
            }
            PropKind::Bool => {
                added.extend(field_lines(&f.key, WriteKind::Bool, &f.raw, false));
            }
            PropKind::Complex if expand_template(&f.text, title, now) == f.text => {
                for line in &source[f.start..f.end] {
                    added.push((*line).to_string());
                }
            }
            _ if is_yaml_number(&f.raw) => {
                added.extend(field_lines(&f.key, WriteKind::Number, &f.raw, false));
            }
            _ => {
                let filled = expand_template(&f.text, title, now);
                added.extend(field_lines(&f.key, WriteKind::Text, filled.trim(), false));
            }
        }
    }
    if added.is_empty() {
        return yaml.to_string();
    }
    let mut lines: Vec<String> = if yaml.is_empty() {
        Vec::new()
    } else {
        split_lines(yaml).into_iter().map(String::from).collect()
    };
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.extend(added);
    lines.join("\n")
}

/// Fast check matching `mergeTemplate(yaml, template, ...) !== yaml`: true when
/// at least one property key in `template` is not yet present in `yaml`.
pub fn template_has_additions(yaml: &str, template: &str) -> bool {
    let have: HashSet<String> = read_properties(yaml)
        .into_iter()
        .map(|f| f.key.to_ascii_lowercase())
        .collect();
    read_properties(template)
        .into_iter()
        .any(|f| !have.contains(&f.key.to_ascii_lowercase()))
}

impl Document {
    /// Whether block 0 is YAML front matter (`RawKind::FrontMatter`).
    pub fn has_frontmatter(&self) -> bool {
        matches!(
            self.blocks.first().map(|e| &e.block),
            Some(Block::Raw { kind: RawKind::FrontMatter, .. })
        )
    }

    /// YAML body of block 0 when the note starts with front matter.
    pub fn frontmatter_yaml(&self) -> Option<&str> {
        match self.blocks.first().map(|e| &e.block) {
            Some(Block::Raw { source, kind: RawKind::FrontMatter }) => {
                Some(split_frontmatter_block(source).yaml)
            }
            _ => None,
        }
    }

    /// Inserts a front-matter block at index 0 when the note does not have one
    /// (`src/rich/properties.js::setFrontMatter`).
    pub fn insert_frontmatter(&mut self, yaml: &str) -> bool {
        if self.has_frontmatter() {
            return false;
        }
        let body = yaml.trim_end_matches('\n');
        let source = if body.is_empty() {
            "---\n---".to_string()
        } else {
            format!("---\n{body}\n---")
        };
        self.blocks.insert(
            0,
            Entry {
                block: Block::Raw {
                    source,
                    kind: RawKind::FrontMatter,
                },
                origin: None,
            },
        );
        true
    }

    /// Whether editing left nothing in the front-matter block: no property and
    /// no other line. One that was read blank does not count.
    pub fn frontmatter_emptied(&self) -> bool {
        self.blocks.first().is_some_and(|e| {
            matches!(&e.block, Block::Raw { source, kind: RawKind::FrontMatter } if frontmatter_is_blank(source))
                && e.origin.and_then(|k| self.slot_node(k)) != Some(&e.block)
        })
    }

    /// Takes the front-matter block away. A note that held nothing else keeps
    /// one empty paragraph.
    pub fn remove_frontmatter(&mut self) -> bool {
        if !self.has_frontmatter() {
            return false;
        }
        self.blocks.remove(0);
        if self.blocks.is_empty() {
            self.blocks.push(Entry { block: Block::empty_paragraph(), origin: None });
        }
        true
    }
}

// ---- Heading & explicit anchor targets ("复制指向这里的链接") ----

/// Target resolved for "复制指向这里的链接" at a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorTarget {
    pub id: String,
    pub label: String,
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_anchor_attr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("<a"))
        || !trimmed[2..].chars().next().is_some_and(char::is_whitespace)
    {
        return None;
    }
    // Check that the tag body (if closed) has no visible text content.
    let attrs_src = if let Some(gt) = crate::rawview::find_tag_end(trimmed, 2) {
        let after = trimmed[gt + 1..].trim();
        if !after.is_empty() && !after.eq_ignore_ascii_case("</a>") {
            return None;
        }
        &trimmed[2..gt]
    } else {
        &trimmed[2..]
    };
    crate::rawview::anchor_attr_value(attrs_src).map(str::to_string)
}

fn find_inline_anchor(inlines: &[Inline]) -> Option<String> {
    for (i, item) in inlines.iter().enumerate() {
        if let Inline::Raw { source } = item {
            if let Some(id) = extract_anchor_attr(source) {
                // Ensure `<a id="x">` followed by `Inline::Raw { "</a>" }` has no text in between,
                // or is self-closed `<a id="x"></a>`.
                let trimmed = source.trim();
                let closed_self = trimmed.to_ascii_lowercase().ends_with("</a>");
                let closed_next = inlines
                    .get(i + 1)
                    .is_some_and(|n| matches!(n, Inline::Raw { source: s } if s.trim().eq_ignore_ascii_case("</a>")));
                if closed_self || closed_next || !trimmed.ends_with('>') {
                    return Some(id);
                }
                // Check if only empty text sits before </a>
                let next_empty = matches!(
                    (inlines.get(i + 1), inlines.get(i + 2)),
                    (Some(Inline::Text { text, .. }), Some(Inline::Raw { source: s }))
                        if text.trim().is_empty() && s.trim().eq_ignore_ascii_case("</a>")
                );
                if next_empty {
                    return Some(id);
                }
            }
        }
    }
    None
}

pub(crate) fn anchor_only_block_id(block: &Block) -> Option<String> {
    match block {
        Block::Raw { source, kind: RawKind::Html | RawKind::Other } => extract_anchor_attr(source),
        Block::Paragraph(inlines) => {
            let mut found = None;
            for item in inlines {
                match item {
                    Inline::Raw { source } => {
                        if found.is_none() {
                            if let Some(id) = extract_anchor_attr(source) {
                                found = Some(id);
                                continue;
                            }
                        }
                        if source.trim().eq_ignore_ascii_case("</a>") {
                            continue;
                        }
                        return None;
                    }
                    Inline::Text { text, .. } if text.trim().is_empty() => {}
                    _ => return None,
                }
            }
            found
        }
        _ => None,
    }
}

pub(crate) fn block_explicit_anchor(block: &Block) -> Option<String> {
    match block {
        Block::Paragraph(inlines) => find_inline_anchor(inlines),
        Block::Raw { source, kind: RawKind::Html | RawKind::Other } => extract_anchor_attr(source),
        Block::Quote(children) => children.first().and_then(block_explicit_anchor),
        _ => None,
    }
}

/// Collapses whitespace, strips trailing punctuation, and truncates to 40 chars
/// (`38 + "…"`), matching `src/backlinks.js::blockLabel`.
pub fn format_block_label(raw: &str) -> String {
    let collapsed = collapse_ws(raw);
    let trimmed = collapsed.trim_end_matches(|c: char| {
        matches!(c, '。' | '．' | '.' | ':' | '：' | '，' | ',' | '；' | ';')
    });
    if trimmed.chars().count() > 40 {
        let prefix: String = trimmed.chars().take(38).collect();
        format!("{prefix}…")
    } else {
        trimmed.to_string()
    }
}

/// Returns the display-math TeX source when `block` (or its leading nested
/// child) renders as a standalone `Block::MathDisplay`.
pub fn block_display_math(block: &Block) -> Option<&str> {
    match block {
        Block::MathDisplay { tex } => Some(tex.as_str()),
        Block::Quote(children) | Block::Details { children, .. } => {
            children.first().and_then(block_display_math)
        }
        Block::Columns(cols) => cols
            .iter()
            .flat_map(|c| c.blocks.iter())
            .find_map(block_display_math),
        Block::List { items, .. } => items
            .first()
            .and_then(|it| it.blocks.first())
            .and_then(block_display_math),
        _ => None,
    }
}

/// Port of `src/backlinks.js::blockLabel`, on the text the block reads as once
/// rendered: a heading's whole text; otherwise the bold lead if the paragraph
/// begins with strong text, else the whole text, whitespace collapsed,
/// trailing punctuation stripped, at most 40 chars (`38 + "…"`).
pub fn block_display_label(block: &Block) -> String {
    let raw = match block {
        Block::Heading { content, .. } => return label_text(content),
        Block::Paragraph(inlines) => strong_lead(inlines).unwrap_or_else(|| label_text(inlines)),
        Block::Quote(children) | Block::Details { children, .. } => children
            .first()
            .map(block_display_label)
            .unwrap_or_default(),
        Block::Columns(cols) => cols
            .iter()
            .flat_map(|c| c.blocks.iter())
            .map(block_display_label)
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        Block::MathDisplay { tex } => tex.clone(),
        Block::Raw { source, kind } => raw_text(*kind, source),
        Block::List { items, .. } => items
            .first()
            .and_then(|it| it.blocks.first())
            .map(block_display_label)
            .unwrap_or_default(),
    };
    format_block_label(&raw)
}

fn block_label(block: &Block) -> String {
    let clean = block_display_label(block).replace(['[', ']'], "");
    if clean.chars().count() > 40 {
        let prefix: String = clean.chars().take(38).collect();
        format!("{prefix}…")
    } else {
        clean
    }
}

/// A raw block's rendered text in reading order (DOM `textContent`): table
/// cells, code, HTML text without tags, a quote's or column's blocks.
fn raw_text(kind: RawKind, source: &str) -> String {
    use crate::rawview::{HtmlBlock, HtmlInline, RawView};
    fn html(blocks: &[HtmlBlock], out: &mut Vec<String>) {
        for b in blocks {
            match b {
                HtmlBlock::Flow(runs) => out.push(
                    runs.iter()
                        .filter_map(|r| match r {
                            HtmlInline::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect(),
                ),
                HtmlBlock::Aligned { blocks, .. } => html(blocks, out),
                HtmlBlock::Details { summary, body, .. } => {
                    html(&[HtmlBlock::Flow(summary.clone())], out);
                    html(body, out);
                }
                HtmlBlock::Blocks(inner) => out.extend(inner.iter().map(block_display_label)),
                HtmlBlock::CommentOnly => {}
            }
        }
    }
    let mut out = Vec::new();
    match crate::rawview::parse(kind, source) {
        RawView::Table(t) => out.extend(t.header.iter().chain(t.rows.iter().flatten()).map(|c| label_text(c))),
        RawView::Quote(blocks) => out.extend(blocks.first().map(block_display_label)),
        RawView::Columns(cols) => out.extend(cols.iter().flat_map(|(_, b)| b).map(block_display_label)),
        RawView::Code { code, .. } => out.push(code),
        RawView::Html(blocks) => html(&blocks, &mut out),
        RawView::Rule | RawView::FrontMatter(_) => {}
        RawView::Fallback => out.push(source.to_string()),
    }
    out.join(" ")
}

fn strong_lead(inlines: &[Inline]) -> Option<String> {
    let mut started = false;
    let mut lead = String::new();
    for i in inlines {
        match i {
            Inline::Raw { source }
                if extract_anchor_attr(source).is_some()
                    || source.trim().eq_ignore_ascii_case("</a>") =>
            {
                continue;
            }
            Inline::Text { text, .. } if !started && text.trim().is_empty() => continue,
            Inline::Text { text, marks } if marks.strong => {
                started = true;
                lead.push_str(text);
            }
            Inline::Code { text, marks } if marks.strong => {
                started = true;
                lead.push_str(text);
            }
            _ => break,
        }
    }
    if started && !lead.trim().is_empty() {
        Some(lead)
    } else {
        None
    }
}


/// Where `<a id="..."></a>` is placed for an unanchored block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorPlacement {
    /// Standalone anchor-only paragraph inserted immediately before `TextPath`.
    Before(TextPath),
    /// Inline anchor inserted at the start of a list item's first paragraph.
    InlineStart(TextPath),
}

/// Target resolved for "复制指向这里的链接" at any targetable block
/// (matching `src/link-here.js::locateRich` / `locate`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorSpot {
    pub id: Option<String>,
    pub label: String,
    pub insert: Option<AnchorPlacement>,
}

/// Structural effect of inserting an anchor into a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorInsertEffect {
    TopBlockInserted { at: usize },
    InBlock { block: usize, inline_start: Option<TextPath> },
}

pub const ANCHOR_ID_MAX_CHARS: usize = 60;

fn resolve_heading_anchor(doc: &Document, target: &TextPath) -> Option<AnchorTarget> {
    let mut slugger = Slugger::default();
    for_each_heading(doc, |path, _, content, _| {
        let raw = heading_text(content);
        let id = slugger.next(&raw);
        (path == target).then(|| {
            let label = collapse_ws(&raw).replace(['[', ']'], "");
            let label =
                if label.is_empty() { collapse_ws(&plain(content)).replace(['[', ']'], "") } else { label };
            AnchorTarget { id, label }
        })
    })
}

fn preceding_anchor_id(doc: &Document, path: &TextPath) -> Option<String> {
    let prev_path = match path.steps.last() {
        None if path.block > 0 => return anchor_only_block_id(&doc.blocks[path.block - 1].block),
        Some(&Step::Quote(ci)) if ci > 0 => {
            let mut p = path.clone();
            *p.steps.last_mut().unwrap() = Step::Quote(ci - 1);
            p
        }
        Some(&Step::List(ii, ci)) if ci > 0 => {
            let mut p = path.clone();
            *p.steps.last_mut().unwrap() = Step::List(ii, ci - 1);
            p
        }
        Some(&Step::Details(ci)) if ci > 1 => {
            let mut p = path.clone();
            *p.steps.last_mut().unwrap() = Step::Details(ci - 1);
            p
        }
        Some(&Step::Column(col, ci)) if ci > 0 => {
            let mut p = path.clone();
            *p.steps.last_mut().unwrap() = Step::Column(col, ci - 1);
            p
        }
        _ => return None,
    };
    doc.node(&prev_path).and_then(anchor_only_block_id)
}

fn non_anchor_label(blocks: &[Block]) -> String {
    blocks
        .iter()
        .find(|b| anchor_only_block_id(b).is_none())
        .map(block_label)
        .unwrap_or_default()
}

/// Resolves `复制指向这里的链接` on any targetable block (heading, paragraph,
/// bold-lead paragraph, list item, quote, code block, display math, `<details>`,
/// or HTML block), returning either an existing `id` or where to insert one.
pub fn anchor_spot_at_block(doc: &Document, path: &TextPath) -> Option<AnchorSpot> {
    if path.cell.is_some() {
        return None;
    }
    let bare = TextPath { cell: None, ..path.clone() };
    let mut chain: Vec<(TextPath, &Block)> = Vec::with_capacity(bare.steps.len() + 1);
    let mut cur_path = TextPath::top(bare.block);
    let mut cur_block = &doc.blocks.get(bare.block)?.block;
    chain.push((cur_path.clone(), cur_block));
    for &step in &bare.steps {
        cur_path.steps.push(step);
        cur_block = crate::edit::block_at(cur_block, &[step])?;
        chain.push((cur_path.clone(), cur_block));
    }
    let leaf = chain.last()?.1;
    if matches!(
        leaf,
        Block::Raw {
            kind: RawKind::FrontMatter | RawKind::Rule,
            ..
        }
    ) || anchor_only_block_id(leaf).is_some()
    {
        return None;
    }

    let mut outer_quote: Option<(&TextPath, &Block)> = None;
    for d in (0..chain.len()).rev() {
        let (ref p_d, b_d) = chain[d];
        match b_d {
            Block::Heading { .. } => {
                let target = resolve_heading_anchor(doc, p_d)?;
                return Some(AnchorSpot {
                    id: Some(target.id),
                    label: target.label,
                    insert: None,
                });
            }
            Block::Quote(_) => outer_quote = Some((p_d, b_d)),
            Block::Details { .. } => break,
            _ => {}
        }
        if d > 0
            && let Block::List { items, .. } = chain[d - 1].1
            && let Some(&Step::List(item_ix, _)) = p_d.steps.last()
        {
            let item = items.get(item_ix)?;
            let first = item.blocks.first()?;
            let mut first_path = chain[d - 1].0.clone();
            first_path.steps.push(Step::List(item_ix, 0));
            return match first {
                Block::Paragraph(inlines) => {
                    let id = find_inline_anchor(inlines);
                    let mut label = block_label(first);
                    if label.is_empty() && item.blocks.len() > 1 {
                        label = block_label(&item.blocks[1]);
                    }
                    if id.is_none() && label.is_empty() {
                        return None;
                    }
                    let insert = id.is_none().then(|| AnchorPlacement::InlineStart(first_path));
                    Some(AnchorSpot { id, label, insert })
                }
                _ if anchor_only_block_id(first).is_some() => {
                    let id = anchor_only_block_id(first);
                    let label = non_anchor_label(&item.blocks);
                    Some(AnchorSpot { id, label, insert: None })
                }
                _ => {
                    let label = block_label(first);
                    Some(AnchorSpot {
                        id: None,
                        label,
                        insert: Some(AnchorPlacement::Before(first_path)),
                    })
                }
            };
        }
    }

    if let Some((q_path, q_block)) = outer_quote {
        let Block::Quote(children) = q_block else {
            return None;
        };
        let id = children
            .first()
            .and_then(|c| match c {
                Block::Paragraph(inl) => find_inline_anchor(inl),
                _ => None,
            })
            .or_else(|| preceding_anchor_id(doc, q_path));
        let label = non_anchor_label(children);
        let insert = id.is_none().then(|| AnchorPlacement::Before(q_path.clone()));
        return Some(AnchorSpot { id, label, insert });
    }

    for d in (0..chain.len()).rev() {
        let (ref p_d, b_d) = chain[d];
        if d > 0
            && matches!(chain[d - 1].1, Block::Details { .. })
            && p_d.steps.last() == Some(&Step::Details(0))
        {
            continue;
        }
        match b_d {
            Block::Paragraph(inlines) => {
                if anchor_only_block_id(b_d).is_some() {
                    return None;
                }
                let label = block_label(b_d);
                if label.is_empty() {
                    return None;
                }
                let id = find_inline_anchor(inlines).or_else(|| preceding_anchor_id(doc, p_d));
                let insert = id.is_none().then(|| AnchorPlacement::Before(p_d.clone()));
                return Some(AnchorSpot { id, label, insert });
            }
            Block::Details { .. } | Block::MathDisplay { .. } => {
                let id = preceding_anchor_id(doc, p_d);
                let label = block_label(b_d);
                let insert = id.is_none().then(|| AnchorPlacement::Before(p_d.clone()));
                return Some(AnchorSpot { id, label, insert });
            }
            Block::Raw { kind, .. } if !matches!(kind, RawKind::FrontMatter | RawKind::Rule) => {
                if anchor_only_block_id(b_d).is_some() {
                    return None;
                }
                let id = block_explicit_anchor(b_d).or_else(|| preceding_anchor_id(doc, p_d));
                let label = block_label(b_d);
                let insert = id.is_none().then(|| AnchorPlacement::Before(p_d.clone()));
                return Some(AnchorSpot { id, label, insert });
            }
            _ => {}
        }
    }
    None
}

fn collect_inline_anchor_ids(inlines: &[Inline], taken: &mut HashSet<String>) {
    for item in inlines {
        match item {
            Inline::Raw { source } => {
                if let Some(id) = extract_anchor_attr(source) {
                    taken.insert(id);
                }
            }
            Inline::Link { children, .. } | Inline::Html { children, .. } => {
                collect_inline_anchor_ids(children, taken);
            }
            _ => {}
        }
    }
}

/// Collects all heading slugs and explicit `<a id|name=...>` anchors in `doc`
/// (`src/link-here.js::collectRichIds`).
pub fn collect_taken_anchor_ids(doc: &Document) -> HashSet<String> {
    let mut slugger = Slugger::default();
    let mut taken = HashSet::new();
    walk_blocks(doc, |_, block, _| {
        match block {
            Block::Heading { content, .. } => {
                taken.insert(slugger.next(&heading_text(content)));
                collect_inline_anchor_ids(content, &mut taken);
            }
            Block::Paragraph(inlines) => collect_inline_anchor_ids(inlines, &mut taken),
            Block::Raw { source, kind: RawKind::Html | RawKind::Other } => {
                if let Some(id) = extract_anchor_attr(source) {
                    taken.insert(id);
                }
            }
            _ => {}
        }
        None::<()>
    });
    taken
}

/// Returns `true` if `id` already exists in the note (`taken` or `id="..."` in `note_text`).
pub fn is_anchor_id_taken(id: &str, taken: &HashSet<String>, note_text: &str) -> bool {
    !id.is_empty() && (taken.contains(id) || note_text.contains(&format!("id=\"{id}\"")))
}

/// Suggests a unique anchor id from `label` (`src/link-here.js::suggestId`).
pub fn suggest_anchor_id(label: &str, taken: &HashSet<String>, note_text: &str) -> String {
    let replaced: String = label
        .chars()
        .map(|c| {
            if matches!(
                c,
                '（' | '）'
                    | '('
                    | ')'
                    | '【'
                    | '】'
                    | '['
                    | ']'
                    | '、'
                    | '，'
                    | ','
                    | '。'
                    | '.'
                    | ':'
                    | '：'
                    | ';'
                    | '；'
                    | '!'
                    | '?'
                    | '！'
                    | '？'
                    | '\''
                    | '"'
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
            ) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let slug = heading_slug(&replaced);
    let base: String = slug.chars().take(48).collect();
    let base = if base.is_empty() { "section".to_string() } else { base };
    let mut id = base.clone();
    let mut n = 2usize;
    while is_anchor_id_taken(&id, taken, note_text) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Validates and trims an anchor id entered by the user (`src/link-here.js::ask`).
pub fn validate_anchor_id(
    raw: &str,
    taken: &HashSet<String>,
    note_text: &str,
) -> Result<String, &'static str> {
    let value = raw.trim();
    let valid_chars = !value.is_empty()
        && value.chars().count() <= ANCHOR_ID_MAX_CHARS
        && value.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    if valid_chars && is_anchor_id_taken(value, taken, note_text) {
        return Err(t("这个名称已被本笔记使用"));
    }
    if !valid_chars {
        return Err(t("名称只能包含文字、数字、- 和 _"));
    }
    Ok(value.to_string())
}

fn anchor_inlines(id: &str) -> [Inline; 2] {
    [
        Inline::Raw { source: format!("<a id=\"{id}\">") },
        Inline::Raw { source: "</a>".to_string() },
    ]
}

fn anchor_only_block(id: &str) -> Block {
    Block::Paragraph(anchor_inlines(id).into())
}

impl Document {
    /// Inserts `<a id="..."></a>` at `placement` without disturbing unrelated blocks.
    pub fn insert_anchor(&mut self, placement: &AnchorPlacement, id: &str) -> Option<AnchorInsertEffect> {
        match placement {
            AnchorPlacement::Before(path) => {
                if path.cell.is_some() {
                    return None;
                }
                if path.steps.is_empty() {
                    if path.block >= self.blocks.len() {
                        return None;
                    }
                    self.blocks.insert(
                        path.block,
                        Entry { block: anchor_only_block(id), origin: None },
                    );
                    return Some(AnchorInsertEffect::TopBlockInserted { at: path.block });
                }
                let parent_path = TextPath {
                    block: path.block,
                    steps: path.steps[..path.steps.len() - 1].to_vec(),
                    cell: None,
                };
                let last_step = *path.steps.last()?;
                let parent = self.node_mut(&parent_path)?;
                match (parent, last_step) {
                    (Block::Quote(children), Step::Quote(ci)) if ci <= children.len() => {
                        children.insert(ci, anchor_only_block(id));
                    }
                    (Block::Details { children, .. }, Step::Details(ci))
                        if ci >= 1 && ci <= children.len() =>
                    {
                        children.insert(ci, anchor_only_block(id));
                    }
                    (Block::List { items, .. }, Step::List(ii, ci)) => {
                        let item = items.get_mut(ii)?;
                        if ci > item.blocks.len() {
                            return None;
                        }
                        item.blocks.insert(ci, anchor_only_block(id));
                    }
                    (Block::Columns(cols), Step::Column(col_ix, ci)) => {
                        let col = cols.get_mut(col_ix)?;
                        if ci > col.blocks.len() {
                            return None;
                        }
                        col.blocks.insert(ci, anchor_only_block(id));
                    }
                    _ => return None,
                }
                Some(AnchorInsertEffect::InBlock { block: path.block, inline_start: None })
            }
            AnchorPlacement::InlineStart(path) => {
                if path.cell.is_some() {
                    return None;
                }
                let Block::Paragraph(inlines) = self.node_mut(path)? else {
                    return None;
                };
                inlines.splice(0..0, anchor_inlines(id));
                Some(AnchorInsertEffect::InBlock {
                    block: path.block,
                    inline_start: Some(path.clone()),
                })
            }
        }
    }
}

/// Resolves the anchor target (`id`, `label`) at `path` if `path` is a heading
/// or an anchored block (matching Electron's `link-here.js::locate`).
pub fn anchor_at_block(doc: &Document, path: &TextPath) -> Option<AnchorTarget> {
    let bare = TextPath { cell: None, ..path.clone() };
    let node = doc.node(&bare)?;
    if matches!(node, Block::Heading { .. }) {
        return resolve_heading_anchor(doc, &bare);
    }
    if matches!(
        node,
        Block::Raw {
            kind: RawKind::FrontMatter | RawKind::Rule,
            ..
        }
    ) {
        return None;
    }
    // Never target an anchor-only block itself.
    if anchor_only_block_id(node).is_some() {
        return None;
    }

    // 1. Explicit inline anchor inside this block.
    let mut anchor_id = block_explicit_anchor(node);

    // 2. Immediately preceding anchor-only block in the same container (or
    //    before a top-level blockquote when clicking its first child).
    if anchor_id.is_none() {
        anchor_id = preceding_anchor_id(doc, &bare).or_else(|| match bare.steps.last() {
            Some(&Step::Quote(0)) if bare.steps.len() == 1 && bare.block > 0 => {
                anchor_only_block_id(&doc.blocks[bare.block - 1].block)
            }
            _ => None,
        });
    }

    let id = anchor_id?;
    let label = block_label(node);
    if label.is_empty() {
        return None;
    }
    Some(AnchorTarget { id, label })
}

fn push_pct_upper(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(byte >> 4) as usize] as char);
    out.push(HEX[(byte & 0x0F) as usize] as char);
}

/// Port of JavaScript's `encodeURI` (RFC 2396 unescaped + reserved + `#`).
pub fn js_encode_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b';' | b','
                    | b'/'
                    | b'?'
                    | b':'
                    | b'@'
                    | b'&'
                    | b'='
                    | b'+'
                    | b'$'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'\''
                    | b'('
                    | b')'
                    | b'#'
            );
        if keep {
            out.push(b as char);
        } else {
            push_pct_upper(&mut out, b);
        }
    }
    out
}

/// Port of JavaScript's `encodeURIComponent`.
pub fn js_encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            push_pct_upper(&mut out, b);
        }
    }
    out
}

/// Formats `[label](file:///...#id)` exactly as `src/link-here.js::fileUrl` + `copy`.
pub fn format_file_anchor_link(path: &Path, target: &AnchorTarget) -> String {
    let clean = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    let normalized = clean.replace('\\', "/");
    let stripped = normalized.trim_start_matches('/');
    let raw_url = format!("file:///{stripped}");
    let encoded_url = js_encode_uri(&raw_url)
        .replace('(', "%28")
        .replace(')', "%29");
    let encoded_id = js_encode_uri_component(&target.id);
    let clean_label = target.label.replace(['[', ']'], "");
    if target.id.is_empty() {
        format!("[{clean_label}]({encoded_url})")
    } else {
        format!("[{clean_label}]({encoded_url}#{encoded_id})")
    }
}

/// Port of `src/link-here.js::relativePath`: relative `/` path from `from_folder`
/// to `to` (case-insensitive segment comparison, either separator).
pub fn relative_path(from_folder: &str, to: &str) -> Option<String> {
    let split = |p: &str| -> Vec<String> {
        p.replace('\\', "/")
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let from = split(from_folder);
    let target = split(to);
    if from.is_empty()
        || target.is_empty()
        || from[0].to_lowercase() != target[0].to_lowercase()
    {
        return None;
    }
    let mut common = 0usize;
    while common < from.len()
        && common < target.len() - 1
        && from[common].to_lowercase() == target[common].to_lowercase()
    {
        common += 1;
    }
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    for seg in &target[common..] {
        parts.push(seg.as_str());
    }
    Some(parts.join("/"))
}

fn is_windows_drive(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn normalize_file_url_path(raw_path: &str) -> Option<String> {
    let after_scheme = raw_path.strip_prefix("file://")?;
    if !after_scheme.starts_with('/') {
        return None;
    }
    let replaced = after_scheme.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if segs.len() > 1 || (segs.len() == 1 && !is_windows_drive(segs[0])) {
                segs.pop();
            }
        } else {
            segs.push(seg);
        }
    }
    Some(format!("/{}", segs.join("/")))
}

fn encode_url_fragment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 1);
    out.push('#');
    for &b in raw.as_bytes() {
        if b < 0x20 || b > 0x7E || matches!(b, b' ' | b'"' | b'<' | b'>' | b'`') {
            push_pct_upper(&mut out, b);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Port of `src/link-here.js::pastedLink`: rewrites a single pasted
/// `[label](file:///...)` note link relative to `current_path` (`#anchor`
/// within the same note). Leaves all other text untouched (`None`).
pub fn pasted_link(text: &str, current_path: &Path) -> Option<String> {
    let current = crate::paths::strip_verbatim_prefix(&current_path.to_string_lossy());
    if current.is_empty() {
        return None;
    }
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('[')?;
    let (label, after_bracket) = rest.split_once(']')?;
    if label.contains('\n') {
        return None;
    }
    let url = after_bracket.strip_prefix('(')?.strip_suffix(')')?;
    if !url.starts_with("file:///")
        || url.len() <= "file:///".len()
        || url.chars().any(|c| c == ')' || c.is_whitespace())
    {
        return None;
    }
    let (before_hash, hash) = match url.split_once('#') {
        Some((before, frag)) if !frag.is_empty() => (before, encode_url_fragment(frag)),
        Some((before, _)) => (before, String::new()),
        None => (url, String::new()),
    };
    let raw_path = before_hash.split_once('?').map_or(before_hash, |(p, _)| p);
    let norm_path = normalize_file_url_path(raw_path)?;
    let decoded = crate::backlinks::percent_decode(&norm_path).ok()?;
    let target = match decoded.as_bytes() {
        [b'/', d, b':', ..] if d.is_ascii_alphabetic() => &decoded[1..],
        _ => decoded.as_str(),
    };
    if !crate::imginsert::is_markdown_path(Path::new(target)) {
        return None;
    }
    let same = target.replace('\\', "/").to_lowercase() == current.replace('\\', "/").to_lowercase();
    let rel = if same {
        String::new()
    } else {
        let folder = match current.rfind(['/', '\\']) {
            Some(idx) => &current[..idx],
            None => current.as_str(),
        };
        relative_path(folder, target)?
    };
    let href = format!("{}{hash}", crate::backlinks::encode_link_path(&rel));
    Some(format!("[{label}]({href})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_template_expands_and_skips_existing_case_insensitively() {
        let now = LocalTimestamp {
            year: 2026,
            month: 11,
            day: 26,
            hour: 9,
            minute: 5,
        };
        assert_eq!(
            merge_template("", DEFAULT_PROPERTY_TEMPLATE, "My Note: Part 1", now),
            "title: \"My Note: Part 1\"\ncreated: 2026-11-26 09:05\ntags: []"
        );
        assert_eq!(
            merge_template("Title: Keep Me\nauthor: Alice\n", DEFAULT_PROPERTY_TEMPLATE, "New", now),
            "Title: Keep Me\nauthor: Alice\ncreated: 2026-11-26 09:05\ntags: []"
        );
        assert!(!template_has_additions(
            "title: A\nCREATED: 2026-01-01\ntags: [x]",
            DEFAULT_PROPERTY_TEMPLATE
        ));
        assert!(template_has_additions("author: Alice", DEFAULT_PROPERTY_TEMPLATE));
    }

    #[test]
    fn expand_template_single_pass_and_template_note_match_electron() {
        let now = LocalTimestamp {
            year: 2026,
            month: 3,
            day: 14,
            hour: 9,
            minute: 5,
        };
        assert_eq!(
            expand_template("{title} {date} {time} {datetime} {other}", "周会", now),
            "周会 2026-03-14 09:05 2026-03-14 09:05 {other}"
        );
        // Single-pass: placeholders and $ signs inside title are left verbatim.
        assert_eq!(
            expand_template("{title} on {date}", "a {date} $& $1 b", now),
            "a {date} $& $1 b on 2026-03-14"
        );
        assert_eq!(
            template_note(DEFAULT_PROPERTY_TEMPLATE, "周会: 第 3 次", now),
            "---\ntitle: \"周会: 第 3 次\"\ncreated: 2026-03-14 09:05\ntags: []\n---\n\n"
        );
        // Untitled note: title waits empty; bool, number, and list items expand properly.
        assert_eq!(
            template_note(
                "title: {title}\ndraft: true\nweight: 3\ntags: [a, \"{date}\"]",
                "",
                now
            ),
            "---\ntitle:\ndraft: true\nweight: 3\ntags: [a, 2026-03-14]\n---\n\n"
        );
        assert_eq!(template_note("", "Note", now), "");
        assert_eq!(template_note("just words", "Note", now), "");
    }

    #[test]
    fn insert_frontmatter_writes_expected_markdown() {
        let mut doc = Document::open("# Heading\n\nBody.\n");
        assert!(!doc.has_frontmatter());
        assert!(doc.insert_frontmatter("author: Alice"));
        assert!(doc.has_frontmatter());
        assert_eq!(doc.save(), "---\nauthor: Alice\n---\n\n# Heading\n\nBody.\n");
        assert!(!doc.insert_frontmatter("other: 1"));

        let mut empty = Document::open("");
        assert!(empty.insert_frontmatter("title: Test\ntags: []"));
        assert_eq!(empty.save(), "---\ntitle: Test\ntags: []\n---\n\n");
    }

    /// Without its front matter a note begins with its text, byte-order mark
    /// and line endings kept; one that held only properties is an empty note.
    #[test]
    fn a_note_whose_front_matter_is_taken_away_begins_with_its_text() {
        for (src, left) in [
            ("---\na: 1\n---\n\n# Heading\n\nBody.\n", "# Heading\n\nBody.\n"),
            ("---\na: 1\n---\nBody.\n", "Body.\n"),
            ("\u{feff}---\r\na: 1\r\n---\r\n\r\nBody.\r\n", "\u{feff}Body.\r\n"),
            ("---\na: 1\n---\n", "\n"),
        ] {
            let mut doc = Document::open(src);
            assert!(doc.remove_frontmatter());
            assert_eq!(doc.save(), left);
            assert!(!doc.has_frontmatter());
            assert!(doc.first_text_path().is_some(), "{src:?} leaves a place to type");
            assert!(!doc.remove_frontmatter());
        }
    }

    /// Front matter is emptied when no line but blank ones and fences is left
    /// of it, also when a fence went along; a comment or a property keeps it.
    #[test]
    fn front_matter_counts_as_emptied_only_without_any_line() {
        let after = |source: &str| {
            let mut doc = Document::open("---\na: 1\n---\n\nBody.\n");
            doc.set_frontmatter_source(&TextPath::top(0), source.to_string());
            doc.frontmatter_emptied()
        };
        for blank in ["---\n---", "---\n\n---", "---\r\n  \r\n---", "---\n", ""] {
            assert!(after(blank), "{blank:?}");
        }
        for kept in ["---\n# note\n---", "---\na: 1\n---", "---\na: 1\n", "a"] {
            assert!(!after(kept), "{kept:?}");
        }
        assert!(!Document::open("Body.\n").frontmatter_emptied());
    }

    #[test]
    fn anchor_labels_read_the_rendered_block() {
        let src = concat!(
            "<a id=\"br\"></a>\n\nA<br>B with ==mark== and $x^2$.\n\n",
            "<a id=\"tbl\"></a>\n\n| **Area** | B |\n|---|---|\n| `1` | 2 |\n\n",
            "<a id=\"html\"></a>\n\n<p>Tom &amp; <b>Jerry</b></p>\n\n",
            "## A **bold** heading that runs on well past forty characters.\n"
        );
        let doc = Document::open(src);
        let label = |ix: usize| anchor_at_block(&doc, &TextPath::top(ix)).map(|t| t.label);
        assert_eq!(label(1).as_deref(), Some("AB with mark and x^2"));
        assert_eq!(label(3).as_deref(), Some("Area B 1 2"));
        assert_eq!(label(5).as_deref(), Some("Tom & Jerry"));
        assert_eq!(
            block_display_label(&doc.blocks[6].block),
            "A bold heading that runs on well past forty characters."
        );
    }

    #[test]
    fn heading_and_explicit_anchors_match_electron() {
        let src = concat!(
            "# Alpha\n\n",
            "Plain paragraph.\n\n",
            "## Alpha\n\n",
            "## Alpha\n\n",
            "## 中文 标题!\n\n",
            "<a id=\"key-point\"></a>\n\n",
            "**Lead bold**: rest of paragraph.\n\n",
            "<a id=\"inline-pt\"></a>Inline anchored text.\n"
        );
        let doc = Document::open(src);
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(0)),
            Some(AnchorTarget {
                id: "alpha".into(),
                label: "Alpha".into()
            })
        );
        assert_eq!(anchor_at_block(&doc, &TextPath::top(1)), None);
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(2)),
            Some(AnchorTarget {
                id: "alpha-1".into(),
                label: "Alpha".into()
            })
        );
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(3)),
            Some(AnchorTarget {
                id: "alpha-2".into(),
                label: "Alpha".into()
            })
        );
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(4)),
            Some(AnchorTarget {
                id: "中文-标题".into(),
                label: "中文 标题!".into()
            })
        );
        // Anchor-only block itself returns None; block right after it resolves.
        assert_eq!(anchor_at_block(&doc, &TextPath::top(5)), None);
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(6)),
            Some(AnchorTarget {
                id: "key-point".into(),
                label: "Lead bold".into()
            })
        );
        assert_eq!(
            anchor_at_block(&doc, &TextPath::top(7)),
            Some(AnchorTarget {
                id: "inline-pt".into(),
                label: "Inline anchored text".into()
            })
        );
    }

    #[test]
    fn file_anchor_link_encodes_windows_paths_parens_and_cjk() {
        let target = AnchorTarget {
            id: "中文-标题".into(),
            label: "中文 [标题]".into(),
        };
        let got = format_file_anchor_link(Path::new(r"C:\notes\my (note).md"), &target);
        assert_eq!(
            got,
            "[中文 标题](file:///C:/notes/my%20%28note%29.md#%E4%B8%AD%E6%96%87-%E6%A0%87%E9%A2%98)"
        );
        let verbatim = format_file_anchor_link(Path::new(r"\\?\C:\notes\my (note).md"), &target);
        assert_eq!(verbatim, got);
    }

    #[test]
    fn pasted_link_matches_electron_cases() {
        let doc = Path::new(r"C:\kb\Fourier.md");
        let verbatim_doc = Path::new(r"\\?\C:\kb\Fourier.md");
        // Same note (exact, case-insensitive, no hash, bare trailing hash, Windows \\?\)
        assert_eq!(
            pasted_link("[Self](file:///C:/kb/Fourier.md#ft-def)", doc).as_deref(),
            Some("[Self](#ft-def)")
        );
        assert_eq!(
            pasted_link("[Self](file:///c:/KB/fourier.md#Def)", verbatim_doc).as_deref(),
            Some("[Self](#Def)")
        );
        assert_eq!(
            pasted_link("[Self](file:///C:/kb/Fourier.md)", doc).as_deref(),
            Some("[Self]()")
        );
        assert_eq!(
            pasted_link("[Self](file:///C:/kb/Fourier.md#)", doc).as_deref(),
            Some("[Self]()")
        );
        // Same library: same folder, subfolder with spaces/parens/%/<>/CJK, parent, dot-dot
        assert_eq!(
            pasted_link("[S](file:///C:/kb/Sampling%20theorem.md)", doc).as_deref(),
            Some("[S](Sampling%20theorem.md)")
        );
        assert_eq!(
            pasted_link(
                "[O](file:///C:/kb/week%202/Other%20%28100%25%29%20%3C1%3E%20%E7%AC%94%E8%AE%B0.md#%E5%AE%9A%E4%B9%89)",
                doc
            )
            .as_deref(),
            Some("[O](week%202/Other%20(100%25)%20%3C1%3E%20笔记.md#%E5%AE%9A%E4%B9%89)")
        );
        assert_eq!(
            pasted_link("[Up](file:///C:/notes/Elsewhere.md)", doc).as_deref(),
            Some("[Up](../notes/Elsewhere.md)")
        );
        assert_eq!(
            pasted_link("[D](file:///C:/kb/sub/../Other.md#h)", doc).as_deref(),
            Some("[D](Other.md#h)")
        );
        // Other drive / POSIX top-dir / non-note -> None
        assert_eq!(pasted_link("[Ext](file:///E:/other/Note.md#s1)", doc), None);
        assert_eq!(
            pasted_link("[P](file:///home/u/kb/sub/b.md#h)", Path::new("/home/u/kb/a.md")).as_deref(),
            Some("[P](sub/b.md#h)")
        );
        assert_eq!(
            pasted_link("[P](file:///opt/other/b.md#h)", Path::new("/home/u/kb/a.md")),
            None
        );
        assert_eq!(pasted_link("[Doc](file:///C:/kb/paper.pdf)", doc), None);
        assert_eq!(
            pasted_link("[Txt](file:///C:/kb/readme.TXT#top)", doc).as_deref(),
            Some("[Txt](readme.TXT#top)")
        );
        // Surrounding whitespace trimmed; text around, several links, code, http, unsaved -> None
        assert_eq!(
            pasted_link("  [Self](file:///C:/kb/Fourier.md#ft-def)\n", doc).as_deref(),
            Some("[Self](#ft-def)")
        );
        assert_eq!(
            pasted_link("See [Self](file:///C:/kb/Fourier.md#ft-def) here", doc),
            None
        );
        assert_eq!(
            pasted_link("[A](file:///C:/kb/a.md) [B](file:///C:/kb/b.md)", doc),
            None
        );
        assert_eq!(
            pasted_link("`[Self](file:///C:/kb/Fourier.md#ft-def)`", doc),
            None
        );
        assert_eq!(
            pasted_link("```\n[Self](file:///C:/kb/Fourier.md#ft-def)\n```", doc),
            None
        );
        assert_eq!(pasted_link("[Web](https://example.com/a.md)", doc), None);
        assert_eq!(pasted_link("[Rel](week%202/a.md)", doc), None);
        assert_eq!(
            pasted_link("[Self](file:///C:/kb/Fourier.md#ft-def)", Path::new("")),
            None
        );
        assert_eq!(
            pasted_link("[](file:///C:/kb/a.md#x)", doc).as_deref(),
            Some("[](a.md#x)")
        );
        assert_eq!(pasted_link("[a\nb](file:///C:/kb/a.md)", doc), None);
        assert_eq!(pasted_link("[bad](file:///C:/kb/%ZZ.md)", doc), None);

        // Round trip with format_file_anchor_link
        let target = AnchorTarget {
            id: "中文-标题".into(),
            label: "中文 标题".into(),
        };
        let copied = format_file_anchor_link(Path::new(r"\\?\C:\lib\week 2\Note (A).md"), &target);
        assert_eq!(
            pasted_link(&copied, Path::new(r"\\?\C:\lib\week 2\Note (A).md")).as_deref(),
            Some("[中文 标题](#%E4%B8%AD%E6%96%87-%E6%A0%87%E9%A2%98)")
        );
        assert_eq!(
            pasted_link(&copied, Path::new(r"\\?\C:\lib\Note B.md")).as_deref(),
            Some("[中文 标题](week%202/Note%20(A).md#%E4%B8%AD%E6%96%87-%E6%A0%87%E9%A2%98)")
        );
    }

    #[test]
    fn anchor_spot_covers_all_block_kinds_with_and_without_id() {
        let src = concat!(
            "# Heading\n\n",
            "Plain paragraph.\n\n",
            "<a id=\"exist-p\"></a>\n\n",
            "Anchored paragraph.\n\n",
            "**定义 1（连续）**：正文。\n\n",
            "- First item\n",
            "- [ ] Task item\n",
            "- <a id=\"exist-li\"></a>Anchored item\n\n",
            "> Quote paragraph.\n\n",
            "<a id=\"exist-q\"></a>\n\n",
            "> Anchored quote.\n\n",
            "```rust\nfn x() {}\n```\n\n",
            "$$\nE = mc^2\n$$\n\n",
            "<details>\n<summary>Fold title</summary>\n\nFold body.\n\n</details>\n\n",
            "---\n\n",
            "| A | B |\n|---|---|\n| 1 | 2 |\n"
        );
        let doc = Document::open(src);
        // 0: Heading
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(0)),
            Some(AnchorSpot { id: Some("heading".into()), label: "Heading".into(), insert: None })
        );
        // 1: Unanchored plain paragraph
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(1)),
            Some(AnchorSpot {
                id: None,
                label: "Plain paragraph".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(1))),
            })
        );
        // 2: Anchor-only block -> None
        assert_eq!(anchor_spot_at_block(&doc, &TextPath::top(2)), None);
        // 3: Anchored paragraph
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(3)),
            Some(AnchorSpot {
                id: Some("exist-p".into()),
                label: "Anchored paragraph".into(),
                insert: None,
            })
        );
        // 4: Bold-lead paragraph
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(4)),
            Some(AnchorSpot {
                id: None,
                label: "定义 1（连续）".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(4))),
            })
        );
        // 5: List items (0 unanchored, 1 task unanchored, 2 anchored)
        let li0 = TextPath { block: 5, steps: vec![Step::List(0, 0)], cell: None };
        let li1 = TextPath { block: 5, steps: vec![Step::List(1, 0)], cell: None };
        let li2 = TextPath { block: 5, steps: vec![Step::List(2, 0)], cell: None };
        assert_eq!(
            anchor_spot_at_block(&doc, &li0),
            Some(AnchorSpot {
                id: None,
                label: "First item".into(),
                insert: Some(AnchorPlacement::InlineStart(li0.clone())),
            })
        );
        assert_eq!(
            anchor_spot_at_block(&doc, &li1),
            Some(AnchorSpot {
                id: None,
                label: "Task item".into(),
                insert: Some(AnchorPlacement::InlineStart(li1.clone())),
            })
        );
        assert_eq!(
            anchor_spot_at_block(&doc, &li2),
            Some(AnchorSpot {
                id: Some("exist-li".into()),
                label: "Anchored item".into(),
                insert: None,
            })
        );
        // 6: Unanchored quote (clicking child inside quote targets outer quote)
        let q0_child = TextPath { block: 6, steps: vec![Step::Quote(0)], cell: None };
        assert_eq!(
            anchor_spot_at_block(&doc, &q0_child),
            Some(AnchorSpot {
                id: None,
                label: "Quote paragraph".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(6))),
            })
        );
        // 8: Anchored quote
        let q1_child = TextPath { block: 8, steps: vec![Step::Quote(0)], cell: None };
        assert_eq!(
            anchor_spot_at_block(&doc, &q1_child),
            Some(AnchorSpot {
                id: Some("exist-q".into()),
                label: "Anchored quote".into(),
                insert: None,
            })
        );
        // 9: Code block
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(9)),
            Some(AnchorSpot {
                id: None,
                label: "fn x() {}".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(9))),
            })
        );
        // 10: MathDisplay
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath::top(10)),
            Some(AnchorSpot {
                id: None,
                label: "E = mc^2".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(10))),
            })
        );
        // 11: Details (summary targets Details; body paragraph targets paragraph)
        let det_sum = TextPath { block: 11, steps: vec![Step::Details(0)], cell: None };
        let det_body = TextPath { block: 11, steps: vec![Step::Details(1)], cell: None };
        assert_eq!(
            anchor_spot_at_block(&doc, &det_sum),
            Some(AnchorSpot {
                id: None,
                label: "Fold title".into(),
                insert: Some(AnchorPlacement::Before(TextPath::top(11))),
            })
        );
        assert_eq!(
            anchor_spot_at_block(&doc, &det_body),
            Some(AnchorSpot {
                id: None,
                label: "Fold body".into(),
                insert: Some(AnchorPlacement::Before(det_body.clone())),
            })
        );
        // 12: Rule -> None; 13: Table cell -> None
        assert_eq!(anchor_spot_at_block(&doc, &TextPath::top(12)), None);
        assert_eq!(
            anchor_spot_at_block(&doc, &TextPath { block: 13, steps: vec![], cell: Some((0, 0)) }),
            None
        );
    }

    #[test]
    fn suggest_and_validate_anchor_id_match_electron() {
        let src = "# Intro\n\n<a id=\"定义-1-连续\"></a>\n\nBody.\n";
        let doc = Document::open(src);
        let taken = collect_taken_anchor_ids(&doc);
        assert!(taken.contains("intro"));
        assert!(taken.contains("定义-1-连续"));

        assert_eq!(suggest_anchor_id("定义 1（连续）", &taken, src), "定义-1-连续-2");
        assert_eq!(suggest_anchor_id("!!!", &taken, src), "section");
        let long_label = "a".repeat(80);
        assert_eq!(suggest_anchor_id(&long_label, &taken, src).len(), 48);

        assert_eq!(validate_anchor_id("  valid_id-1  ", &taken, src), Ok("valid_id-1".into()));
        assert_eq!(validate_anchor_id("中文_锚点-2", &taken, src), Ok("中文_锚点-2".into()));
        assert_eq!(validate_anchor_id("intro", &taken, src), Err("这个名称已被本笔记使用"));
        assert_eq!(validate_anchor_id("bad space", &taken, src), Err("名称只能包含文字、数字、- 和 _"));
        assert_eq!(validate_anchor_id("", &taken, src), Err("名称只能包含文字、数字、- 和 _"));
        assert_eq!(
            validate_anchor_id(&"x".repeat(61), &taken, src),
            Err("名称只能包含文字、数字、- 和 _")
        );
    }

    #[test]
    fn insert_anchor_preserves_rest_of_note_byte_for_byte() {
        let src = "* Untouched bullet   with spaces\r\n* [ ] Task item\r\n\r\n> Quote **line**\r\n\r\n```rs\r\nlet a = 1;\r\n```\r\n\r\n$$\r\nx+1\r\n$$\r\n\r\n<details>\r\n<summary>Sum</summary>\r\n\r\nBody\r\n\r\n</details>\r\n";

        // 1. Task list item inline anchor
        let mut d_list = Document::open(src);
        let li1 = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
        let eff = d_list.insert_anchor(&AnchorPlacement::InlineStart(li1.clone()), "task-a");
        assert_eq!(eff, Some(AnchorInsertEffect::InBlock { block: 0, inline_start: Some(li1.clone()) }));
        let saved_list = d_list.save();
        assert_eq!(
            saved_list,
            "* Untouched bullet   with spaces\r\n* [ ] <a id=\"task-a\"></a>Task item\r\n\r\n> Quote **line**\r\n\r\n```rs\r\nlet a = 1;\r\n```\r\n\r\n$$\r\nx+1\r\n$$\r\n\r\n<details>\r\n<summary>Sum</summary>\r\n\r\nBody\r\n\r\n</details>\r\n"
        );
        let reopened_list = Document::open(&saved_list);
        assert_eq!(
            anchor_spot_at_block(&reopened_list, &li1).and_then(|s| s.id),
            Some("task-a".into())
        );

        // 2. Top-level code block before-anchor (CRLF preserved)
        let mut d_code = Document::open(src);
        let eff = d_code.insert_anchor(&AnchorPlacement::Before(TextPath::top(2)), "code-a");
        assert_eq!(eff, Some(AnchorInsertEffect::TopBlockInserted { at: 2 }));
        let saved_code = d_code.save();
        assert_eq!(
            saved_code,
            "* Untouched bullet   with spaces\r\n* [ ] Task item\r\n\r\n> Quote **line**\r\n\r\n<a id=\"code-a\"></a>\r\n\r\n```rs\r\nlet a = 1;\r\n```\r\n\r\n$$\r\nx+1\r\n$$\r\n\r\n<details>\r\n<summary>Sum</summary>\r\n\r\nBody\r\n\r\n</details>\r\n"
        );
        let reopened_code = Document::open(&saved_code);
        assert_eq!(
            anchor_spot_at_block(&reopened_code, &TextPath::top(3)).and_then(|s| s.id),
            Some("code-a".into())
        );
    }
}
