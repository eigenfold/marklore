use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, Focusable as _, MouseButton, Render,
    Subscription, WeakEntity, Window, div, px,
};
use marklore_core::edit::TextPath;

use crate::editor::Editor;
use crate::find_replace::{FindMatch, HitSpan, MatchLocation};

use super::{
    BarActivate, Cancel, FindBarFocus, FindNext, FindPrev, OpenFind, OpenReplace, ReplaceAll,
    SearchField, ShiftTab, Swallow, Tab, find_bar_layout_with_chrome,
};

pub(super) const FIND_DEBOUNCE_SHORT_MS: u64 = 60;
pub(super) const FIND_DEBOUNCE_LONG_MS: u64 = 40;
pub(super) const FIND_SHORT_QUERY_CHARS: usize = 3;
pub(crate) const MAX_FIND_REVEAL_TRIES: u8 = 3;
const SOURCE_VISIBLE_BEFORE: usize = 4096;
const SOURCE_VISIBLE_AFTER: usize = 24576;

pub(super) fn debounce_ms_for_query(query: &str) -> u64 {
    if query.chars().count() <= FIND_SHORT_QUERY_CHARS {
        FIND_DEBOUNCE_SHORT_MS
    } else {
        FIND_DEBOUNCE_LONG_MS
    }
}

pub(super) struct FindBarView {
    editor: WeakEntity<Editor>,
    _subs: Vec<Subscription>,
}

impl FindBarView {
    pub(super) fn new(
        editor: WeakEntity<Editor>,
        find_input: &Entity<super::FindInput>,
        replace_input: &Entity<super::FindInput>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.observe(find_input, |_, _, cx| cx.notify()),
            cx.observe(replace_input, |_, _, cx| cx.notify()),
        ];
        Self { editor, _subs: subs }
    }
}

impl Render for FindBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ed_entity) = self.editor.upgrade() else {
            return div().into_any_element();
        };
        render_find_bar_in_editor(&ed_entity, window, cx).unwrap_or_else(|| div().into_any_element())
    }
}

/// Versioned per-block hit storage so visible-block typing invalidates stale
/// off-screen hits in O(1) without rebuilding the entire document's hit maps.
#[derive(Default)]
pub(super) struct BlockHitMaps {
    query_gen: u64,
    text_hits: HashMap<TextPath, (u64, Vec<(Vec<HitSpan>, bool)>)>,
    raw_hits: HashMap<TextPath, (u64, HashMap<usize, Vec<(Vec<HitSpan>, bool)>>)>,
    block_text_paths: HashMap<usize, Vec<TextPath>>,
    block_raw_paths: HashMap<usize, Vec<TextPath>>,
}

type BlockTextGroup = HashMap<TextPath, Vec<(Vec<HitSpan>, bool)>>;
type BlockRawGroup = HashMap<TextPath, HashMap<usize, Vec<(Vec<HitSpan>, bool)>>>;

impl BlockHitMaps {
    pub(super) fn new() -> Self {
        Self {
            query_gen: 1,
            text_hits: HashMap::new(),
            raw_hits: HashMap::new(),
            block_text_paths: HashMap::new(),
            block_raw_paths: HashMap::new(),
        }
    }

    pub(super) fn clear(&mut self) -> Vec<usize> {
        let mut touched: HashSet<usize> = HashSet::new();
        for (block, paths) in self.block_text_paths.drain() {
            if paths
                .iter()
                .any(|p| self.text_hits.get(p).is_some_and(|(g, _)| *g == self.query_gen))
            {
                touched.insert(block);
            }
        }
        for (block, paths) in self.block_raw_paths.drain() {
            if paths
                .iter()
                .any(|p| self.raw_hits.get(p).is_some_and(|(g, _)| *g == self.query_gen))
            {
                touched.insert(block);
            }
        }
        self.text_hits.clear();
        self.raw_hits.clear();
        self.query_gen = self.query_gen.wrapping_add(1).max(1);
        let mut out: Vec<usize> = touched.into_iter().collect();
        out.sort_unstable();
        out
    }

