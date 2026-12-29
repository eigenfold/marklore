//! Pre-shapes upcoming scroll blocks off the UI thread into GPUI's shared
//! `RecentShapes` cache so first-time scroll frames avoid DirectWrite stalls.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use gpui::{
    App, BackgroundTextShaper, Font, FontStyle, FontWeight, Hsla, ListState, Pixels,
    StrikethroughStyle, TextRun, UnderlineStyle, WeakEntity, px,
};
use marklore_core::edit::{ATOM, Flat};
use marklore_core::rawview::{InlineAtom, RawView, inline_atom, parse as parse_raw};
use marklore_core::read::{with_cjk_emphasis, with_ref_defs_arc};
use marklore_core::refdefs::RefDefs;
use marklore_core::{Block, Inline, Marks, RawKind};
use marklore_math::{DisplayItem, DisplayList};

use crate::editor::Editor;
use crate::htmlstyle::{ResolvedHtmlStyle, resolve_html_marks};
use crate::settings::{Settings, revision as settings_revision};
use crate::textblock::{TextStyle, apply_strong_font, inline_code_metrics_scaled, stroke_thickness};
use crate::theme::{Theme, current as current_theme, palette_for};

const LOOKAHEAD_BLOCKS: usize = 48;
const RASTER_LOOKAHEAD_BLOCKS: usize = LOOKAHEAD_BLOCKS;
const INITIAL_BATCH_SIZE: usize = 48;
const BATCH_SIZE: usize = 16;
const MAX_IN_FLIGHT: usize = 1;

type PrefetchSig = (u64, u64, bool, u32, u64, u32);

pub(crate) struct ScrollPrefetch {
    epoch: Arc<AtomicU64>,
    in_flight: Arc<AtomicUsize>,
    sig: Option<PrefetchSig>,
    initial_warmed: bool,
    queued: Range<usize>,
    tasks: VecDeque<(Arc<AtomicBool>, gpui::Task<()>)>,
}

impl Default for ScrollPrefetch {
    fn default() -> Self {
        Self {
            epoch: Arc::new(AtomicU64::new(0)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            sig: None,
            initial_warmed: false,
            queued: 0..0,
            tasks: VecDeque::new(),
        }
    }
}

struct InFlightGuard(Arc<AtomicUsize>, Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        self.1.store(true, Ordering::Release);
    }
}

impl ScrollPrefetch {
    pub(crate) fn cancel(&mut self) {
        self.epoch.fetch_add(1, Ordering::Release);
        self.queued = 0..0;
        self.tasks.clear();
    }

    pub(crate) fn mark_initial_warm_once(&mut self) -> bool {
        if self.initial_warmed {
            return false;
        }
        self.initial_warmed = true;
        true
    }

