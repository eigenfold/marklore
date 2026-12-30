//! Where each top-level block sits: its section depth (indented 18 px per
//! level) and the space above it. Ported from the Electron editor, not
//! measured by eye: `computeEntries` in `src/rich/sections.js` and the gap
//! rules of `src/rich/rich.css` with the variables of `src/style.css`
//! (default reading style). CSS margins collapse: the space between two
//! blocks is the larger of the first's bottom and the second's top margin.

use gpui::{Pixels, px};
use marklore_core::codeblock::CodeBlock;
use marklore_core::edit::{Step, TextPath};
use marklore_core::model::{Block, Inline, ListItem, RawKind};
use marklore_core::outline::{TitleRole, leading_h1};

use crate::blockdraw::{DETAILS_INSET, NESTED_MIN_W};
use crate::rawdraw::codetoolbar::{CodeLook, code_card_height};

/// Heading sizes, `--h1-scale` … `--h6-scale`.
pub const HEAD_SCALE: [f32; 6] = [1.85, 1.5, 1.25, 1.1, 1.0, 0.95];
pub const HEAD_SCALE_COMPACT: [f32; 6] = [1.6, 1.32, 1.15, 1.05, 1.0, 0.94];

pub fn head_scale() -> [f32; 6] {
    match crate::settings::current().reading_style {
        crate::settings::ReadingStyle::Compact => HEAD_SCALE_COMPACT,
        _ => HEAD_SCALE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sig {
    Head(u8),
    FrontMatter,
    Anchor,
    /// Laid out as body, but the note's title may stand below it.
    Definition,
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MtKind {
    None,
    Zero,
    Normal,
    NestedFirst,
    AfterEmpty,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    sig: Sig,
    depth: usize,
    head_level: u8,
    mt_kind: MtKind,
    sec_first: bool,
    sec_last: bool,
}

/// A top-level block's place: indent and the space above it, in px.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    pub indent: f32,
    pub space_above: f32,
    /// A title (the note's single leading `#`), not a section heading.
    #[allow(dead_code)]
    pub title: bool,
    /// Only link targets (`<a id=…></a>`): no height, a small `#` hanging
    /// left of the next block (Electron's `p.anchor-only`).
    pub anchor: bool,
    /// Inherited alignment from enclosing multi-block HTML wrappers.
    pub wrap_align: marklore_core::rawview::WrapAlign,
}

fn apply_wrap_aligns<'a>(blocks: impl Iterator<Item = &'a Block> + Clone, places: &mut [Place]) {
    let aligns = marklore_core::rawview::wrapper_aligns(blocks, Default::default());
    for (place, align) in places.iter_mut().zip(aligns) {
        place.wrap_align = align;
    }
}

pub(crate) use marklore_core::outline::is_anchor_only as is_anchor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockShape {
    Heading(u8),
    FrontMatter,
    Anchor,
    ImagePara,
    Paragraph,
    List { starts_math: bool, ends_math: bool },
    MathDisplay,
    Quote,
    Details,
    RawTable,
    RawCode,
    RawQuote,
    RawRule,
    RawHtmlColumns,
    RawHtmlImage,
    RawHtmlOther,
    RawDefinition,
    RawOther,
}

impl BlockShape {
    fn of(b: &Block) -> Self {
        match b {
            Block::Heading { level, .. } => Self::Heading(*level),
            Block::Raw { kind: RawKind::FrontMatter, .. } => Self::FrontMatter,
            b if is_anchor(b) => Self::Anchor,
            Block::Paragraph(inl) => {
                if marklore_core::images::is_image_line(inl) {
                    Self::ImagePara
                } else {
                    Self::Paragraph
                }
            }
            Block::List { items, .. } => {
                let starts_math = items
                    .first()
                    .and_then(|it| it.blocks.first())
                    .is_some_and(|b| matches!(b, Block::MathDisplay { .. }));
                let ends_math = items
                    .last()
                    .and_then(|it| it.blocks.last())
                    .is_some_and(|b| matches!(b, Block::MathDisplay { .. }));
                Self::List { starts_math, ends_math }
            }
            Block::MathDisplay { .. } => Self::MathDisplay,
            Block::Quote(_) => Self::Quote,
            Block::Details { .. } => Self::Details,
            Block::Columns(_) => Self::RawHtmlColumns,
            Block::Raw { kind, source, .. } => match kind {
                RawKind::Table => Self::RawTable,
                RawKind::Code => Self::RawCode,
                RawKind::Quote => Self::RawQuote,
                RawKind::Rule => Self::RawRule,
                RawKind::Html => {
                    if marklore_core::columns::is_columns(source) {
                        Self::RawHtmlColumns
                    } else if is_html_image_block(source) {
                        Self::RawHtmlImage
                    } else {
                        Self::RawHtmlOther
                    }
                }
                RawKind::FrontMatter => Self::FrontMatter,
                RawKind::Other if TitleRole::of(b) == TitleRole::Aside => Self::RawDefinition,
                RawKind::IndexRun | RawKind::Other => Self::RawOther,
            },
        }
    }

    fn sig(self) -> Sig {
        match self {
            Self::Heading(level) => Sig::Head(level),
            Self::FrontMatter => Sig::FrontMatter,
            Self::Anchor => Sig::Anchor,
            Self::RawDefinition => Sig::Definition,
            _ => Sig::Body,
        }
    }
}

impl Sig {
    fn title_role(self) -> TitleRole {
        match self {
            Self::Head(level) => TitleRole::Heading(level),
            Self::FrontMatter | Self::Anchor | Self::Definition => TitleRole::Aside,
            Self::Body => TitleRole::Text,
        }
    }
}

struct Open {
    level: u8,
    children: usize,
    last_body: Option<usize>,
    last_child_was_section: bool,
}

fn entries_from_shapes(shapes: &[BlockShape]) -> Vec<Entry> {
    let sigs: Vec<Sig> = shapes.iter().map(|s| s.sig()).collect();
    let title = leading_h1(sigs.iter().map(|s| s.title_role())).filter(|h| h.only).map(|h| h.block);
    let mut e: Vec<Entry> = sigs
        .iter()
        .map(|&sig| Entry { sig, depth: 0, head_level: 0, mt_kind: MtKind::None, sec_first: false, sec_last: false })
        .collect();
    let mut stack: Vec<Open> = Vec::new();
    let mut seen_real = false;
    let mut pending: Vec<usize> = Vec::new();
    let flush = |e: &mut Vec<Entry>, pending: &mut Vec<usize>, depth: usize| {
        for &i in pending.iter() {
            e[i].depth = depth;
        }
        pending.clear();
    };
    for i in 0..e.len() {
        match e[i].sig {
            Sig::Anchor => pending.push(i),
            _ if Some(i) == title => {
                flush(&mut e, &mut pending, 0);
                seen_real = true;
            }
            Sig::Head(level) => {
                let mut closed_empty = 0;
                while stack.last().is_some_and(|o| o.level >= level) {
                    let o = stack.pop().unwrap();
                    if !o.last_child_was_section {
                        if let Some(b) = o.last_body {
                            e[b].sec_last = true;
                        }
                    }
                    if o.children == 0 {
                        closed_empty = o.level;
                    }
                }
                e[i].depth = stack.len();
                let d = if stack.is_empty() { 0 } else { stack.len() - 1 };
                flush(&mut e, &mut pending, d);
                if let Some(parent) = stack.last() {
                    if parent.children == 0 {
                        e[i].mt_kind = MtKind::NestedFirst;
                        e[i].head_level = parent.level;
                    }
                }
                if e[i].mt_kind == MtKind::None {
                    e[i].mt_kind = if closed_empty > 0 {
                        e[i].head_level = closed_empty;
                        MtKind::AfterEmpty
                    } else if !seen_real {
                        MtKind::Zero
                    } else {
                        MtKind::Normal
                    };
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children += 1;
                    parent.last_child_was_section = true;
                }
                stack.push(Open { level, children: 0, last_body: None, last_child_was_section: false });
                seen_real = true;
            }
            Sig::FrontMatter => flush(&mut e, &mut pending, 0),
            Sig::Definition | Sig::Body if !stack.is_empty() => {
                let depth = stack.len() - 1;
                flush(&mut e, &mut pending, depth);
                let top = stack.last_mut().unwrap();
                e[i].depth = depth;
                if top.children == 0 {
                    e[i].sec_first = true;
                    e[i].head_level = top.level;
                }
                top.children += 1;
                top.last_child_was_section = false;
                top.last_body = Some(i);
                seen_real = true;
            }
            Sig::Definition | Sig::Body => {
                flush(&mut e, &mut pending, 0);
                seen_real = true;
            }
        }
    }
    let d = if stack.is_empty() { 0 } else { stack.len() - 1 };
    flush(&mut e, &mut pending, d);
    while let Some(o) = stack.pop() {
        if !o.last_child_was_section {
            if let Some(b) = o.last_body {
                e[b].sec_last = true;
            }
        }
    }
    if let Some(t) = title {
        e[t].mt_kind = MtKind::None;
    }
    e
}

pub(crate) fn is_html_image_block(source: &str) -> bool {
    use marklore_core::rawview::{RawView, parse};
    matches!(parse(RawKind::Html, source), RawView::Html(ref blocks) if only_images(blocks))
}

/// Whether HTML blocks hold only lines of images (each an image line or row).
pub(crate) fn only_images(blocks: &[marklore_core::rawview::HtmlBlock]) -> bool {
    use marklore_core::rawview::{HtmlBlock, HtmlInline};
    let mut count = 0usize;
    for b in blocks {
        match b {
            HtmlBlock::CommentOnly => {}
            HtmlBlock::Aligned { blocks, .. } => {
                if !only_images(blocks) {
                    return false;
                }
                count += 1;
            }
            HtmlBlock::Flow(flow) => {
                let mut has_img = false;
                for item in flow {
                    match item {
                        HtmlInline::Img { .. } => has_img = true,
                        HtmlInline::Text { text, .. } if text.trim().is_empty() => {}
                        _ => return false,
                    }
                }
                if !has_img {
                    return false;
                }
                count += 1;
            }
            HtmlBlock::Details { .. } | HtmlBlock::Blocks(_) => return false,
        }
    }
    count > 0
}

/// Top and bottom margins of a block (px), from `rich.css`.
fn margins_for_shape(shape: BlockShape, e: &Entry, n: f32) -> (f32, f32) {
    let reading_style = crate::settings::current().reading_style;
    let scales = head_scale();
    let scale = |l: u8| scales[(l.clamp(1, 6) - 1) as usize];
    let gap_scale = match reading_style {
        crate::settings::ReadingStyle::Relaxed => 1.15,
        _ => 1.0,
    };
    let compact = matches!(reading_style, crate::settings::ReadingStyle::Compact);
    // `--rich-head-mb` of the heading a first body block sits under.
    let head_mb = if e.head_level > 0 {
        if compact {
            0.45 * n
        } else {
            0.65 * scale(e.head_level) * n * gap_scale
        }
    } else {
        0.0
    };
    let first = |gap: f32| if e.sec_first { head_mb + gap } else { gap };
    let (mt, mb) = match shape {
        BlockShape::Anchor => (0.0, 0.0),
        BlockShape::Heading(level) => {
            let fs = scale(level) * n;
            if compact {
                match e.mt_kind {
                    MtKind::None => (0.0, 0.95 * n),
                    MtKind::Zero => (0.0, 0.45 * n),
                    MtKind::Normal | MtKind::AfterEmpty => (1.55 * n, 0.45 * n),
                    MtKind::NestedFirst => (head_mb + 0.95 * n, 0.45 * n),
                }
            } else {
                match e.mt_kind {
                    MtKind::None => (0.0, 0.7 * fs * gap_scale),
                    MtKind::Zero => (0.0, 0.65 * fs * gap_scale),
                    MtKind::Normal | MtKind::AfterEmpty => (1.6 * n * gap_scale, 0.65 * fs * gap_scale),
                    MtKind::NestedFirst => (head_mb + 0.8 * n * gap_scale, 0.65 * fs * gap_scale),
                }
            }
        }
        BlockShape::ImagePara | BlockShape::RawHtmlImage => {
            let g = if compact { 0.95 * n } else { crate::images::IMG_GAP_Y * gap_scale };
            (first(g), g)
        }
        BlockShape::Paragraph | BlockShape::FrontMatter | BlockShape::RawDefinition | BlockShape::RawOther => {
            (0.0, if compact { 0.95 * n } else { n * gap_scale })
        }
        BlockShape::List { starts_math, ends_math } => {
            let (base_mt, base_mb) = if compact {
                (0.95 * n, 0.95 * n)
            } else {
                (0.75 * n * gap_scale, n * gap_scale)
            };
            let math_g = reading_style.math_gap_em() * n;
            let mt = if starts_math { base_mt.max(math_g) } else { base_mt };
            let mb = if ends_math { base_mb.max(math_g) } else { base_mb };
            (first(mt), mb)
        }
        BlockShape::MathDisplay => {
            let g = reading_style.math_gap_em() * n;
            (first(g), g)
        }
        BlockShape::Quote | BlockShape::RawQuote => {
            let g = if compact { 0.95 * n } else { 1.3 * n * gap_scale };
            (first(g), g)
        }
        BlockShape::Details => {
            (0.0, if compact { 0.95 * n } else { n * gap_scale })
        }
        BlockShape::RawTable => {
            let g = if compact { 0.95 * n } else { 1.4 * n * gap_scale };
            (first(g), g)
        }
        BlockShape::RawCode => {
            let g = if compact { 0.95 * n } else { 1.25 * n * gap_scale };
            (first(g), g)
        }
        BlockShape::RawRule => {
            let g = if compact { 0.95 * n } else { 2.0 * n * gap_scale };
            (first(g), g)
        }
        // `.columns`: `margin: var(--gap-col-y) 0` (1em).
        BlockShape::RawHtmlColumns => {
            let g = if compact { 0.95 * n } else { n * gap_scale };
            (first(g), g)
        }
        BlockShape::RawHtmlOther => (0.0, 0.0),
    };
    (mt, if e.sec_last { 0.0 } else { mb })
}

/// Gap between consecutive blocks inside one list item (`editor/render.rs` & `linkpreview.rs`).
pub fn list_child_gap(prev: &Block, cur: &Block, rs: crate::settings::ReadingStyle, n: f32) -> f32 {
    let base = if matches!(cur, Block::List { .. }) {
        rs.list_item_gap_em() * n
    } else {
        rs.list_para_gap_em() * n
    };
    let prev_math = matches!(prev, Block::MathDisplay { .. });
    let cur_math = matches!(cur, Block::MathDisplay { .. });
    if prev_math && cur_math {
        (rs.math_pair_gap_em() * n).max(base)
    } else if prev_math || cur_math {
        (rs.math_gap_em() * n).max(base)
    } else {
        base
    }
}

/// Gap between adjacent list items (`editor/render.rs` & `linkpreview.rs`), giving
/// display formulas at item edges the same breathing room as top-level math.
pub fn list_item_gap(
    prev: &marklore_core::model::ListItem,
    cur: &marklore_core::model::ListItem,
    rs: crate::settings::ReadingStyle,
    n: f32,
) -> f32 {
    let base = rs.list_item_gap_em() * n;
    let prev_math = matches!(prev.blocks.last(), Some(Block::MathDisplay { .. }));
    let cur_math = matches!(cur.blocks.first(), Some(Block::MathDisplay { .. }));
    if prev_math && cur_math {
        (rs.math_pair_gap_em() * n).max(base)
    } else if prev_math || cur_math {
        (rs.math_gap_em() * n).max(base)
    } else {
        base
    }
}

fn place_at(i: usize, shapes: &[BlockShape], e: &Entry, margins: &[(f32, f32)], pair_gap: f32) -> Place {
    let shape = shapes[i];
    let space_above = if i == 0 {
        0.0
    } else if shapes[i - 1] == BlockShape::MathDisplay && shape == BlockShape::MathDisplay {
        pair_gap
    } else {
        margins[i - 1].1.max(margins[i].0)
    };
    Place {
        indent: 18.0 * e.depth as f32,
        space_above,
        title: matches!(shape, BlockShape::Heading(_)) && e.mt_kind == MtKind::None,
        anchor: e.sig == Sig::Anchor,
        wrap_align: marklore_core::rawview::WrapAlign::default(),
    }
}

fn compute_from_shapes(shapes: Vec<BlockShape>, n: f32) -> (Vec<BlockShape>, Vec<Entry>, Vec<(f32, f32)>, Vec<Place>) {
    let entries = entries_from_shapes(&shapes);
    let margins: Vec<(f32, f32)> = shapes.iter().zip(&entries).map(|(&s, e)| margins_for_shape(s, e, n)).collect();
    let pair_gap = crate::settings::current().reading_style.math_pair_gap_em() * n;
    let places: Vec<Place> = (0..shapes.len())
        .map(|i| place_at(i, &shapes, &entries[i], &margins, pair_gap))
        .collect();
    (shapes, entries, margins, places)
}

/// The place of every top-level block, for body text of `n` px.
pub fn places(blocks: &[&Block], n: f32) -> Vec<Place> {
    let shapes: Vec<BlockShape> = blocks.iter().map(|b| BlockShape::of(b)).collect();
    let mut places = compute_from_shapes(shapes, n).3;
    apply_wrap_aligns(blocks.iter().copied(), &mut places);
    places
}

/// Span of top-level blocks replaced by one edit (`lo..old_hi` -> `lo..new_hi`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct EditTouch {
    pub(crate) lo: usize,
    pub(crate) old_hi: usize,
    pub(crate) new_hi: usize,
    pub(crate) rev: u64,
}