    pub(super) fn text_hits_for(&self, path: &TextPath) -> Vec<(Vec<HitSpan>, bool)> {
        self.text_hits
            .get(path)
            .filter(|(g, _)| *g == self.query_gen)
            .map(|(_, hits)| hits.clone())
            .unwrap_or_default()
    }

    pub(super) fn raw_hits_for(
        &self,
        path: &TextPath,
    ) -> Option<&HashMap<usize, Vec<(Vec<HitSpan>, bool)>>> {
        self.raw_hits
            .get(path)
            .filter(|(g, _)| *g == self.query_gen)
            .map(|(_, slots)| slots)
    }

    pub(super) fn toggle_current_flag(
        &mut self,
        matches: &[FindMatch],
        index: usize,
        value: bool,
    ) -> Option<usize> {
        let m = matches.get(index)?;
        match &m.loc {
            MatchLocation::Text { path, spans, .. } => {
                let (g, vec) = self.text_hits.get_mut(path)?;
                if *g != self.query_gen {
                    return None;
                }
                if let Some(entry) = vec.iter_mut().find(|(s, _)| s == spans) {
                    entry.1 = value;
                }
            }
            MatchLocation::Raw { path, slot, spans, .. } => {
                let (g, slots) = self.raw_hits.get_mut(path)?;
                if *g != self.query_gen {
                    return None;
                }
                let vec = slots.get_mut(slot)?;
                if let Some(entry) = vec.iter_mut().find(|(s, _)| s == spans) {
                    entry.1 = value;
                }
            }
        }
        Some(m.block)
    }

    pub(super) fn apply_visible_matches(
        &mut self,
        visible_blocks: &[usize],
        matches: &[FindMatch],
        current: Option<usize>,
    ) -> Vec<usize> {
        let prev_gen = self.query_gen;
        let next_gen = prev_gen.wrapping_add(1).max(1);
        let (by_block_text, by_block_raw) = group_matches_by_block(matches, current);

        let mut changed = Vec::new();
        for &b in visible_blocks {
            let new_t = by_block_text.get(&b);
            let new_r = by_block_raw.get(&b);
            if self.block_hits_differ(b, prev_gen, new_t, new_r) {
                changed.push(b);
            }
            self.write_block_hits(b, next_gen, new_t, new_r);
        }
        self.query_gen = next_gen;
        changed
    }

    pub(super) fn apply_full_matches(
        &mut self,
        visible_blocks: &[usize],
        matches: &[FindMatch],
        current: Option<usize>,
    ) -> Vec<usize> {
        let prev_gen = self.query_gen;
        let next_gen = prev_gen.wrapping_add(1).max(1);
        let (by_block_text, by_block_raw) = group_matches_by_block(matches, current);

        let mut changed = Vec::new();
        for &b in visible_blocks {
            let new_t = by_block_text.get(&b);
            let new_r = by_block_raw.get(&b);
            if self.block_hits_differ(b, prev_gen, new_t, new_r) {
                changed.push(b);
            }
        }

        self.text_hits.clear();
        self.raw_hits.clear();
        self.block_text_paths.clear();
        self.block_raw_paths.clear();
        self.query_gen = next_gen;

        for (b, map) in by_block_text {
            let mut paths = Vec::with_capacity(map.len());
            for (path, hits) in map {
                paths.push(path.clone());
                self.text_hits.insert(path, (next_gen, hits));
            }
            if !paths.is_empty() {
                self.block_text_paths.insert(b, paths);
            }
        }
        for (b, map) in by_block_raw {
            let mut paths = Vec::with_capacity(map.len());
            for (path, slots) in map {
                paths.push(path.clone());
                self.raw_hits.insert(path, (next_gen, slots));
            }
            if !paths.is_empty() {
                self.block_raw_paths.insert(b, paths);
            }
        }
        changed
    }