    pub(crate) fn prefetch_ahead(
        &mut self,
        list: &ListState,
        editor: &WeakEntity<Editor>,
        down: bool,
        shaper: &BackgroundTextShaper,
        preraster: (f32, Option<bool>),
        cx: &App,
    ) {
        let Some(ed_entity) = editor.upgrade() else {
            return;
        };
        let ed = ed_entity.read(cx);
        let count = ed.doc.blocks.len();
        if count == 0 {
            return;
        }
        let theme = current_theme();
        let broken = ed.broken_link_dests();
        let (scale_factor, subpixel_override) = preraster;
        let sig: PrefetchSig = (
            ed.doc_rev(),
            settings_revision(),
            theme.is_dark(),
            f32::from(ed.style.size).to_bits(),
            broken.key(),
            scale_factor.to_bits(),
        );
        if self.sig != Some(sig) {
            self.cancel();
            self.sig = Some(sig);
        }
        self.tasks.retain(|(done, _)| !done.load(Ordering::Acquire));

        let top_ix = list.logical_scroll_top().item_ix.min(count);
        let target = if down {
            top_ix..(top_ix + LOOKAHEAD_BLOCKS).min(count)
        } else {
            top_ix.saturating_sub(LOOKAHEAD_BLOCKS)..top_ix
        };
        if target.is_empty() {
            return;
        }
        if self.queued.is_empty()
            || target.start >= self.queued.end
            || target.end <= self.queued.start
        {
            self.queued = if down {
                target.start..target.start
            } else {
                target.end..target.end
            };
        }

        while self.in_flight.load(Ordering::Acquire) < MAX_IN_FLIGHT {
            let step = if self.queued.is_empty() {
                INITIAL_BATCH_SIZE
            } else {
                BATCH_SIZE
            };
            let batch_range = if down {
                let start = self.queued.end.max(target.start);
                if start >= target.end {
                    break;
                }
                let end = (start + step).min(target.end);
                self.queued = self.queued.start.min(start)..end;
                start..end
            } else {
                let end = self.queued.start.min(target.end);
                if end <= target.start {
                    break;
                }
                let start = end.saturating_sub(step).max(target.start);
                self.queued = start..self.queued.end.max(end);
                start..end
            };
            let dist = if down {
                batch_range.start.saturating_sub(top_ix)
            } else {
                top_ix.saturating_sub(batch_range.end)
            };
            let do_preraster = dist < RASTER_LOOKAHEAD_BLOCKS;

            let blocks: Vec<Block> = ed.doc.blocks[batch_range]
                .iter()
                .map(|entry| entry.block.clone())
                .collect();
            let ctx = PrefetchContext {
                shaper: shaper.clone(),
                style: ed.style.clone(),
                cfg: crate::settings::current(),
                theme,
                ref_defs: Arc::clone(ed.doc.ref_defs_arc()),
                is_read: ed.modes.is_read(),
                cjk_emph: marklore_core::read::cjk_emphasis(),
                broken_links: broken
                    .dests()
                    .filter(|s| !s.is_empty())
                    .map(|rc| Arc::new((**rc).clone())),
                scale_factor,
                subpixel_override,
                preraster: do_preraster,
                my_epoch: self.epoch.load(Ordering::Acquire),
                epoch: Arc::clone(&self.epoch),
            };
            let done = Arc::new(AtomicBool::new(false));
            let guard_done = Arc::clone(&done);
            let in_flight = Arc::clone(&self.in_flight);
            in_flight.fetch_add(1, Ordering::AcqRel);
            let task = cx.background_executor().spawn(async move {
                let _guard = InFlightGuard(in_flight, guard_done);
                preshape_blocks(&blocks, &ctx);
            });
            self.tasks.push_back((done, task));
        }
    }
}

struct PrefetchContext {
    shaper: BackgroundTextShaper,
    style: TextStyle,
    cfg: Settings,
    theme: Theme,
    ref_defs: Arc<RefDefs>,
    is_read: bool,
    cjk_emph: bool,
    broken_links: Option<Arc<HashSet<String>>>,
    scale_factor: f32,
    subpixel_override: Option<bool>,
    preraster: bool,
    my_epoch: u64,
    epoch: Arc<AtomicU64>,
}

impl PrefetchContext {
    fn cancelled(&self) -> bool {
        self.epoch.load(Ordering::Acquire) != self.my_epoch
    }

    fn emit_line(&self, text: &str, size: Pixels, runs: &[TextRun]) {
        if self.cancelled() {
            return;
        }
        if self.preraster {
            self.shaper.preshape_and_preraster_line(
                text,
                size,
                runs,
                self.scale_factor,
                self.subpixel_override,
                &|| self.cancelled(),
            );
        } else {
            self.shaper.preshape_line(text, size, runs);
        }
    }
}

fn preshape_blocks(blocks: &[Block], ctx: &PrefetchContext) {
    with_cjk_emphasis(ctx.cjk_emph, || {
        with_ref_defs_arc(&ctx.ref_defs, || {
            for block in blocks {
                if ctx.cancelled() {
                    return;
                }
                preshape_block(block, ctx);
            }
        });
    });
}