/// Incremental cache of block shapes, section entries, and margins so edits that
/// keep the touched blocks' shape/signature avoid a full-document walk.
#[derive(Default)]
pub(crate) struct PlacesCache {
    shapes: Vec<BlockShape>,
    entries: Vec<Entry>,
    margins: Vec<(f32, f32)>,
    size_bits: u32,
    settings_rev: u64,
}

impl PlacesCache {
    pub(crate) fn init(
        blocks: &[marklore_core::Entry],
        font_px: f32,
        settings_rev: u64,
    ) -> (Self, Vec<Place>) {
        let shapes: Vec<BlockShape> = blocks.iter().map(|e| BlockShape::of(&e.block)).collect();
        let (shapes, entries, margins, mut places) = compute_from_shapes(shapes, font_px);
        apply_wrap_aligns(blocks.iter().map(|e| &e.block), &mut places);
        (
            Self {
                shapes,
                entries,
                margins,
                size_bits: font_px.to_bits(),
                settings_rev,
            },
            places,
        )
    }

    pub(crate) fn invalidate(&mut self) {
        self.shapes.clear();
        self.entries.clear();
        self.margins.clear();
        self.settings_rev = 0;
    }

    pub(crate) fn matches(&self, font_px: f32, settings_rev: u64, block_len: usize) -> bool {
        self.size_bits == font_px.to_bits()
            && self.settings_rev == settings_rev
            && self.shapes.len() == block_len
    }