    fn block_hits_differ(
        &self,
        block: usize,
        active_gen: u64,
        new_text: Option<&BlockTextGroup>,
        new_raw: Option<&BlockRawGroup>,
    ) -> bool {
        let old_t_count = self
            .block_text_paths
            .get(&block)
            .map(|ps| {
                ps.iter()
                    .filter(|p| self.text_hits.get(*p).is_some_and(|(g, _)| *g == active_gen))
                    .count()
            })
            .unwrap_or(0);
        let new_t_count = new_text.map_or(0, HashMap::len);
        if old_t_count != new_t_count {
            return true;
        }
        if let Some(nt) = new_text {
            for (path, hits) in nt {
                let old_hits = self
                    .text_hits
                    .get(path)
                    .filter(|(g, _)| *g == active_gen)
                    .map(|(_, h)| h);
                if old_hits != Some(hits) {
                    return true;
                }
            }
        }

        let old_r_count = self
            .block_raw_paths
            .get(&block)
            .map(|ps| {
                ps.iter()
                    .filter(|p| self.raw_hits.get(*p).is_some_and(|(g, _)| *g == active_gen))
                    .count()
            })
            .unwrap_or(0);
        let new_r_count = new_raw.map_or(0, HashMap::len);
        if old_r_count != new_r_count {
            return true;
        }
        if let Some(nr) = new_raw {
            for (path, slots) in nr {
                let old_slots = self
                    .raw_hits
                    .get(path)
                    .filter(|(g, _)| *g == active_gen)
                    .map(|(_, s)| s);
                if old_slots != Some(slots) {
                    return true;
                }
            }
        }
        false
    }

    fn write_block_hits(
        &mut self,
        block: usize,
        next_gen: u64,
        new_text: Option<&BlockTextGroup>,
        new_raw: Option<&BlockRawGroup>,
    ) {
        if let Some(old_paths) = self.block_text_paths.remove(&block) {
            for p in old_paths {
                self.text_hits.remove(&p);
            }
        }
        if let Some(nt) = new_text
            && !nt.is_empty()
        {
            let mut paths = Vec::with_capacity(nt.len());
            for (path, hits) in nt {
                paths.push(path.clone());
                self.text_hits.insert(path.clone(), (next_gen, hits.clone()));
            }
            self.block_text_paths.insert(block, paths);
        }

        if let Some(old_paths) = self.block_raw_paths.remove(&block) {
            for p in old_paths {
                self.raw_hits.remove(&p);
            }
        }
        if let Some(nr) = new_raw
            && !nr.is_empty()
        {
            let mut paths = Vec::with_capacity(nr.len());
            for (path, slots) in nr {
                paths.push(path.clone());
                self.raw_hits.insert(path.clone(), (next_gen, slots.clone()));
            }
            self.block_raw_paths.insert(block, paths);
        }
    }
}

fn group_matches_by_block(
    matches: &[FindMatch],
    current: Option<usize>,
) -> (HashMap<usize, BlockTextGroup>, HashMap<usize, BlockRawGroup>) {
    let mut by_text: HashMap<usize, BlockTextGroup> = HashMap::new();
    let mut by_raw: HashMap<usize, BlockRawGroup> = HashMap::new();
    for (i, m) in matches.iter().enumerate() {
        let cur = current == Some(i);
        match &m.loc {
            MatchLocation::Text { path, spans, .. } => {
                by_text
                    .entry(m.block)
                    .or_default()
                    .entry(path.clone())
                    .or_default()
                    .push((spans.clone(), cur));
            }
            MatchLocation::Raw { path, slot, spans, .. } => {
                by_raw
                    .entry(m.block)
                    .or_default()
                    .entry(path.clone())
                    .or_default()
                    .entry(*slot)
                    .or_default()
                    .push((spans.clone(), cur));
            }
        }
    }
    (by_text, by_raw)
}

pub(super) fn visible_find_blocks(ed: &Editor) -> Vec<usize> {
    let n = ed.doc.blocks.len();
    if n == 0 {
        return Vec::new();
    }
    let laid = ed.list.laid_out_item_range();
    if let Some(ix) = &ed.index_view {
        let end = laid.end.min(ix.item_to_block.len());
        let start = laid.start.min(end);
        let range = if start < end {
            start..end
        } else {
            0..ix.item_to_block.len().min(32)
        };
        let mut blocks: Vec<usize> = range
            .filter_map(|item_ix| ix.item_to_block.get(item_ix).copied().flatten())
            .filter(|&b| b < n)
            .collect();
        blocks.sort_unstable();
        blocks.dedup();
        return blocks;
    }
    let end = laid.end.min(n);
    let start = laid.start.min(end);
    if start < end {
        (start..end).collect()
    } else {
        (0..n.min(32)).collect()
    }
}