fn preshape_block(block: &Block, ctx: &PrefetchContext) {
    if ctx.cancelled() {
        return;
    }
    match block {
        Block::Paragraph(inlines) => {
            let flat = Flat::from_inlines(inlines);
            preshape_flat(&flat, &ctx.style, ctx.is_read, ctx);
        }
        Block::Heading { level, content } => {
            let flat = Flat::from_inlines(content);
            let hstyle = ctx.style.heading_for_cfg(*level, &ctx.cfg);
            preshape_flat(&flat, &hstyle, ctx.is_read, ctx);
        }
        Block::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    if ctx.cancelled() {
                        return;
                    }
                    preshape_block(b, ctx);
                }
            }
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            for b in children {
                if ctx.cancelled() {
                    return;
                }
                preshape_block(b, ctx);
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for b in &col.blocks {
                    if ctx.cancelled() {
                        return;
                    }
                    preshape_block(b, ctx);
                }
            }
        }
        Block::Raw { kind: RawKind::Table, source, .. } => {
            if let RawView::Table(t) = parse_raw(RawKind::Table, source) {
                let mut cell_style = ctx.style.clone();
                cell_style.line_height = ctx.cfg.table_line_height();
                let header_style = cell_style.table_header_for_cfg(&ctx.cfg);
                preshape_probe(&header_style, ctx);
                for cell in &t.header {
                    if ctx.cancelled() {
                        return;
                    }
                    let flat = Flat::from_inlines_with_refs(cell, &ctx.ref_defs);
                    preshape_flat(&flat, &header_style, ctx.is_read, ctx);
                }
                for row in &t.rows {
                    for cell in row {
                        if ctx.cancelled() {
                            return;
                        }
                        let flat = Flat::from_inlines_with_refs(cell, &ctx.ref_defs);
                        preshape_flat(&flat, &cell_style, ctx.is_read, ctx);
                    }
                }
            }
        }
        Block::Raw { kind: RawKind::Quote, source, .. } => {
            if let RawView::Quote(blocks) = parse_raw(RawKind::Quote, source) {
                for b in &blocks {
                    if ctx.cancelled() {
                        return;
                    }
                    preshape_block(b, ctx);
                }
            }
        }
        Block::Raw { kind: RawKind::Code, source, .. } => {
            if let RawView::Code { lang, code } = parse_raw(RawKind::Code, source) {
                preshape_code(lang.as_deref(), &code, ctx);
            }
        }
        Block::MathDisplay { tex } => {
            preshape_formula(tex, true, &ctx.style, ctx);
        }
        Block::Raw { .. } => {}
    }
}

/// Mixed CJK + Latin sample that warms both font faces (not interface text).
const PROBE: &str = "国g"; // i18n-ignore

fn preshape_probe(style: &TextStyle, ctx: &PrefetchContext) {
    let sw = ctx.cfg.serif_weights_active();
    let run = [make_run(PROBE.len(), style.font.clone(), style.color)];
    if let Some(split) = crate::fonts::apply_serif_cjk_weights(PROBE, &run, sw) {
        ctx.emit_line(PROBE, style.size, &split);
    } else {
        ctx.emit_line(PROBE, style.size, &run);
    }
}