    /// Updates `places` for `blocks` and returns top-level indices whose
    /// `indent` or `space_above` changed (for list remeasurement).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync(
        &mut self,
        blocks: &[marklore_core::Entry],
        font_px: f32,
        settings_rev: u64,
        touch: Option<EditTouch>,
        prev_rev: u64,
        doc_rev: u64,
        places: &mut Vec<Place>,
    ) -> Vec<usize> {
        let size_bits = font_px.to_bits();
        if prev_rev == doc_rev
            && self.size_bits == size_bits
            && self.settings_rev == settings_rev
            && places.len() == blocks.len()
        {
            return Vec::new();
        }

        if prev_rev > 0
            && prev_rev.wrapping_add(1) == doc_rev
            && self.size_bits == size_bits
            && self.settings_rev == settings_rev
            && places.len() == self.shapes.len()
            && self.entries.len() == self.shapes.len()
            && self.margins.len() == self.shapes.len()
            && let Some(t) = touch
            && t.rev == doc_rev
            && t.lo < t.old_hi
            && t.lo < t.new_hi
            && t.old_hi <= self.shapes.len()
            && t.new_hi <= blocks.len()
            && self.shapes.len() - (t.old_hi - t.lo) + (t.new_hi - t.lo) == blocks.len()
            && !(t.lo..t.old_hi).any(|i| self.shapes[i] == BlockShape::RawHtmlOther)
            && !(t.lo..t.new_hi).any(|i| matches!(blocks[i].block, Block::Raw { kind: RawKind::Html, .. }))
        {
            if t.old_hi == t.new_hi && blocks.len() == self.shapes.len() {
                let mut all_eq = true;
                let mut same_sig = true;
                for i in t.lo..t.new_hi {
                    let ns = BlockShape::of(&blocks[i].block);
                    if ns != self.shapes[i] {
                        all_eq = false;
                        if ns.sig() != self.shapes[i].sig() {
                            same_sig = false;
                            break;
                        }
                    }
                }
                if all_eq {
                    return Vec::new();
                }
                if same_sig {
                    for i in t.lo..t.new_hi {
                        let ns = BlockShape::of(&blocks[i].block);
                        self.shapes[i] = ns;
                        self.margins[i] = margins_for_shape(ns, &self.entries[i], font_px);
                    }
                    let pair_gap = crate::settings::current().reading_style.math_pair_gap_em() * font_px;
                    let mut changed = Vec::new();
                    let check_hi = (t.new_hi + 1).min(blocks.len());
                    for i in t.lo..check_hi {
                        let mut next_p = place_at(i, &self.shapes, &self.entries[i], &self.margins, pair_gap);
                        next_p.wrap_align = places[i].wrap_align;
                        if places[i].indent != next_p.indent
                            || places[i].space_above != next_p.space_above
                        {
                            changed.push(i);
                        }
                        places[i] = next_p;
                    }
                    return changed;
                }
            } else if self.shapes[t.lo..t.old_hi]
                .iter()
                .all(|s| s.sig() == Sig::Body)
            {
                let new_shapes: Vec<BlockShape> = (t.lo..t.new_hi)
                    .map(|i| BlockShape::of(&blocks[i].block))
                    .collect();
                if new_shapes.iter().all(|s| s.sig() == Sig::Body) {
                    let first_entry = self.entries[t.lo];
                    let was_last = self.entries[t.old_hi - 1].sec_last;
                    let old_place_lo = places[t.lo];
                    let old_place_after = places.get(t.old_hi).copied();
                    let new_entries: Vec<Entry> = (0..new_shapes.len())
                        .map(|k| Entry {
                            sig: Sig::Body,
                            depth: first_entry.depth,
                            head_level: if k == 0 { first_entry.head_level } else { 0 },
                            mt_kind: MtKind::None,
                            sec_first: k == 0 && first_entry.sec_first,
                            sec_last: k + 1 == new_shapes.len() && was_last,
                        })
                        .collect();
                    let new_margins: Vec<(f32, f32)> = new_shapes
                        .iter()
                        .zip(&new_entries)
                        .map(|(&s, e)| margins_for_shape(s, e, font_px))
                        .collect();
                    self.shapes.splice(t.lo..t.old_hi, new_shapes);
                    self.entries.splice(t.lo..t.old_hi, new_entries);
                    self.margins.splice(t.lo..t.old_hi, new_margins);
                    places.splice(
                        t.lo..t.old_hi,
                        std::iter::repeat_n(Place::default(), t.new_hi - t.lo),
                    );
                    let pair_gap = crate::settings::current().reading_style.math_pair_gap_em() * font_px;
                    for i in t.lo..t.new_hi {
                        let mut next_p = place_at(i, &self.shapes, &self.entries[i], &self.margins, pair_gap);
                        next_p.wrap_align = old_place_lo.wrap_align;
                        places[i] = next_p;
                    }
                    let mut changed = Vec::new();
                    if old_place_lo.indent != places[t.lo].indent
                        || old_place_lo.space_above != places[t.lo].space_above
                    {
                        changed.push(t.lo);
                    }
                    if t.new_hi < blocks.len() {
                        let mut next_p = place_at(
                            t.new_hi,
                            &self.shapes,
                            &self.entries[t.new_hi],
                            &self.margins,
                            pair_gap,
                        );
                        next_p.wrap_align = old_place_after.map(|op| op.wrap_align).unwrap_or_default();
                        if old_place_after.is_some_and(|op| {
                            op.indent != next_p.indent || op.space_above != next_p.space_above
                        }) {
                            changed.push(t.new_hi);
                        }
                        places[t.new_hi] = next_p;
                    }
                    return changed;
                }
            }
        }

        let shapes: Vec<BlockShape> = blocks.iter().map(|e| BlockShape::of(&e.block)).collect();
        let (shapes, entries, margins, mut new_places) = compute_from_shapes(shapes, font_px);
        apply_wrap_aligns(blocks.iter().map(|e| &e.block), &mut new_places);
        let mut changed = Vec::new();
        if !places.is_empty() {
            let aligned = touch.filter(|t| {
                t.rev == doc_rev
                    && prev_rev.wrapping_add(1) == doc_rev
                    && places.len() >= t.old_hi
                    && places.len() - (t.old_hi - t.lo) + (t.new_hi - t.lo) == new_places.len()
            });
            for (i, p) in new_places.iter().enumerate() {
                let old = match aligned {
                    Some(t) if i >= t.lo && i < t.new_hi && t.old_hi != t.new_hi => continue,
                    Some(t) if i >= t.new_hi => places.get(i + t.old_hi - t.new_hi),
                    _ => places.get(i),
                };
                if old.is_none_or(|o| o.indent != p.indent || o.space_above != p.space_above || o.wrap_align != p.wrap_align) {
                    changed.push(i);
                }
            }
        }
        *places = new_places;
        self.shapes = shapes;
        self.entries = entries;
        self.margins = margins;
        self.size_bits = size_bits;
        self.settings_rev = settings_rev;
        changed
    }
}