pub(super) fn source_visible_window(text: &str, top_offset: usize) -> Range<usize> {
    let len = text.len();
    if len == 0 {
        return 0..0;
    }
    let mut start = top_offset.min(len).saturating_sub(SOURCE_VISIBLE_BEFORE);
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (top_offset.min(len).saturating_add(SOURCE_VISIBLE_AFTER)).min(len);
    while end < len && !text.is_char_boundary(end) {
        end += 1;
    }
    start..end
}

pub(super) fn source_hits_in_window<'a>(
    hits: &'a [Range<usize>],
    win: &Range<usize>,
) -> Vec<&'a Range<usize>> {
    hits.iter()
        .filter(|r| r.end > win.start && r.start < win.end)
        .collect()
}

pub(super) fn compute_bar_render_sig(ed: &Editor, window: &Window, cx: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some(f) = ed.find.as_ref() else {
        return 0;
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (crate::theme::current() as u8).hash(&mut h);
    crate::settings::revision().hash(&mut h);
    let insets = ed.chrome_insets.get();
    insets.editor_w.to_bits().hash(&mut h);
    insets.left_toggle_clear.to_bits().hash(&mut h);
    insets.right_toggle_clear.to_bits().hash(&mut h);
    insets.left_overlay_w.to_bits().hash(&mut h);
    insets.right_overlay_w.to_bits().hash(&mut h);
    ed.modes.is_read().hash(&mut h);
    ed.find_can_replace().hash(&mut h);
    f.replace_open.hash(&mut h);
    ed.find_input.read(cx).is_focused(window).hash(&mut h);
    f.replace_input.read(cx).is_focused(window).hash(&mut h);
    f.bar_focus.is_focused(window).hash(&mut h);
    f.focused_control.map(|c| c as u8).hash(&mut h);
    ed.find_input.read(cx).committed_text().is_empty().hash(&mut h);
    f.count().hash(&mut h);
    f.current.hash(&mut h);
    f.capped.hash(&mut h);
    f.invalid_regex.hash(&mut h);
    f.case_sensitive.hash(&mut h);
    f.whole_word.hash(&mut h);
    f.regex.hash(&mut h);
    h.finish()
}

pub(super) fn find_count_text(ed: &Editor, cx: &App) -> String {
    let Some(f) = ed.find.as_ref() else {
        return String::new();
    };
    let is_read_bar = ed.modes.is_read();
    let query_empty = ed.find_input.read(cx).committed_text().is_empty();
    let invalid_regex = !is_read_bar && f.invalid_regex && !query_empty;
    let n = f.count();
    if query_empty {
        String::new()
    } else if invalid_regex {
        marklore_core::i18n::t("正则有误").to_string()
    } else if n > 0 {
        let cur = f.current.map(|i| (i + 1).to_string()).unwrap_or_else(|| "–".into());
        let plus = if f.capped { "+" } else { "" };
        format!("{cur}/{n}{plus}")
    } else {
        marklore_core::i18n::t("无结果").to_string()
    }
}

fn render_find_bar_in_editor(
    ed_entity: &Entity<Editor>,
    window: &Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let ed = ed_entity.read(cx);
    let f = ed.find.as_ref()?;
    let is_read_bar = ed.modes.is_read();
    let can_replace = ed.find_can_replace();
    let replace_open = can_replace && f.replace_open;
    let query_empty = ed.find_input.read(cx).committed_text().is_empty();
    let invalid_regex = !is_read_bar && f.invalid_regex && !query_empty;
    let n = f.count();
    let count_text = find_count_text(ed, cx);

    let input_focused = ed.find_input.read(cx).is_focused(window);
    let no_results = !query_empty && (n == 0 || invalid_regex);
    let p = crate::theme::palette();

    let paper = p.paper;
    let input_bg = p.bg;
    let ink = p.ink;
    let muted = p.muted;
    let hover_bg = p.hover;
    let pressed_bg = p.pressed;
    let line_color = p.line;
    let count_color = if invalid_regex { p.danger } else { muted };
    let bar_bounds_cell = f.bar_bounds.clone();
    let active_btn = (f.bar_focus.is_focused(window) && crate::shell_style::focus::visible(window))
        .then_some(f.focused_control).flatten();
    let add_ring = |d: gpui::Stateful<gpui::Div>, ctrl: FindBarFocus| -> gpui::Stateful<gpui::Div> {
        d.when(active_btn == Some(ctrl), |d| {
            d.relative().child(crate::shell_style::focus::ring(
                crate::shell_style::radius::SM,
                crate::shell_style::focus::Kind::Button,
            ))
        })
    };

    let ed_prev = ed_entity.clone();
    let ui = crate::shell_style::ui_scale();
    let sm = ui.sm;
    let prev_btn = add_ring(
        crate::icons::standard_icon_box_for(
            "find-prev",
            crate::icons::Icon::ChevronUp,
            ink,
            ui,
        )
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("上一个（Shift+Enter）")))
        .on_click(move |_, window, cx| {
            ed_prev.update(cx, |e, cx| {
                e.step_find(false, window, cx);
                if let Some(f) = &mut e.find {
                    f.focused_control = None;
                }
                let focus = e.find_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            });
        }),
        FindBarFocus::Prev,
    );
    let ed_next = ed_entity.clone();
    let next_btn = add_ring(
        crate::icons::standard_icon_box_for(
            "find-next",
            crate::icons::Icon::ChevronDown,
            ink,
            ui,
        )
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("下一个（Enter）")))
        .on_click(move |_, window, cx| {
            ed_next.update(cx, |e, cx| {
                e.step_find(true, window, cx);
                if let Some(f) = &mut e.find {
                    f.focused_control = None;
                }
                let focus = e.find_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            });
        }),
        FindBarFocus::Next,
    );
    let ed_close = ed_entity.clone();
    let close_btn = add_ring(
        crate::icons::standard_icon_box_for(
            "find-close",
            crate::icons::Icon::Close,
            ink,
            ui,
        )
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("关闭（Esc）")))
        .on_click(move |_, window, cx| {
            ed_close.update(cx, |e, cx| e.close_find(window, cx));
        }),
        FindBarFocus::Close,
    );

    let theme = crate::theme::current();
    let mono = crate::shell_style::mono_font(cx);

    let toggle_btn = |id: &'static str,
                      label: &'static str,
                      tip: &'static str,
                      on: bool,
                      underlined: bool,
                      ctrl: FindBarFocus| {
        add_ring(
            div()
                .id(id)
                .flex_none()
                .min_w(px(ui.row_h))
                .h(px(ui.row_h))
                .px(px(crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .font(mono.clone())
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .font_weight(sm.weight)
                .when(underlined, |d| d.underline())
                .when(on, |d| {
                    d.bg(p.find_toggle_bg)
                        .text_color(p.accent)
                        .border_1()
                        .border_color(p.find_toggle_border)
                })
                .when(!on, |d| {
                    d.text_color(muted).hover(move |s| s.bg(hover_bg).text_color(ink))
                })
                .tooltip(crate::tooltip::Tooltip::text(tip))
                .child(label),
            ctrl,
        )
    };

    let expand_btn = can_replace.then(|| {
        let icon = if replace_open {
            crate::icons::Icon::ChevronDown
        } else {
            crate::icons::Icon::ChevronRight
        };
        let tip = if replace_open {
            marklore_core::i18n::t("隐藏替换")
        } else {
            marklore_core::i18n::t("显示替换")
        };
        let ed_exp = ed_entity.clone();
        add_ring(
            div()
                .id("find-replace-toggle")
                .flex_none()
                .size(px(crate::icons::COMPACT_BOX))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(pressed_bg))
                .tooltip(crate::tooltip::Tooltip::text(tip))
                .on_click(move |_, window, cx| {
                    ed_exp.update(cx, |e, cx| e.toggle_find_replace(window, cx));
                })
                .child(crate::icons::icon(icon, crate::icons::COMPACT_GLYPH, muted)),
            FindBarFocus::Expand,
        )
    });

    let case_btn = (!is_read_bar).then(|| {
        let ed_c = ed_entity.clone();
        toggle_btn("find-case", "Aa", marklore_core::i18n::t("区分大小写"), f.case_sensitive, false, FindBarFocus::Case)
            .on_click(move |_, window, cx| {
                ed_c.update(cx, |e, cx| e.toggle_find_case(window, cx));
            })
    });
    let word_btn = (!is_read_bar).then(|| {
        let ed_w = ed_entity.clone();
        toggle_btn("find-word", "ab", marklore_core::i18n::t("全字匹配"), f.whole_word, true, FindBarFocus::Word)
            .on_click(move |_, window, cx| {
                ed_w.update(cx, |e, cx| e.toggle_find_word(window, cx));
            })
    });
    let regex_btn = (!is_read_bar).then(|| {
        let ed_r = ed_entity.clone();
        toggle_btn("find-regex", ".*", marklore_core::i18n::t("正则表达式"), f.regex, false, FindBarFocus::Regex)
            .on_click(move |_, window, cx| {
                ed_r.update(cx, |e, cx| e.toggle_find_regex(window, cx));
            })
    });

    let source_btn = is_read_bar.then(|| {
        let ed_src = ed_entity.clone();
        add_ring(
            div()
                .id("find-source")
                .flex_none()
                .h(px(ui.row_h))
                .px(px(crate::shell_style::space::S2))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(muted)
                .hover(move |s| s.bg(hover_bg).text_color(ink))
                .active(move |s| s.bg(pressed_bg))
                .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("在源码中查找（正则、区分大小写、替换）")))
                .on_click(move |_, window, cx| {
                    ed_src.update(cx, |e, cx| e.open_find_in_source(window, cx));
                })
                .whitespace_nowrap()
                .child(marklore_core::i18n::t("源码")),
            FindBarFocus::Source,
        )
    });

    let insets = ed.chrome_insets.get();
    let count_w = crate::shell_style::find_count_w_for(&count_text, &ui, window, cx);
    let source_text_w = if is_read_bar {
        crate::shell_style::chrome_text_width(marklore_core::i18n::t("源码"), ui.sm, window, cx)
    } else {
        0.0
    };
    let chrome_w = crate::shell_style::find_bar_chrome_w(&ui, is_read_bar, can_replace, theme, count_w, source_text_w);
    let (bar_right, input_w) = find_bar_layout_with_chrome(insets, chrome_w);

    let row1 = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(crate::shell_style::space::S1))
        .children(expand_btn)
        .child(
            SearchField::new_with_ui("find-query-field", ed.find_input.clone(), input_focused, ui)
                .floating_bar()
                .render(cx)
                .w(px(input_w))
                .when(no_results, |d| d.border_color(p.find_no_results_border)),
        )
        .child(
            div()
                .flex_none()
                .min_w(px(count_w))
                .px(px(crate::shell_style::space::S1))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .font_features(crate::shell_style::tabular_nums())
                .text_color(count_color)
                .flex()
                .justify_center()
                .whitespace_nowrap()
                .child(count_text),
        )
        .children(case_btn)
        .children(word_btn)
        .children(regex_btn)
        .child(prev_btn)
        .child(next_btn)
        .children(source_btn)
        .child(close_btn);

    let replace_row = replace_open.then(|| {
        let replace_focused = f.replace_input.read(cx).is_focused(window);
        let disabled = query_empty || n == 0 || invalid_regex;
        let action_btn = |id: &'static str, label: &'static str, tip: &'static str, ctrl: FindBarFocus| {
            add_ring(
                div()
                    .id(id)
                    .flex_none()
                    .h(px(ui.row_h))
                    .px(px(crate::shell_style::space::S2))
                    .rounded(px(crate::shell_style::radius::SM))
                    .border_1()
                    .border_color(line_color)
                    .bg(input_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(ink)
                    .when(disabled, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
                    .when(!disabled, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(pressed_bg))
                    })
                    .tooltip(crate::tooltip::Tooltip::text(tip))
                    .whitespace_nowrap()
                    .child(label),
                ctrl,
            )
        };
        let ed_one = ed_entity.clone();
        let one_btn = action_btn(
            "find-replace-one",
            marklore_core::i18n::t("替换"),
            marklore_core::i18n::t("替换当前（Enter）"),
            FindBarFocus::ReplaceOne,
        )
            .when(!disabled, |d| {
                d.on_click(move |_, window, cx| {
                    ed_one.update(cx, |e, cx| e.replace_current_find(window, cx));
                })
            });
        let ed_all = ed_entity.clone();
        let all_btn = action_btn(
            "find-replace-all",
            marklore_core::i18n::t("全部替换"),
            marklore_core::i18n::t("全部替换（Ctrl+Alt+Enter）"),
            FindBarFocus::ReplaceAll,
        )
            .when(!disabled, |d| {
                d.on_click(move |_, window, cx| {
                    ed_all.update(cx, |e, cx| e.replace_all_find(window, cx));
                })
            });
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(crate::shell_style::space::S1))
            .pl(px(crate::icons::COMPACT_BOX + crate::shell_style::space::S1))
            .child(
                SearchField::new_with_ui("find-replace-field", f.replace_input.clone(), replace_focused, ui)
                    .floating_bar()
                    .render(cx)
                    .w(px(input_w)),
            )
            .child(one_btn)
            .child(all_btn)
    });

    let act = |cb: fn(&mut Editor, &mut Window, &mut Context<Editor>)| {
        let ed = ed_entity.clone();
        move |window: &mut Window, cx: &mut App| {
            ed.update(cx, |e, cx| cb(e, window, cx));
        }
    };
    let on_tab = act(|e, w, cx| e.step_find_bar_focus(true, w, cx));
    let on_stab = act(|e, w, cx| e.step_find_bar_focus(false, w, cx));
    let on_activate = act(|e, w, cx| e.activate_focused_find_control(w, cx));
    let on_cancel = act(|e, w, cx| e.close_find(w, cx));
    let on_next = act(|e, w, cx| e.step_find(true, w, cx));
    let on_prev = act(|e, w, cx| e.step_find(false, w, cx));
    let on_open = act(|e, w, cx| e.open_find(w, cx));
    let on_open_rep = act(|e, w, cx| e.open_find_replace(w, cx));
    let on_rep_all = act(|e, w, cx| e.replace_all_find(w, cx));

    let bar = crate::shell_style::elevation::apply_depth(
        div()
            .id("find-bar")
            .key_context("FindBar")
            .track_focus(&f.bar_focus)
            .absolute()
            .top(px(crate::shell_style::space::S2))
            .right(px(bar_right))
            .flex()
            .flex_col()
            .gap(px(crate::shell_style::space::S1))
            .p(px(crate::shell_style::space::S1))
            .rounded(px(crate::shell_style::radius::MD))
            .bg(paper)
            .text_color(ink)
            .font(crate::shell_style::ui_font(cx)),
        crate::shell_style::elevation::Elevation::L1,
        theme,
    )
    .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_action(move |_: &Tab, w, cx| on_tab(w, cx))
        .on_action(move |_: &ShiftTab, w, cx| on_stab(w, cx))
        .on_action(move |_: &BarActivate, w, cx| on_activate(w, cx))
        .on_action(move |_: &Cancel, w, cx| on_cancel(w, cx))
        .on_action(move |_: &FindNext, w, cx| on_next(w, cx))
        .on_action(move |_: &FindPrev, w, cx| on_prev(w, cx))
        .on_action(move |_: &OpenFind, w, cx| on_open(w, cx))
        .on_action(move |_: &OpenReplace, w, cx| on_open_rep(w, cx))
        .on_action(move |_: &ReplaceAll, w, cx| on_rep_all(w, cx))
        .on_action(|_: &Swallow, _, _| {})
        .child(row1)
        .children(replace_row)
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("find-bar"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .child(crate::floating::record_bounds(bar_bounds_cell, None));

    Some(
        gpui::deferred(bar)
            .with_priority(crate::shell_style::elevation::z::FLOAT_COMPACT)
            .into_any_element(),
    )
}