fn preshape_code(lang: Option<&str>, code: &str, ctx: &PrefetchContext) {
    if ctx.cancelled() || code.is_empty() {
        return;
    }
    let spans = crate::codeedit::prewarm_highlight_code(lang, code);
    let pal = palette_for(ctx.theme);
    let code_size = ctx.style.size * crate::codeedit::CODE_SIZE;
    let sw = ctx.cfg.serif_weights_active();
    let probe_run = [make_run(PROBE.len(), ctx.style.mono.clone(), pal.code_ink)];
    if let Some(split) = crate::fonts::apply_serif_cjk_weights(PROBE, &probe_run, sw) {
        ctx.emit_line(PROBE, code_size, &split);
    } else {
        ctx.emit_line(PROBE, code_size, &probe_run);
    }
    let mut line_start = 0usize;
    let mut runs: Vec<TextRun> = Vec::new();
    let mut cuts: Vec<usize> = Vec::new();
    for raw_line in code.split('\n') {
        if ctx.cancelled() {
            return;
        }
        let line_end = line_start + raw_line.len();
        if !raw_line.is_empty() {
            runs.clear();
            cuts.clear();
            cuts.push(line_start);
            cuts.push(line_end);
            let first_ix = spans.partition_point(|sp| sp.range.end <= line_start);
            for sp in &spans[first_ix..] {
                if sp.range.start >= line_end {
                    break;
                }
                if sp.range.start > line_start {
                    cuts.push(sp.range.start);
                }
                if sp.range.end < line_end {
                    cuts.push(sp.range.end);
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            let mut sp_ix = first_ix;
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                while sp_ix < spans.len() && spans[sp_ix].range.end <= a {
                    sp_ix += 1;
                }
                let active = spans
                    .get(sp_ix)
                    .filter(|sp| sp.range.start <= a && b <= sp.range.end);
                let mut font = ctx.style.mono.clone();
                let mut color = pal.code_ink;
                if let Some(sp) = active {
                    color = crate::codeedit::code_span_color(sp);
                    if sp.bold {
                        font.weight = FontWeight::BOLD;
                    }
                    if sp.italic {
                        font.style = FontStyle::Italic;
                    }
                }
                runs.push(make_run(b - a, font, color));
            }
            if let Some(split) = crate::fonts::apply_serif_cjk_weights(raw_line, &runs, sw) {
                ctx.emit_line(raw_line, code_size, &split);
            } else {
                ctx.emit_line(raw_line, code_size, &runs);
            }
        }
        line_start = line_end + 1;
    }
}

fn preshape_formula(tex: &str, display: bool, style: &TextStyle, ctx: &PrefetchContext) {
    if ctx.cancelled() || tex.is_empty() {
        return;
    }
    let Some(f) = crate::formula::prewarm_formula(tex, display) else {
        return;
    };
    let body_px = f32::from(style.size);
    let em = body_px * marklore_math::scale(ctx.cfg.typeface.is_serif_pairing(), display);
    let mut seen: HashSet<(String, u32, u32)> = HashSet::new();
    preshape_display_list(&f.list, body_px, em, style, &mut seen, ctx);
    if let Some(tag) = &f.tag {
        preshape_display_list(tag, body_px, em, style, &mut seen, ctx);
    }
}

fn preshape_display_list(
    list: &DisplayList,
    body_px: f32,
    em: f32,
    style: &TextStyle,
    seen: &mut HashSet<(String, u32, u32)>,
    ctx: &PrefetchContext,
) {
    let mut buf = [0u8; 4];
    for item in &list.items {
        if ctx.cancelled() {
            return;
        }
        let DisplayItem::GlyphPath { scale, font, char_code, .. } = item else {
            continue;
        };
        let Some(ch) = char::from_u32(*char_code) else {
            continue;
        };
        let is_cjk = matches!(
            font.split_once('-').map_or(font.as_str(), |(fam, _)| fam),
            "CJK" | "Emoji"
        );
        let size = px(*scale as f32 * if is_cjk { body_px } else { em });
        let key = (font.clone(), *char_code, f32::from(size).to_bits());
        if !seen.insert(key) {
            continue;
        }
        let text = ch.encode_utf8(&mut buf);
        let run = make_run(text.len(), crate::formula::katex_font(font, &style.cjk), style.color);
        ctx.emit_line(text, size, &[run]);
    }
}

fn font_for_cfg(style: &TextStyle, m: Marks, cfg: &Settings) -> Font {
    let mut f = style.font.clone();
    if m.strong {
        apply_strong_font(&mut f, style.dpr, cfg);
    }
    if m.em {
        f.style = FontStyle::Italic;
    }
    f
}

fn make_run(len: usize, font: Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn collect_flat_lines<F>(
    flat: &Flat,
    style: &TextStyle,
    cfg: &Settings,
    theme: Theme,
    read: bool,
    broken_links: Option<&HashSet<String>>,
    mut emit: F,
) where
    F: FnMut(&str, Pixels, &[TextRun]),
{
    let text: Cow<'_, str> = if flat.text.contains('\n') {
        Cow::Owned(flat.text.replace('\n', " "))
    } else {
        Cow::Borrowed(flat.text.as_str())
    };
    let dark = theme.is_dark();
    let pal = palette_for(theme);
    let thick = stroke_thickness(style);
    let sw = cfg.serif_weights_active();

    let mut emit_shaped = |slice: &str, size: Pixels, runs: &[TextRun]| {
        if let Some(split) = crate::fonts::apply_serif_cjk_weights(slice, runs, sw) {
            emit(slice, size, &split);
        } else {
            emit(slice, size, runs);
        }
    };

    let mut object_at: Vec<usize> = Vec::new();
    let mut breaks: Vec<usize> = Vec::new();
    let mut objects = flat.objects().peekable();
    for (i, c) in text.char_indices() {
        if let Some((_, a)) = objects.next_if(|&(at, _)| at == i) {
            object_at.push(i);
            if matches!(a, Inline::HardBreak) {
                breaks.push(i);
            } else if let Inline::Raw { source } = a {
                if marklore_core::images::parse_inline_image(source).is_some() {
                    continue;
                }
                if read && matches!(inline_atom(source), InlineAtom::Break) {
                    breaks.push(i);
                }
            } else if let Inline::Code { text: code_text, marks } = a {
                let hs = resolve_html_marks(flat.html_marks_at_byte(i), style, dark);
                let (code_size, _, _) = inline_code_metrics_scaled(style, hs.size_scale);
                let mut font = style.mono.clone();
                if hs.bold.unwrap_or(marks.strong) {
                    font.weight = FontWeight::BOLD;
                }
                if hs.italic.unwrap_or(marks.em) {
                    font.style = FontStyle::Italic;
                }
                let link_meta = flat.link_at_byte(i);
                let in_link = link_meta.is_some();
                let is_broken =
                    link_meta.is_some_and(|lm| broken_links.is_some_and(|s| s.contains(&lm.dest)));
                let link_col = if is_broken { pal.broken_link_fg } else { style.link };
                let color = hs.color.unwrap_or(if in_link { link_col } else { style.color });
                let clean = code_text.replace('\n', " ");
                let mut r = make_run(clean.len(), font, color);
                if (in_link && !is_broken) || hs.underline == Some(true) {
                    let u_color = hs.color.unwrap_or(if in_link { link_col } else { color });
                    r.underline = Some(UnderlineStyle {
                        color: Some(u_color),
                        thickness: thick,
                        wavy: false,
                    });
                }
                if hs.strike.unwrap_or(marks.strike) {
                    r.strikethrough = Some(StrikethroughStyle {
                        thickness: thick,
                        color: Some(color),
                    });
                }
                emit_shaped(&clean, code_size, &[r]);
            }
        } else if c == '\n' {
            breaks.push(i);
        }
    }

    let mut shape_span = |from: usize, to: usize| {
        if from >= to {
            return;
        }
        let mut cuts: Vec<usize> = vec![from, to];
        let mut pos = 0;
        for &(len, _) in &flat.marks {
            pos += len;
            if pos > from && pos < to {
                cuts.push(pos);
            }
        }
        let mut lpos = 0;
        for (len, _) in &flat.links {
            lpos += *len;
            if lpos > from && lpos < to {
                cuts.push(lpos);
            }
        }
        let mut hpos = 0;
        for (len, _) in &flat.html_marks {
            hpos += *len;
            if hpos > from && hpos < to {
                cuts.push(hpos);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();

        let mut cur_key: Option<(f32, f32, bool, bool, Option<Hsla>)> = None;
        let mut cur_start = from;
        let mut cur_end = from;
        let mut cur_runs: Vec<TextRun> = Vec::new();
        let mut emit_group = |g_start: usize,
                          g_end: usize,
                          g_key: (f32, f32, bool, bool, Option<Hsla>),
                          g_runs: &[TextRun]| {
            if g_start >= g_end || g_runs.is_empty() {
                return;
            }
            let (scale, _, _, code, _) = g_key;
            let size = if code {
                inline_code_metrics_scaled(style, scale).0
            } else {
                style.size * scale
            };
            emit_shaped(&text[g_start..g_end], size, g_runs);
        };

        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let m = flat.marks_at(a + text[a..].chars().next().map(char::len_utf8).unwrap_or(0));
            let link_meta = (!m.src).then(|| flat.link_at_byte(a)).flatten();
            let in_link = link_meta.is_some();
            let is_broken =
                link_meta.is_some_and(|lm| broken_links.is_some_and(|s| s.contains(&lm.dest)));
            let hs = if m.src {
                ResolvedHtmlStyle::default()
            } else {
                resolve_html_marks(flat.html_marks_at_byte(a), style, dark)
            };
            let eff_marks = Marks {
                strong: hs.bold.unwrap_or(m.strong),
                em: hs.italic.unwrap_or(m.em),
                strike: hs.strike.unwrap_or(m.strike),
                ..m
            };
            let font = if hs.mono || m.code {
                let mut mf = style.mono.clone();
                if eff_marks.strong {
                    mf.weight = FontWeight::BOLD;
                }
                if eff_marks.em {
                    mf.style = FontStyle::Italic;
                }
                mf
            } else {
                font_for_cfg(style, eff_marks, cfg)
            };
            let link_col = if is_broken { pal.broken_link_fg } else { style.link };
            let base_color = hs.color.unwrap_or(if in_link { link_col } else { style.color });
            let mut r = make_run(b - a, font, base_color);
            r.background_color = if m.code { None } else { hs.bg };
            if (in_link && !is_broken) || hs.underline == Some(true) {
                let u_color = hs.color.unwrap_or(if in_link { link_col } else { base_color });
                r.underline = Some(UnderlineStyle {
                    color: Some(u_color),
                    thickness: thick,
                    wavy: false,
                });
            }
            if m.src {
                r.font = style.mono.clone();
                r.color = style.caret;
                r.background_color = Some(Hsla { a: 0.08, ..style.caret });
            }
            if eff_marks.strike && !m.src {
                r.strikethrough = Some(StrikethroughStyle {
                    thickness: thick,
                    color: Some(base_color),
                });
            }
            let key = (hs.size_scale, hs.y_offset_em, hs.kbd, m.code, hs.bg.filter(|_| m.code));
            if cur_key.is_some_and(|k| k != key) {
                emit_group(cur_start, cur_end, cur_key.unwrap(), &cur_runs);
                cur_runs.clear();
                cur_start = a;
            }
            if cur_key.is_none() {
                cur_start = a;
            }
            cur_key = Some(key);
            cur_end = b;
            cur_runs.push(r);
        }
        if let Some(key) = cur_key {
            emit_group(cur_start, cur_end, key, &cur_runs);
        }
    };

    let mut seg_start = 0usize;
    for b in breaks.into_iter().chain(std::iter::once(text.len())) {
        let mut start = seg_start;
        let lo = object_at.partition_point(|&at| at < seg_start);
        let hi = object_at.partition_point(|&at| at < b);
        for &at in &object_at[lo..hi] {
            shape_span(start, at);
            start = at + ATOM.len_utf8();
        }
        shape_span(start, b);
        seg_start = b + text[b..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
}

fn preshape_flat(flat: &Flat, style: &TextStyle, read: bool, ctx: &PrefetchContext) {
    let has_links = flat.links.iter().any(|(_, l)| l.is_some());
    let broken = if has_links { ctx.broken_links.as_deref() } else { None };
    collect_flat_lines(flat, style, &ctx.cfg, ctx.theme, read, broken, |slice, size, runs| {
        ctx.emit_line(slice, size, runs);
    });
    for (_, atom) in flat.objects() {
        if ctx.cancelled() {
            return;
        }
        if let Inline::Math { tex, .. } = atom {
            preshape_formula(tex, false, style, ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::{SERIF_CJK, SERIF_LATIN};
    use gpui::{FontFallbacks, SharedString, px};

    fn test_style() -> TextStyle {
        let font = Font {
            family: SERIF_LATIN.into(),
            weight: FontWeight(400.0),
            fallbacks: Some(FontFallbacks::from_fonts(vec![SERIF_CJK.to_string()])),
            ..Default::default()
        };
        let pal = palette_for(Theme::Light);
        TextStyle {
            font: font.clone(),
            mono: gpui::font("Consolas"),
            size: px(16.0),
            color: pal.reading_ink,
            muted: pal.muted,
            link: pal.accent,
            code_bg: pal.inline_code_bg,
            caret: pal.accent,
            selection: pal.selection,
            line_height: 1.7,
            cjk: SharedString::from(SERIF_CJK),
            dpr: 1.0,
            page_scale: 1.0,
        }
    }

    #[test]
    fn collect_flat_lines_splits_runs_and_code_atoms() {
        let blocks = marklore_core::read::parse_blocks("Hello **世界** and `x_1` $a+b$ tail");
        let Block::Paragraph(inlines) = &blocks[0] else {
            panic!("expected paragraph");
        };
        let flat = Flat::from_inlines(inlines);
        let style = test_style();
        let cfg = Settings::default();
        let mut got: Vec<(String, f32, usize, usize)> = Vec::new();
        collect_flat_lines(&flat, &style, &cfg, Theme::Light, false, None, |slice, size, runs| {
            let sum_len: usize = runs.iter().map(|r| r.len).sum();
            got.push((slice.to_string(), f32::from(size), runs.len(), sum_len));
        });
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].0, "Hello 世界 and ");
        assert_eq!(got[0].1, 16.0);
        assert!(got[0].2 >= 3);
        assert_eq!(got[0].3, got[0].0.len());
        assert_eq!(got[1], ("x_1".to_string(), 16.0 * 0.88, 1, 3));
        assert_eq!(got[2], (" ".to_string(), 16.0, 1, 1));
        assert_eq!(got[3], (" tail".to_string(), 16.0, 1, 5));
    }

    #[test]
    fn cancel_bumps_epoch_and_clears_queued() {
        let mut p = ScrollPrefetch::default();
        p.queued = 0..16;
        let e0 = p.epoch.load(Ordering::Acquire);
        p.cancel();
        assert_eq!(p.epoch.load(Ordering::Acquire), e0 + 1);
        assert!(p.queued.is_empty());
    }

    #[test]
    fn collect_flat_lines_handles_table_cells() {
        let RawView::Table(t) = parse_raw(RawKind::Table, "| **H** | B |\n| - | - |\n| `c` | v |\n")
        else {
            panic!("expected table");
        };
        let style = test_style();
        let cfg = Settings::default();
        let mut cell_style = style.clone();
        cell_style.line_height = cfg.table_line_height();
        let header_style = cell_style.table_header_for_cfg(&cfg);
        let mut slices = Vec::new();
        for cell in &t.header {
            let flat = Flat::from_inlines(cell);
            collect_flat_lines(&flat, &header_style, &cfg, Theme::Light, false, None, |s, size, _| {
                slices.push((s.to_string(), f32::from(size)));
            });
        }
        for row in &t.rows {
            for cell in row {
                let flat = Flat::from_inlines(cell);
                collect_flat_lines(&flat, &cell_style, &cfg, Theme::Light, false, None, |s, size, _| {
                    slices.push((s.to_string(), f32::from(size)));
                });
            }
        }
        assert!(slices.iter().any(|(s, sz)| s == "H" && (*sz - 16.0).abs() < 0.01));
        assert!(slices.iter().any(|(s, sz)| s == "c" && (*sz - 16.0 * 0.88).abs() < 0.01));
        assert!(slices.iter().any(|(s, _)| s == "v"));
    }

    #[test]
    fn prewarm_code_and_formula_handoff_caches_work() {
        let code = "fn prewarm_scrolltail_sample(x: i32) -> i32 { x + 1 }\n";
        let pre = crate::codeedit::prewarm_highlight_code(Some("rust"), code);
        assert!(!pre.is_empty());
        let got = crate::codeedit::highlight_code(Some("rust"), code);
        assert_eq!(got.len(), pre.len());

        let tex = r"\sum_{k=1}^{n} k^2 = \frac{n(n+1)(2n+1)}{6}";
        let pf = crate::formula::prewarm_formula(tex, true);
        assert!(pf.is_some());
        let cache = crate::textblock::Formulas::default();
        let f = crate::textblock::formula(&cache, tex, true);
        assert!(f.is_some());
    }
}