/// Height of a row that is not drawn in place: anchor-only blocks, folded rows,
/// and rows whose content is drawn at the end of the note (footnote definitions
/// in Read mode or preview) take `0 px`, except when that row itself carries
/// the end-of-note footnotes section.
pub(crate) fn undrawn_row_height(
    anchor: bool,
    folded: bool,
    drawn_at_end: bool,
    carries_end_footnotes: bool,
) -> Option<Pixels> {
    if folded || (drawn_at_end && !carries_end_footnotes) || anchor {
        Some(px(0.0))
    } else {
        None
    }
}

/// Fast O(1)-per-block initial height estimate for `ListState::with_item_height_hints`
/// so the scrollbar thumb starts near its true size and position before idle layout
/// measures every block.
#[allow(clippy::too_many_arguments)]
pub(crate) fn estimate_block_heights(
    blocks: &[&Block],
    places: &[Place],
    font_px: f32,
    line_height: f32,
    col_w: f32,
    top_inset: f32,
    bottom_pad: impl Fn(usize) -> f32,
    undrawn: impl Fn(usize, bool) -> Option<Pixels>,
    code_look: CodeLooks<'_>,
) -> Vec<Pixels> {
    blocks
        .iter()
        .enumerate()
        .map(|(ix, block)| {
            let place = places.get(ix).copied().unwrap_or_default();
            if let Some(h) = undrawn(ix, place.anchor) {
                return h;
            }
            let eff_w = (col_w - place.indent).max(120.0);
            let body = block_height_hint_for(block, TextPath::top(ix), font_px, line_height, eff_w, code_look);
            let first_pad = if ix == 0 { top_inset } else { 0.0 };
            px((place.space_above + first_pad + body + bottom_pad(ix)).max(0.0))
        })
        .collect()
}

/// How a code block is shown, by its path.
pub(crate) type CodeLooks<'a> = &'a dyn Fn(&TextPath, &CodeBlock) -> CodeLook;

/// A code block as a view that only shows it draws it, on a page of the usual scale.
fn read_only_code(font_px: f32) -> impl Fn(&TextPath, &CodeBlock) -> CodeLook {
    move |_, block| CodeLook::read_only(block, font_px, 0.0, 1.0)
}

pub(crate) fn block_height_hint(
    block: &Block,
    font_px: f32,
    line_height: f32,
    eff_w: f32,
) -> f32 {
    block_height_hint_for(block, TextPath::top(0), font_px, line_height, eff_w, &read_only_code(font_px))
}

pub(crate) fn block_height_hint_for(
    block: &Block,
    mut path: TextPath,
    font_px: f32,
    line_height: f32,
    eff_w: f32,
    code_look: CodeLooks<'_>,
) -> f32 {
    let scales = head_scale();
    estimate_block_body(block, &mut path, font_px, line_height, eff_w, &scales, code_look)
}

/// The height of the item `i` of `items` in a row of its own, `eff_w` wide with its marker.
pub(crate) fn list_item_height_hint(
    items: &[ListItem],
    i: usize,
    font_px: f32,
    line_height: f32,
    eff_w: f32,
) -> f32 {
    let inner_w = (eff_w - 1.6 * font_px).max(NESTED_MIN_W);
    let (path, look) = (&mut TextPath::top(0), read_only_code(font_px));
    estimate_list_item(items, i, path, font_px, line_height, inner_w, &head_scale(), &look)
}

/// One item with the gap to the item before it; `inner_w` is the width beside the marker.
#[allow(clippy::too_many_arguments)]
fn estimate_list_item(
    items: &[ListItem],
    i: usize,
    path: &mut TextPath,
    font_px: f32,
    line_height: f32,
    inner_w: f32,
    scales: &[f32; 6],
    code_look: CodeLooks<'_>,
) -> f32 {
    let rs = crate::settings::with_current(|s| s.reading_style);
    let item = &items[i];
    let mut total = if i > 0 { list_item_gap(&items[i - 1], item, rs, font_px) } else { 0.0 };
    if item.blocks.is_empty() {
        total += font_px * line_height;
    }
    for (j, b) in item.blocks.iter().enumerate() {
        if j > 0 {
            total += list_child_gap(&item.blocks[j - 1], b, rs, font_px);
        }
        path.steps.push(Step::List(i, j));
        total += estimate_block_body(b, path, font_px, line_height, inner_w, scales, code_look);
        path.steps.pop();
    }
    total
}

fn estimate_block_body(
    block: &Block,
    path: &mut TextPath,
    font_px: f32,
    line_height: f32,
    eff_w: f32,
    scales: &[f32; 6],
    code_look: CodeLooks<'_>,
) -> f32 {
    match block {
        Block::Paragraph(inlines) => {
            if marklore_core::images::is_image_line(inlines) {
                48.0
            } else {
                estimate_inlines_height(inlines, font_px, line_height, eff_w)
            }
        }
        Block::Heading { level, content } => {
            let h_fs = font_px * scales[((*level).clamp(1, 6) - 1) as usize];
            estimate_inlines_height(content, h_fs, 1.3, eff_w)
        }
        Block::List { items, .. } => {
            let inner_w = (eff_w - 1.6 * font_px).max(NESTED_MIN_W);
            let mut total = 0.0;
            for i in 0..items.len() {
                total += estimate_list_item(items, i, path, font_px, line_height, inner_w, scales, code_look);
            }
            total.max(font_px * line_height)
        }
        Block::Quote(children) => {
            let inner_w = (eff_w - 16.0).max(NESTED_MIN_W);
            let mut total = 0.5 * font_px;
            for (j, b) in children.iter().enumerate() {
                if j > 0 {
                    total += 0.5 * font_px;
                }
                path.steps.push(Step::Quote(j));
                total += estimate_block_body(b, path, font_px, line_height, inner_w, scales, code_look);
                path.steps.pop();
            }
            total.max(font_px * line_height)
        }
        Block::Details { fold, children } => {
            let inner_w = (eff_w - DETAILS_INSET).max(NESTED_MIN_W);
            let summary = match children.first() {
                Some(b) => {
                    path.steps.push(Step::Details(0));
                    let h = estimate_block_body(b, path, font_px, line_height, inner_w, scales, code_look);
                    path.steps.pop();
                    h
                }
                None => font_px * line_height,
            };
            if fold.folded || children.len() <= 1 {
                summary
            } else {
                let mut total = summary;
                for (i, b) in children.iter().enumerate().skip(1) {
                    path.steps.push(Step::Details(i));
                    total += font_px + estimate_block_body(b, path, font_px, line_height, inner_w, scales, code_look);
                    path.steps.pop();
                }
                total
            }
        }
        Block::MathDisplay { tex } => {
            let rows = tex.matches("\\\\").count() as f32;
            font_px * 2.4 + rows * (font_px * 1.4)
        }
        Block::Columns(cols) => {
            let shares: Vec<Option<f32>> = cols.iter().map(|c| c.width_share()).collect();
            let (widths, stacked) = marklore_core::columns::widths(&shares, eff_w);
            let mut heights = Vec::with_capacity(cols.len());
            for ((ci, c), cw) in cols.iter().enumerate().zip(widths) {
                let mut h = 0.0f32;
                for (bi, b) in c.blocks.iter().enumerate() {
                    path.steps.push(Step::Column(ci, bi));
                    h += estimate_block_body(b, path, font_px, line_height, cw, scales, code_look);
                    path.steps.pop();
                }
                heights.push(h);
            }
            if stacked { heights.into_iter().sum::<f32>() } else { heights.into_iter().fold(0.0f32, f32::max) }.max(font_px * line_height)
        }
        Block::Raw { kind, source, .. } => match kind {
            RawKind::FrontMatter => 40.0,
            RawKind::Rule => font_px * 1.5,
            RawKind::Code => marklore_core::codeblock::parse(source)
                .map_or(font_px * line_height, |code| code_card_height(source, &code, code_look(path, &code), font_px, eff_w)),
            RawKind::Table => {
                let non_empty = source.lines().filter(|l| !l.trim().is_empty()).count();
                let rows = non_empty.saturating_sub(1).max(1) as f32;
                rows * (font_px * 2.1) + font_px * 0.5
            }
            RawKind::Html => {
                if is_html_image_block(source) {
                    48.0
                } else if source.trim().starts_with("<!--") {
                    0.0
                } else {
                    source.lines().count().max(1) as f32 * font_px * line_height
                }
            }
            RawKind::Quote | RawKind::IndexRun | RawKind::Other => {
                source.lines().count().max(1) as f32 * (font_px * 0.85 * 1.5) + font_px * 0.5
            }
        },
    }
}

fn estimate_inlines_height(inlines: &[Inline], fs: f32, line_height: f32, eff_w: f32) -> f32 {
    let cap_em = (eff_w / fs.max(1.0)).max(1.0);
    let mut lines = 1usize;
    let mut line_em = 0.0f32;
    estimate_inlines_walk(inlines, cap_em, &mut lines, &mut line_em);
    lines as f32 * fs * line_height
}

/// The width of one line of `text`, estimated without shaping it.
pub(crate) fn text_width_hint(text: &str, font_px: f32) -> f32 {
    text_em(text) * font_px
}

fn text_em(text: &str) -> f32 {
    text.chars().map(|c| if c >= '\u{2E80}' { 1.0 } else { 0.52 }).sum()
}

fn code_em(text: &str) -> f32 {
    text.chars().map(|c| if c >= '\u{2E80}' { 1.0 } else { 0.58 }).sum()
}

/// The rows `text` takes as code that wraps at `cap_em`, or does not wrap.
pub(crate) fn code_rows(text: &str, cap_em: Option<f32>) -> usize {
    let rows = |line: &str| {
        let mut rows = 1;
        if let Some(cap_em) = cap_em {
            push_em(code_em(line), cap_em.max(1.0), &mut rows, &mut 0.0);
        }
        rows
    };
    text.split('\n').map(rows).sum()
}

/// Puts `em` more after `line_em` in the last of `lines`, `cap_em` wide.
fn push_em(em: f32, cap_em: f32, lines: &mut usize, line_em: &mut f32) {
    if *line_em > 0.0 && *line_em + em > cap_em {
        let extra = ((*line_em + em) / cap_em).floor() as usize;
        *lines += extra.max(1);
        *line_em = (*line_em + em) % cap_em;
    } else if em > cap_em {
        let extra = (em / cap_em).floor() as usize;
        *lines += extra;
        *line_em = em % cap_em;
    } else {
        *line_em += em;
    }
}

fn estimate_inlines_walk(
    inlines: &[Inline],
    cap_em: f32,
    lines: &mut usize,
    line_em: &mut f32,
) {
    for inl in inlines {
        match inl {
            Inline::Text { text, .. } => {
                push_em(text_em(text), cap_em, lines, line_em);
            }
            Inline::Code { text, .. } => {
                push_em(code_em(text), cap_em, lines, line_em);
            }
            Inline::Math { tex, .. } => {
                let em = tex.chars().count() as f32 * 0.55 + 0.5;
                push_em(em, cap_em, lines, line_em);
            }
            Inline::Link { children, .. } | Inline::Html { children, .. } => {
                estimate_inlines_walk(children, cap_em, lines, line_em);
            }
            Inline::Raw { source } => {
                let em = source.chars().count() as f32 * 0.52;
                push_em(em, cap_em, lines, line_em);
            }
            Inline::SoftBreak | Inline::HardBreak => {
                *lines += 1;
                *line_em = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        block_height_hint, block_height_hint_for, estimate_block_heights, list_child_gap, list_item_gap, list_item_height_hint, places,
        read_only_code,
    };
    use crate::rawdraw::codetoolbar::CodeLook;
    use marklore_core::codeblock::CodeBlock;
    use marklore_core::edit::TextPath;
    use marklore_core::details::Fold;
    use marklore_core::model::{Block, Inline, ListItem, Marks, RawKind};

    fn para(text: &str) -> Block {
        Block::Paragraph(vec![Inline::Text {
            text: text.to_string(),
            marks: Marks::default(),
        }])
    }

    /// `marklore-core`'s table of note titles, as the window lays the blocks out.
    #[test]
    fn note_title() {
        for row in include_str!("../../marklore-core/tests/fixtures/rules/note-title.tsv").lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            let doc = marklore_core::Document::open(&row[1].replace('␊', "\n"));
            let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
            let title = places(&refs, 16.0).iter().position(|p| p.title);
            assert_eq!(title, row[2].parse().ok(), "{}", row[0]);
        }
    }

    #[test]
    fn lines_of_anchors_take_no_room() {
        for anchors in ["<a id=\"x\"></a>", "<a id=\"x\"></a>\n<a name=\"y\"></a>", "<a id = \"x\"></a>"] {
            let doc = marklore_core::Document::open(&format!("a\n\n{anchors}\n\nb\n"));
            let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
            let anchor: Vec<bool> = places(&refs, 16.0).iter().map(|p| p.anchor).collect();
            assert_eq!(anchor, [false, true, false], "{anchors}");
            // The links to the anchor are counted beside the text it marks.
            assert!(crate::backlinks::block_can_have_backlink_badge(&doc, 2), "{anchors}");
        }
    }

    /// The card of a code block in a text of 16 px, 680 px wide. Around the code
    /// Standard has 2 px of border, 8 of bar padding, 26 of buttons and a line
    /// (37), and 30 of padding; Compact 2 and a bar of 27, and 26. A row of code
    /// is 16 * 0.84 * 1.65 (or 1.5) px.
    #[test]
    fn a_code_block_is_as_high_as_what_is_drawn_of_it() {
        use crate::settings::ReadingStyle::{Compact, Standard};
        let lines = |n: usize| (0..n).map(|i| format!("x{i}\n")).collect::<String>();
        let twenty = format!("```rust\n{}```", lines(20));
        let long = format!("```\n{}\n```", "a".repeat(2000));
        let table = [
            ("three lines", Standard, "```rust\na\nb\nc\n```", 67.0 + 3.0 * 22.176),
            ("a fence of tildes", Standard, "~~~\na\nb\nc\n~~~", 67.0 + 3.0 * 22.176),
            ("indented code", Standard, "    a\n    b\n    c", 67.0 + 3.0 * 22.176),
            ("a fence left open", Standard, "```rust\na\nb\nc", 67.0 + 3.0 * 22.176),
            ("an empty block", Standard, "```\n```", 67.0 + 22.176),
            ("twenty lines", Standard, twenty.as_str(), 67.0 + 20.0 * 22.176),
            ("twenty lines", Compact, twenty.as_str(), 55.0 + 20.0 * 20.16),
            // 1160 em of characters in rows of 646 / 13.44 = 48.07 em.
            ("a long line", Standard, long.as_str(), 67.0 + 25.0 * 22.176),
            // The figure is 120 px high at least, with 12 px of padding on each side.
            ("a diagram", Standard, "```mermaid\ngraph TD\nA-->B\n```", 37.0 + 144.0),
            ("a diagram after tildes", Standard, "~~~mermaid\ngraph TD\nA-->B\n~~~", 37.0 + 144.0),
            ("a diagram in capitals", Standard, "```MERMAID\ngraph TD\nA-->B\n```", 37.0 + 144.0),
            ("another language", Standard, "```mermaidjs\na\nb\nc\n```", 67.0 + 3.0 * 22.176),
        ];
        for (what, reading_style, source, expected) in table {
            crate::settings::set(crate::settings::Settings { reading_style, ..crate::settings::Settings::default() });
            let h = block_height_hint(&Block::raw(source.to_string(), RawKind::Code), 16.0, 1.7, 680.0);
            assert!((h - expected).abs() < 0.1, "{what}: {h} for {expected}");
        }
    }

    #[test]
    fn a_code_block_is_as_high_as_its_view_shows_it() {
        let long = format!("```\n{}\n```", "a".repeat(2000));
        let many = format!("```rust\n{}```", "a\n".repeat(40));
        let diagram = "```mermaid\ngraph TD\nA-->B\n```";
        let height = |source: &str, change: fn(&mut CodeLook)| {
            let look = |_: &TextPath, block: &CodeBlock| {
                let mut look = CodeLook::read_only(block, 16.0, 0.0, 1.0);
                change(&mut look);
                look
            };
            block_height_hint_for(&Block::raw(source.to_string(), RawKind::Code), TextPath::top(0), 16.0, 1.7, 680.0, &look)
        };
        for (what, h, expected) in [
            ("a line that does not wrap", height(&long, |look| look.wrap = false), 67.0 + 22.176),
            // 18 em of the code are seen.
            ("folded code", height(&many, |_| {}), 37.0 + 16.0 * 0.84 * 18.0),
            ("the same unfolded", height(&many, |look| look.cut_h = None), 67.0 + 40.0 * 22.176),
            ("a fold on its way", height(&many, |look| look.cut_h = Some(300.0)), 337.0),
            ("the text of a diagram", height(diagram, |look| look.viewport_h = None), 67.0 + 2.0 * 22.176),
        ] {
            assert!((h - expected).abs() < 0.1, "{what}: {h} for {expected}");
        }
    }

    /// A long block in Read is estimated folded, and at its own place in a list.
    #[cfg(feature = "shot")]
    #[test]
    fn a_note_is_estimated_with_the_folds_it_has() {
        let mut cx = gpui::TestAppContext::single();
        let code = "a\n".repeat(40);
        let nested = "  a\n".repeat(40);
        let text = format!("```rust\n{code}```\n\n- item\n\n  ```rust\n{nested}  ```\n");
        let ed = cx.update(|cx| crate::editor::state_tests::test_editor("Note.md".into(), &text, cx));
        let in_list = TextPath { steps: vec![marklore_core::edit::Step::List(0, 1)], ..TextPath::top(1) };
        cx.update(|cx| {
            ed.update(cx, |e, _| {
                let refs: Vec<Block> = e.doc.blocks.iter().map(|entry| entry.block.clone()).collect();
                let heights = |e: &crate::editor::Editor| {
                    [0, 1].map(|i| {
                        block_height_hint_for(&refs[i], TextPath::top(i), 16.0, 1.7, 680.0, &|path, block| e.code_look(path, block))
                    })
                };
                e.editable = true;
                let whole = heights(e);
                e.editable = false;
                let folded = heights(e);
                assert!(e.set_code_open(&in_list, true), "the code in the item");
                let opened = heights(e);
                let hidden = 30.0 + 40.0 * 22.176 - 16.0 * 0.84 * 18.0;
                for (what, got, expected) in [
                    ("the first block folds", whole[0] - folded[0], hidden),
                    ("the one in the item folds", whole[1] - folded[1], hidden),
                    ("only that one is opened", opened[0], folded[0]),
                    ("as high as before", opened[1], whole[1]),
                ] {
                    assert!((got - expected).abs() < 0.1, "{what}: {got} for {expected}");
                }
            })
        });
    }

    #[test]
    fn height_estimates_scale_across_block_kinds() {
        let short_h = Block::Heading {
            level: 2,
            content: vec![Inline::Text {
                text: "Heading".to_string(),
                marks: Marks::default(),
            }],
        };
        let long_p = para(&"word ".repeat(120));
        let mut code_src = String::from("```rust\n");
        for i in 0..35 {
            code_src.push_str(&format!("let x_{i} = {i};\n"));
        }
        code_src.push_str("```");
        let code = Block::raw(code_src, RawKind::Code);

        let mut table_src = String::from("| A | B |\n| :--- | :--- |\n");
        for i in 0..12 {
            table_src.push_str(&format!("| r{i} | v{i} |\n"));
        }
        let table = Block::raw(table_src, RawKind::Table);
        let math = Block::MathDisplay {
            tex: "a = b \\\\ c = d \\\\ e = f".to_string(),
        };
        let list = Block::List {
            start: None,
            marker: '-',
            tight: true,
            items: (0..4).map(|i| ListItem::new(None, vec![para(&format!("item {i}"))])).collect(),
        };
        let folded = Block::Details {
            fold: Fold {
                id: marklore_core::BlockId::new(),
                head: "<details><summary>".into(),
                tail: "</summary>".into(),
                close: "</details>".into(),
                open: false,
                folded: true,
            },
            children: vec![para("summary"), long_p.clone()],
        };
        let open = Block::Details {
            fold: Fold {
                id: marklore_core::BlockId::new(),
                head: "<details open><summary>".into(),
                tail: "</summary>".into(),
                close: "</details>".into(),
                open: true,
                folded: false,
            },
            children: vec![para("summary"), long_p.clone()],
        };

        let blocks = [&short_h, &long_p, &code, &table, &math, &list, &folded, &open];
        let p = places(&blocks, 16.0);
        let h = estimate_block_heights(
            &blocks,
            &p,
            16.0,
            1.7,
            680.0,
            0.0,
            |_| 0.0,
            |_, anchor| super::undrawn_row_height(anchor, false, false, false),
            &read_only_code(16.0),
        );
        assert_eq!(h.len(), blocks.len());
        assert!(h[0] < h[1], "short heading {:?} < long para {:?}", h[0], h[1]);
        assert!(h[2] > h[1], "35-line code {:?} > long para {:?}", h[2], h[1]);
        assert!(h[3] > h[0] * 3.0, "13-row table {:?} should be tall", h[3]);
        assert!(h[4] > gpui::px(60.0), "3-row display math {:?}", h[4]);
        assert!(h[5] > gpui::px(90.0), "4-item list {:?}", h[5]);
        assert!(h[7] > h[6], "open details {:?} > folded {:?}", h[7], h[6]);
    }

    #[test]
    fn undrawn_row_height_and_estimates_skip_hidden_rows_and_use_page_padding() {
        use super::undrawn_row_height;
        use gpui::px;

        assert_eq!(undrawn_row_height(true, false, false, false), Some(px(0.0)));
        assert_eq!(undrawn_row_height(false, true, false, false), Some(px(0.0)));
        assert_eq!(undrawn_row_height(false, true, true, true), Some(px(0.0)));
        assert_eq!(undrawn_row_height(false, false, true, false), Some(px(0.0)));
        assert_eq!(undrawn_row_height(false, false, true, true), None);
        assert_eq!(undrawn_row_height(false, false, false, false), None);

        let a = para("First visible paragraph.");
        let b = para("Folded paragraph.");
        let c = para("Deferred footnote definition.");
        let d = para("Trailing footnote carrier.");
        let blocks = [&a, &b, &c, &d];
        let p = places(&blocks, 16.0);
        let h_no_pad = estimate_block_heights(
            &blocks,
            &p,
            16.0,
            1.7,
            680.0,
            0.0,
            |_| 0.0,
            |ix, anchor| undrawn_row_height(anchor, ix == 1, ix >= 2, ix == 3),
            &read_only_code(16.0),
        );
        let h_padded = estimate_block_heights(
            &blocks,
            &p,
            16.0,
            1.7,
            680.0,
            40.0,
            |ix| if ix == 3 { 80.0 } else { 0.0 },
            |ix, anchor| undrawn_row_height(anchor, ix == 1, ix >= 2, ix == 3),
            &read_only_code(16.0),
        );
        let added = |ix: usize| f32::from(h_padded[ix] - h_no_pad[ix]);
        assert!((added(0) - 40.0).abs() < 0.001, "{}", added(0));
        assert_eq!(h_padded[1], px(0.0));
        assert_eq!(h_padded[2], px(0.0));
        assert!(h_no_pad[3] > px(0.0));
        assert!((added(3) - 80.0).abs() < 0.001, "{}", added(3));
    }

    #[test]
    fn places_cache_sync_matches_full_recompute() {
        use super::{EditTouch, PlacesCache};
        use marklore_core::doc::Document;

        let check_sync = |cache: &mut PlacesCache,
                          places: &mut Vec<super::Place>,
                          doc: &Document,
                          font_px: f32,
                          srev: u64,
                          touch: Option<EditTouch>,
                          prev_rev: u64,
                          doc_rev: u64| {
            let changed = cache.sync(&doc.blocks, font_px, srev, touch, prev_rev, doc_rev, places);
            let refs: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
            let full = super::places(&refs, font_px);
            assert_eq!(places.len(), full.len());
            for (i, (a, b)) in places.iter().zip(full.iter()).enumerate() {
                assert_eq!(
                    (a.indent, a.space_above, a.title, a.anchor),
                    (b.indent, b.space_above, b.title, b.anchor),
                    "mismatch at block {i}"
                );
            }
            changed
        };

        let mut doc = Document::open("# Title\n\n## Sec\n\nFirst para.\n\nSecond para.\n\nThird para.\n");
        let (mut cache, mut pl) = PlacesCache::init(&doc.blocks, 16.0, 1);

        // 1. Plain paragraph edit -> no-op fast path.
        doc.blocks[2].block = para("First para edited.");
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 2 }), 1, 2);
        assert!(ch.is_empty());

        // 2. Paragraph -> image paragraph (same Sig::Body, different margins).
        doc.blocks[2].block = Block::Paragraph(vec![Inline::Raw {
            source: "![alt](img.png)".to_string(),
        }]);
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 3 }), 2, 3);
        assert!(!ch.is_empty());

        // 3. Last body block -> Rule at end of top-level section (its own margins).
        doc.blocks[4].block = Block::raw("---", RawKind::Rule);
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 4, old_hi: 5, new_hi: 5, rev: 4 }), 3, 4);
        assert!(!ch.is_empty());

        // 4. Paragraph -> Heading (Sig change fallback).
        doc.blocks[3].block = Block::Heading {
            level: 3,
            content: vec![Inline::Text { text: "Sub".to_string(), marks: Marks::default() }],
        };
        let _ = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 3, old_hi: 4, new_hi: 4, rev: 5 }), 4, 5);

        // 5. Heading level change.
        doc.blocks[3].block = Block::Heading {
            level: 2,
            content: vec![Inline::Text { text: "Sub".to_string(), marks: Marks::default() }],
        };
        let _ = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 3, old_hi: 4, new_hi: 4, rev: 6 }), 5, 6);

        // 6. Anchor toggle.
        doc.blocks[2].block = Block::raw("<a id=\"x\"></a>", RawKind::Html);
        let _ = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 7 }), 6, 7);

        // 7. Splice body blocks (Enter split + 20-block paste) inside section and at EOF.
        doc.blocks[2].block = para("Normal");
        let _ = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 8 }), 7, 8);
        doc.blocks.splice(2..3, (0..21).map(|k| marklore_core::Entry::new(para(&format!("P{k}")), None)));
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 23, rev: 9 }), 8, 9);
        assert!(ch.is_empty());
        let last_ix = doc.blocks.len() - 1;
        doc.blocks.splice(last_ix..last_ix + 1, [
            marklore_core::Entry::new(para("Last A"), None),
            marklore_core::Entry::new(para("Last B"), None),
        ]);
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: last_ix, old_hi: last_ix + 1, new_hi: last_ix + 2, rev: 10 }), 9, 10);
        assert_eq!(ch, vec![last_ix]);
        let end_ix = doc.blocks.len() - 1;
        doc.blocks.splice(end_ix..end_ix + 1, [
            marklore_core::Entry::new(para("Last B1"), None),
            marklore_core::Entry::new(para("Last B2"), None),
        ]);
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 1, Some(EditTouch { lo: end_ix, old_hi: end_ix + 1, new_hi: end_ix + 2, rev: 11 }), 10, 11);
        assert!(ch.is_empty());

        // 8. Font size change.
        let _ = check_sync(&mut cache, &mut pl, &doc, 20.0, 1, None, 11, 11);

        // 9. Settings rev change.
        let _ = check_sync(&mut cache, &mut pl, &doc, 20.0, 2, None, 11, 11);

        // 10. Consecutive MathDisplay pair sync.
        doc.blocks[2].block = Block::MathDisplay { tex: "x=1".into() };
        let _ = check_sync(&mut cache, &mut pl, &doc, 16.0, 2, Some(EditTouch { lo: 2, old_hi: 3, new_hi: 3, rev: 12 }), 11, 12);
        doc.blocks[3].block = Block::MathDisplay { tex: "y=2".into() };
        let ch = check_sync(&mut cache, &mut pl, &doc, 16.0, 2, Some(EditTouch { lo: 3, old_hi: 4, new_hi: 4, rev: 13 }), 12, 13);
        assert!(!ch.is_empty());
    }

    #[test]
    fn display_math_spacing_is_uniform_across_paragraphs_lists_and_pairs() {
        let p1 = para("before");
        let m1 = Block::MathDisplay { tex: "x=1".into() };
        let m2 = Block::MathDisplay { tex: "y=2".into() };
        let p2 = para("after");
        let list_with_math = Block::List {
            start: None,
            marker: '-',
            tight: false,
            items: vec![
                ListItem::new(None, vec![para("item1"), m1.clone(), para("item1-after")]),
                ListItem::new(None, vec![para("item2"), m2.clone()]),
                ListItem::new(None, vec![para("item3"), m1.clone()]),
            ],
        };
        let rs = crate::settings::current().reading_style;
        let blocks = [&p1, &m1, &m2, &p2, &list_with_math, &p2];
        let pl = places(&blocks, 16.0);
        assert!((pl[1].space_above - rs.math_gap_em() * 16.0).abs() < 1e-4);
        assert!((pl[2].space_above - rs.math_pair_gap_em() * 16.0).abs() < 1e-4);
        assert!((pl[3].space_above - rs.math_gap_em() * 16.0).abs() < 1e-4);
        assert!((pl[5].space_above - rs.math_gap_em() * 16.0).abs() < 1e-4);
        if let Block::List { items, .. } = &list_with_math {
            assert!((list_child_gap(&items[0].blocks[0], &items[0].blocks[1], rs, 16.0) - rs.math_gap_em() * 16.0).abs() < 1e-4);
            assert!((list_child_gap(&items[0].blocks[1], &items[0].blocks[2], rs, 16.0) - rs.math_gap_em() * 16.0).abs() < 1e-4);
            assert!((list_item_gap(&items[1], &items[2], rs, 16.0) - rs.math_gap_em() * 16.0).abs() < 1e-4);
        }
    }

    /// The gaps of an item not yet shown are those it is drawn with.
    #[test]
    fn list_item_estimates_have_the_gaps_of_the_drawing() {
        let n = 16.0;
        let rs = crate::settings::current().reading_style;
        let math = Block::MathDisplay { tex: "x=1".into() };
        let items = vec![
            ListItem::new(None, vec![para("one")]),
            ListItem::new(None, vec![para("two")]),
            ListItem::new(None, vec![para("three"), para("more")]),
            ListItem::new(None, vec![para("four"), math.clone()]),
            ListItem::new(None, vec![para("five")]),
        ];
        let hint = |i: usize| list_item_height_hint(&items, i, n, 1.7, 680.0);
        let line = hint(0);
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} for {b}");
        near(hint(1) - line, list_item_gap(&items[0], &items[1], rs, n));
        near(
            hint(2) - 2.0 * line,
            list_item_gap(&items[1], &items[2], rs, n) + list_child_gap(&items[2].blocks[0], &items[2].blocks[1], rs, n),
        );
        near(hint(4) - line, list_item_gap(&items[3], &items[4], rs, n));
        assert!(hint(4) > hint(1), "a formula before it takes more room");
    }

    #[test]
    fn large_hinted_list_reports_zero_idle_unmeasured_unless_unknown_spliced() {
        use gpui::{ListAlignment, ListState, px};
        let small = ListState::new(12, ListAlignment::Top, px(0.))
            .measure_in_idle_frames()
            .with_item_height_hints(std::iter::repeat_n(px(20.), 12));
        assert_eq!(small.idle_unmeasured(), 12);

        let large = ListState::new(300, ListAlignment::Top, px(0.))
            .measure_in_idle_frames()
            .with_item_height_hints(std::iter::repeat_n(px(20.), 300));
        assert_eq!(large.idle_unmeasured(), 0);
        large.splice(10..11, 2);
        assert_eq!(large.idle_unmeasured(), 2);
    }
}
