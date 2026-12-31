//! Library full-text search, as Electron's (`src/library.js` search,
//! `src/library-search.css`, main.mjs `searchText`, app.js
//! `openSearchResult`): a box above the library tree (`Ctrl+Shift+F`, a
//! short selection as the query); while a query is typed, one list in the
//! tree's place, every note once, its name and its best lines with the
//! words marked; a click or `Enter` opens the note at the line and marks the
//! word there with the find bar.
//!
//! The index is `marklore-index` (Electron's own Rust index): the library
//! is read once in the background, off the UI thread, and searched there
//! too. It follows the library index of the backlinks (`LibraryIndex`):
//! whenever that one changes (a note the gate saved, or what its disk poll
//! found), the notes whose time changed are read again.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, HighlightStyle, KeyBinding,
    MouseButton, Pixels, Point, ScrollHandle, StyledText, Task, Window,
    actions, canvas, div, px,
};
use marklore_core::backlinks::line_col_byte;
use marklore_core::collate::locale_compare;
use marklore_core::edit::{ATOM, Flat};
use marklore_core::model::MathDelim;
use marklore_core::treeops::base_name;
use marklore_core::{Document, Inline};
use marklore_index::js;
use marklore_index::query::{self, MAX_HITS, MAX_NOTES, MAX_QUERY, NoteResult, Results};
use marklore_index::store::Store;

use crate::ctxmenu::{ListEdge, ListStep};
use crate::editor::{Editor, OpenDisposition, on_open_click};
use crate::find::{FindInput, SearchEvent, SearchField, search_field};
use crate::icons::{self, Icon};
use crate::indexrow::{Disclosure, HierarchyList, HierarchyRow, RowRole, StepEdge};
use crate::linkpreview::{
    PeekLocation, PeekPlacement, PeekRequest, PeekSourceKind, PeekStepControl, PeekTrigger,
};
use crate::shell::Shell;
use crate::shell_style::{motion, radius, search as css, space, ui_font};

actions!(library_search, [SearchLibrary, ResultUp, ResultDown, ResultOpen, ResultOpenNewTab, ResultPeek, InputPeek, ResultLeave, ResultSwallow]);

const INPUT_CTX: &str = "LibrarySearchInput";
const LIST_CTX: &str = "LibrarySearchResults";
/// library.js SHOWN_HITS: lines listed under a note.
const SHOWN_HITS: usize = 3;

pub fn bind_keys(cx: &mut App) {
    use crate::find as f;
    let c = Some(INPUT_CTX);
    f::bind_common_input_keys(cx, c);
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-shift-f", SearchLibrary, None),
        KeyBinding::new("up", f::Up, c),
        KeyBinding::new("down", f::Down, c),
        KeyBinding::new("ctrl-p", InputPeek, c),
        KeyBinding::new("ctrl-enter", ResultOpenNewTab, c),
    ]);
    f::bind_swallow(cx, c, &["f2", "tab"]);
    let l = Some(LIST_CTX);
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", ResultUp, l),
        KeyBinding::new("down", ResultDown, l),
        KeyBinding::new("enter", ResultOpen, l),
        KeyBinding::new("ctrl-enter", ResultOpenNewTab, l),
        KeyBinding::new("space", ResultPeek, l),
        KeyBinding::new("ctrl-p", ResultPeek, l),
        KeyBinding::new("escape", ResultLeave, l),
        // The tree's own keys (rename, Recycle Bin) do nothing here.
        KeyBinding::new("f2", ResultSwallow, l),
        KeyBinding::new("delete", ResultSwallow, l),
    ]);
}

// ---------------------------------------------------------------------------
// What a result shows (pure, tested)
// ---------------------------------------------------------------------------

/// One line listed under a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HitView {
    /// The section's name, where it changes from the one above.
    pub section: Option<String>,
    /// Section label with inline formulas parsed for `InlineLabel`.
    pub section_flat: Option<Flat>,
    pub heading: bool,
    pub under_heading: bool,
    pub parts: Vec<(String, bool)>,
    /// Its place in the note's hits.
    pub hit: usize,
}

/// One note found, as library.js `resultItem` builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteView {
    pub title: Vec<(String, bool)>,
    pub folder: Option<String>,
    pub count: u32,
    pub hits: Vec<HitView>,
    pub more: usize,
    pub expanded: bool,
    /// The hit its name opens (the first one listed), if any.
    pub open: Option<usize>,
}

/// Filename hits outside the library (`library.js` `outsideLibrary` + `name-walk.mjs`).
pub(crate) fn match_outside_files(
    files: &[PathBuf],
    terms: &[String],
    shown_paths: &HashSet<String>,
    limit: usize,
) -> Vec<NoteResult> {
    if terms.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let bare_lower = base_name(name).to_lowercase();
        if !terms.iter().all(|t| bare_lower.contains(t.as_str())) {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        if shown_paths.contains(&path_str.to_lowercase()) {
            continue;
        }
        out.push(NoteResult {
            path: path_str,
            name: name.to_string(),
            title: None,
            name_hit: true,
            count: 0,
            hits: Vec::new(),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Parses inline math in a section label (`\( ... \)` normalized to `$...$`)
/// so search section headers render formulas instead of raw TeX.
pub(crate) fn section_label(section: &str) -> Option<Flat> {
    if section.is_empty() {
        return None;
    }
    let normalized = marklore_core::mathdelim::preprocess_for_export(section);
    hit_label(&[(normalized, false)]).map(|(flat, _)| flat)
}

fn strip_root_ci(root: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    if marklore_core::backlinks::is_within(root, path) {
        let rc = root.components().count();
        return Some(path.components().skip(rc).collect());
    }
    None
}

/// Parent folder path relative to the matching library root (or `outside_root`),
/// using `/` separators and never returning absolute drive paths.
pub(crate) fn parent_folder_path(
    path: &str,
    roots: &[PathBuf],
    outside_root: Option<&Path>,
) -> Option<String> {
    let p = Path::new(path);
    let best = roots
        .iter()
        .map(|r| (r.as_path(), false))
        .chain(outside_root.into_iter().map(|r| (r, true)))
        .filter_map(|(root, is_outside)| strip_root_ci(root, p).map(|rel| (root, is_outside, rel)))
        .max_by_key(|(root, _, _)| root.as_os_str().len());
    let Some((root, is_outside, rel)) = best else {
        return p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned());
    };
    let rel_parent = rel
        .parent()
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if is_outside || roots.len() > 1 {
        if rel_parent.is_empty() {
            (!root_name.is_empty()).then_some(root_name)
        } else if !root_name.is_empty() {
            Some(format!("{root_name}/{rel_parent}"))
        } else {
            Some(rel_parent)
        }
    } else if rel_parent.is_empty() {
        (!root_name.is_empty()).then_some(root_name)
    } else {
        Some(rel_parent)
    }
}

/// Cuts a long relative folder path from the left with `…`, preferring a `/`
/// segment boundary so the immediate parent folder remains visible.
pub(crate) fn left_elide_path(path: &str, max_units: usize) -> String {
    let unit = |c: char| if c.is_ascii() { 1usize } else { 2usize };
    let total: usize = path.chars().map(unit).sum();
    if total <= max_units {
        return path.to_string();
    }
    let budget = max_units.saturating_sub(1);
    let mut used = 0usize;
    let mut cut_byte = path.len();
    for (idx, ch) in path.char_indices().rev() {
        let u = unit(ch);
        if used + u > budget {
            break;
        }
        used += u;
        cut_byte = idx;
    }
    let mut probe_from = cut_byte.saturating_sub(1);
    while probe_from > 0 && !path.is_char_boundary(probe_from) {
        probe_from -= 1;
    }
    for (rel, ch) in path[probe_from..].char_indices() {
        if ch != '/' {
            continue;
        }
        let slash_at = probe_from + rel;
        if slash_at + 1 < path.len() {
            let tail = &path[slash_at..];
            let tail_units: usize = tail.chars().map(unit).sum();
            if 1 + tail_units <= max_units {
                return format!("…{tail}");
            }
        }
    }
    format!("…{}", &path[cut_byte..])
}

/// Assigns relative parent folder paths to results whose shown title collides
/// case-insensitively with another result.
pub(crate) fn duplicate_folders(
    results: &[NoteResult],
    titles: &[Option<String>],
    roots: &[PathBuf],
    outside_root: Option<&Path>,
) -> Vec<Option<String>> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let shown: Vec<String> = results
        .iter()
        .zip(titles)
        .map(|(r, t)| t.clone().unwrap_or_else(|| base_name(&r.name).to_string()))
        .collect();
    for s in &shown {
        *counts.entry(s.to_lowercase()).or_insert(0) += 1;
    }
    results
        .iter()
        .zip(&shown)
        .map(|(r, s)| {
            if counts.get(&s.to_lowercase()).copied().unwrap_or(0) >= 2 {
                parent_folder_path(&r.path, roots, outside_root)
            } else {
                None
            }
        })
        .collect()
}

/// The note's name as the tree shows it (its title, else its file name
/// without ".md"), words marked; its title's own line left out unless it is the
/// only matched line; a section named once for the lines that follow in it.
pub(crate) fn note_view(
    r: &NoteResult,
    title: Option<&str>,
    folder: Option<String>,
    terms: &[String],
    expanded: bool,
) -> NoteView {
    let shown = title.map_or_else(|| base_name(&r.name).to_string(), str::to_string);
    let drop_h1 = r.hits.len() > 1 && r.hits[0].heading && r.hits[0].plain() == shown;
    let hits: Vec<usize> = (if drop_h1 { 1 } else { 0 }..r.hits.len()).collect();
    let visible = if expanded { hits.len() } else { hits.len().min(SHOWN_HITS) };
    let more = hits.len().saturating_sub(visible);
    let mut named = shown.clone();
    let mut under_heading = false;
    let mut views = Vec::new();
    for &i in hits.iter().take(visible) {
        let h = &r.hits[i];
        let mut section = None;
        let hit_under_heading;
        if h.heading {
            named = h.plain();
            under_heading = true;
            hit_under_heading = false;
        } else {
            let already_named = h.section.is_empty()
                || h.section == named
                || h.section.ends_with(&format!(" › {named}"));
            if !already_named {
                section = Some(h.section.clone());
                named = h.section.clone();
                under_heading = false;
            }
            hit_under_heading = under_heading;
        }
        let section_flat = section
            .as_deref()
            .and_then(|s| section_label(&format!("§ {s}")));
        views.push(HitView {
            section,
            section_flat,
            heading: h.heading,
            under_heading: hit_under_heading,
            parts: h.snippet.clone(),
            hit: i,
        });
    }
    NoteView {
        title: query::mark_words(&shown, terms),
        folder,
        count: r.count,
        hits: views,
        more,
        expanded: expanded && hits.len() > SHOWN_HITS,
        open: hits.first().copied(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    Name,
    Hit(usize),
    More,
}

/// What a row opens or toggles: a note, one of its hits, or "+N 更多".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    pub note: usize,
    pub kind: RowKind,
}

/// The rows as keys move through them: each note's name, its visible lines, and "+N 更多".
pub(crate) fn rows(notes: &[NoteView]) -> Vec<Row> {
    let mut out = Vec::new();
    for (n, v) in notes.iter().enumerate() {
        out.push(Row { note: n, kind: RowKind::Name });
        out.extend((0..v.hits.len()).map(|l| Row { note: n, kind: RowKind::Hit(l) }));
        if v.more > 0 {
            out.push(Row { note: n, kind: RowKind::More });
        }
    }
    out
}

/// The lines under the list (library.js `info`).
pub(crate) fn summary(
    found: &Results,
    indexing: Option<usize>,
    invalid: bool,
    outside_added: usize,
) -> Vec<String> {
    if invalid {
        return vec![marklore_core::i18n::t("无效搜索").into()];
    }
    let mut out = vec![if outside_added > 0 {
        marklore_core::i18n::t_plural(found.total + outside_added, "共 {n} 篇笔记", "{n} note", "{n} notes")
    } else if found.total > found.results.len() {
        marklore_core::i18n::tf!("共 {} 篇笔记，仅显示前 {} 篇", found.total, found.results.len())
    } else if found.total > 0 {
        marklore_core::i18n::t_plural(found.total, "共 {n} 篇笔记", "{n} note", "{n} notes")
    } else {
        marklore_core::i18n::t("没有匹配的笔记").into()
    }];
    if let Some(read) = indexing {
        out.push(marklore_core::i18n::tf!("正在读取笔记库（已读 {read} 篇），结果会继续更新", read => read));
    }
    out
}

/// The word the find bar marks for a hit (app.js `openSearchResult`): the
/// first term its line shows, else the first term.
pub(crate) fn hit_term(parts: &[(String, bool)], terms: &[String]) -> String {
    let text: String = parts.iter().map(|(t, _)| t.as_str()).collect::<String>().to_lowercase();
    terms.iter().find(|t| text.contains(t.as_str())).or(terms.first()).cloned().unwrap_or_default()
}

/// Where a hit is in the note as the gate shows it: its top-level block,
/// and how many times `term` occurs in that block's source before the hit
/// (so the find bar can mark the same one). As `line_col_target` counts
/// the reader's spans.
pub(crate) fn hit_target(doc: &Document, source: &str, line: usize, col: usize, term: &str) -> Option<(usize, usize)> {
    if doc.blocks.is_empty() || line == 0 {
        return None;
    }
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let at = line_col_byte(text, line, col);
    let mut first_block: HashMap<usize, usize> = HashMap::new();
    for (b, entry) in doc.blocks.iter().enumerate() {
        if let Some(origin) = entry.origin {
            first_block.entry(origin).or_insert(b);
        }
    }
    let spans = marklore_core::read::split(text);
    let mut slot = 0;
    for (i, sp) in spans.iter().enumerate() {
        let here = match sp.raw {
            Some(_) => 1,
            None => marklore_core::read::parse_blocks(&text[sp.from..sp.to]).len().max(1),
        };
        if at <= sp.to || i + 1 == spans.len() {
            if let Some(&block) = first_block.get(&slot) {
                let before = &text[sp.from.min(at)..at];
                let k = crate::find::find_in_str(before, term, false, usize::MAX).len();
                return Some((block, k));
            }
        }
        slot += here;
    }
    None
}

fn highlights(parts: &[(String, bool)], mark: gpui::Hsla) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let mut text = String::new();
    let mut ranges = Vec::new();
    for (t, hit) in parts {
        if *hit && !t.is_empty() {
            let style = HighlightStyle { background_color: Some(mark), ..Default::default() };
            ranges.push((text.len()..text.len() + t.len(), style));
        }
        text.push_str(t);
    }
    (text, ranges)
}

/// A hit line holding formulas (`library.js` `snippetMarkdown`): its text with
/// each formula typeset and the rest literal, the hits as byte ranges of the
/// flat text, a hit inside a formula marking the whole formula. `None` when
/// the line has no formula (it is drawn as highlighted text).
pub(crate) fn hit_label(parts: &[(String, bool)]) -> Option<(Flat, Vec<Range<usize>>)> {
    let text: String = parts.iter().map(|(t, _)| t.as_str()).collect();
    let math = marklore_index::fast::math(&text);
    if math.is_empty() {
        return None;
    }
    // Byte offset in the flat text, for an offset outside every formula.
    let flat_at = |x: usize| x - math.iter().filter(|&&(_, d)| d <= x).map(|&(c, d)| d - c - ATOM.len_utf8()).sum::<usize>();
    let mut marks: Vec<Range<usize>> = Vec::new();
    let mut at = 0;
    for (t, hit) in parts {
        if *hit && !t.is_empty() {
            let (mut a, mut b) = (at, at + t.len());
            for &(c, d) in &math {
                if a < d && b > c {
                    (a, b) = (a.min(c), b.max(d));
                }
            }
            match marks.last_mut() {
                Some(m) if a <= m.end => m.end = m.end.max(b),
                _ => marks.push(a..b),
            }
        }
        at += t.len();
    }
    let plain = |s: &str| Inline::Text { text: s.to_string(), marks: Default::default() };
    let mut inlines = Vec::new();
    let mut i = 0;
    for &(c, d) in &math {
        if c > i {
            inlines.push(plain(&text[i..c]));
        }
        let src = &text[c..d];
        inlines.push(match src.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")) {
            Some(tex) => Inline::Math { tex: tex.to_string(), delim: MathDelim::DoubleDollar },
            None => Inline::math(&src[1..src.len() - 1]),
        });
        i = d;
    }
    if i < text.len() {
        inlines.push(plain(&text[i..]));
    }
    Some((Flat::from_inlines(&inlines), marks.into_iter().map(|m| flat_at(m.start)..flat_at(m.end)).collect()))
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

struct OutsideCache {
    root: PathBuf,
    excluded: Vec<String>,
    walked_at: Instant,
    files: Vec<PathBuf>,
}

struct Shown {
    query: String,
    terms: Vec<String>,
    titles: Vec<Option<String>>,
    folders: Vec<Option<String>>,
    found: Results,
    notes: Vec<NoteView>,
    rows: Vec<Row>,
    info: Vec<String>,
    no_roots_notice: bool,
    outside_root: Option<PathBuf>,
    #[cfg(feature = "shot")]
    outside_from: usize,
}

fn rebuild_shown_rows(shown: &mut Shown, expanded: &HashSet<String>) {
    shown.notes = shown
        .found
        .results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let is_exp = expanded.contains(&marklore_index::paths::path_key(&r.path));
            note_view(
                r,
                shown.titles.get(i).and_then(|t| t.as_deref()),
                shown.folders.get(i).cloned().flatten(),
                &shown.terms,
                is_exp,
            )
        })
        .collect();
    shown.rows = rows(&shown.notes);
}

fn project_search_rows(results: &[NoteResult], notes: &[NoteView], rows: &[Row]) -> Vec<HierarchyRow> {
    rows.iter()
        .map(|&Row { note, kind }| {
            let (v, key) = (&notes[note], marklore_index::paths::path_key(&results[note].path));
            match kind {
                RowKind::Name => {
                    let disc = Disclosure::from_state(v.expanded || v.more > 0, !v.expanded);
                    HierarchyRow::node(key.clone(), key.clone(), 0, disc, Some(key), RowRole::Group)
                }
                RowKind::Hit(l) => {
                    let (h, id) = (&v.hits[l], format!("{key}#{}", v.hits[l].hit));
                    let fk = h.heading.then(|| id.clone());
                    HierarchyRow::node(id.clone(), id, 1 + usize::from(h.under_heading), Disclosure::None, fk, RowRole::Item)
                }
                RowKind::More => HierarchyRow::meta(format!("{key}#more"), format!("{key}#more"), 1, RowRole::Item),
            }
        })
        .collect()
}

/// `Esc`: gives up an `Enter` still waiting for its results and folds the
/// expanded notes; false when none was expanded.
fn collapse_expanded(s: &mut LibrarySearch) -> bool {
    s.enter_waits = None;
    if s.expanded.is_empty() {
        return false;
    }
    s.expanded.clear();
    if let Some(shown) = s.shown.as_mut() {
        rebuild_shown_rows(shown, &s.expanded);
    }
    s.sync_hierarchy();
    s.selected = s.selected.filter(|&i| i < s.hierarchy.len());
    true
}

pub(crate) struct LibrarySearch {
    roots: Vec<PathBuf>,
    store: Arc<RwLock<Store>>,
    outside_cache: Option<OutsideCache>,
    index_observed: bool,
    pub(crate) input: Entity<FindInput>,
    pub(crate) list_focus: FocusHandle,
    scroll: ScrollHandle,
    hierarchy: HierarchyList,
    /// The trimmed query typed, and its generation.
    query: String,
    epoch: u64,
    /// `Enter` pressed before the results of `query` were there: they open their
    /// first row in this window. Leaving the box or the list drops it.
    enter_waits: Option<(gpui::AnyWindowHandle, OpenDisposition, gpui::Subscription)>,
    /// The results shown; they stay until the next ones arrive.
    shown: Option<Shown>,
    expanded: HashSet<String>,
    selected: Option<usize>,
    pub(crate) query_ms: Option<f64>,
    last_progress: Instant,
    /// Typeset formulas of the hit lines (`hit_label` and `section_label`).
    formulas: crate::textblock::Formulas,
    pub(crate) row_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub(crate) list_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(feature = "shot")]
    pub(crate) peek_btn_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    _type_pause: Option<Task<()>>,
    _query: Option<Task<()>>,
}

fn peekable_search_rows(rows: &[Row]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(ix, r)| matches!(r.kind, RowKind::Name | RowKind::Hit(_)).then_some(ix))
        .collect()
}

fn search_row_location(
    shown: &Shown,
    row_ix: usize,
) -> Option<(PathBuf, PeekLocation, Option<(u32, u32, String)>)> {
    let &Row { note, kind } = shown.rows.get(row_ix)?;
    let (view, result) = (&shown.notes[note], &shown.found.results[note]);
    let hit_ix = match kind {
        RowKind::Hit(l) => Some(view.hits[l].hit),
        RowKind::Name => view.open,
        RowKind::More => return None,
    };
    let Some(h_ix) = hit_ix else {
        return Some((PathBuf::from(&result.path), PeekLocation::Top, None));
    };
    let h = &result.hits[h_ix];
    let fallback_heading = match kind {
        RowKind::Hit(l) => view.hits[l].section.clone(),
        _ => None,
    }
    .or_else(|| (!h.section.is_empty()).then(|| h.section.clone()));
    let location = PeekLocation::LineCol {
        line: h.line as usize,
        col: h.column as usize,
        terms: shown.found.terms.clone(),
        link_text: None,
        fallback_heading,
    };
    let target = (h.line, h.column, hit_term(&h.snippet, &shown.found.terms));
    Some((PathBuf::from(&result.path), location, Some(target)))
}

impl LibrarySearch {
    fn sync_hierarchy(&mut self) {
        let rows = self
            .shown
            .as_ref()
            .map(|v| project_search_rows(&v.found.results, &v.notes, &v.rows))
            .unwrap_or_default();
        self.hierarchy = HierarchyList::fixed(self.scroll.clone(), rows);
    }

    fn reset_results(&mut self) {
        self.query.clear();
        self.shown = None;
        self.sync_hierarchy();
        self.selected = None;
    }

    /// The row of a note or of a hit drawn at `pos`.
    pub(crate) fn note_row_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let shown = self.shown.as_ref()?;
        let bounds = self.row_bounds.borrow();
        bounds.iter().find_map(|(&ix, b)| {
            let row = shown.rows.get(ix).filter(|_| b.contains(&pos))?;
            matches!(row.kind, RowKind::Name | RowKind::Hit(_)).then_some(ix)
        })
    }

    #[cfg(feature = "shot")]
    pub(crate) fn idle(&self) -> bool {
        self._type_pause.is_none() && self._query.is_none()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn scroll_offset_y(&self) -> Option<f32> {
        (self.shown.is_some() && !self.query.is_empty())
            .then(|| -f32::from(self.scroll.offset().y))
    }
}

fn store_read(store: &RwLock<Store>) -> std::sync::RwLockReadGuard<'_, Store> {
    store.read().unwrap_or_else(|e| e.into_inner())
}

fn search_store_unlocked(
    store: &RwLock<Store>,
    q: &str,
    max_notes: usize,
    max_hits: usize,
    order: impl Fn(&str, &str) -> std::cmp::Ordering,
) -> Results {
    let snap = store_read(store).snapshot();
    query::search_snapshot(&snap, q, max_notes, max_hits, order)
}

/// The selection, when it is a short single line (app.js Ctrl+Shift+F).
fn selection_query(ed: &Editor, window: &Window, cx: &App) -> Option<String> {
    if ed.modes.is_source() {
        return ed.selection_seed_source(true, 100, cx);
    }
    if ed.is_split_shown() {
        let source_focused = ed
            .modes
            .source
            .as_ref()
            .is_some_and(|s| s.read(cx).focus.is_focused(window));
        let preview_focused = ed.focus.is_focused(window);
        if source_focused {
            return ed.selection_seed_source(true, 100, cx).or_else(|| {
                (!ed.editable)
                    .then(|| ed.selection_seed_rendered(true, 100))
                    .flatten()
            });
        }
        if preview_focused {
            return ed
                .selection_seed_rendered(true, 100)
                .or_else(|| ed.selection_seed_source(true, 100, cx));
        }
        return if !ed.editable || ed.modes.last_pane() == crate::editsplit::ActivePane::Source {
            ed.selection_seed_source(true, 100, cx)
                .or_else(|| ed.selection_seed_rendered(true, 100))
        } else {
            ed.selection_seed_rendered(true, 100)
                .or_else(|| ed.selection_seed_source(true, 100, cx))
        };
    }
    ed.selection_seed_rendered(true, 100)
}

impl Shell {
    /// The search of the library, following its link index.
    pub(crate) fn init_library_search(
        &mut self,
        roots: Vec<PathBuf>,
        index: Option<&Entity<crate::backlinks::LibraryIndex>>,
        _style: crate::textblock::TextStyle,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let input = cx.new(|cx| {
            FindInput::new_search(
                "library-search-input",
                INPUT_CTX,
                marklore_core::i18n::t("搜索笔记…"),
                false,
                move |ev, window, cx| {
                    let _ = weak.update(cx, |shell, cx| shell.on_library_search_input(ev, window, cx));
                },
                cx,
            )
        });
        let store = index
            .map(|i| i.read(cx).store())
            .unwrap_or_else(|| Arc::new(RwLock::new(Store::default())));
        let scroll = ScrollHandle::new();
        let hierarchy = HierarchyList::fixed(scroll.clone(), Vec::new());
        self.search = Some(LibrarySearch {
            roots,
            store,
            outside_cache: None,
            index_observed: index.is_some(),
            input,
            list_focus: cx.focus_handle(),
            scroll,
            hierarchy,
            query: String::new(),
            epoch: 0,
            enter_waits: None,
            shown: None,
            expanded: HashSet::new(),
            selected: None,
            query_ms: None,
            last_progress: Instant::now(),
            formulas: Default::default(),
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            list_bounds: Rc::new(Cell::new(None)),
            #[cfg(feature = "shot")]
            peek_btn_bounds: Rc::new(RefCell::new(HashMap::new())),
            _type_pause: None,
            _query: None,
        });
        if let Some(index) = index {
            self.observe_search_index(index, cx);
        }
    }

    fn observe_search_index(
        &mut self,
        index: &Entity<crate::backlinks::LibraryIndex>,
        cx: &mut Context<Self>,
    ) {
        cx.observe(index, |shell, index, cx| {
            let indexing = index.read(cx).is_indexing();
            if let Some(s) = shell.search.as_mut() {
                if indexing && s.last_progress.elapsed() < Duration::from_millis(css::PROGRESS_MS) {
                    return;
                }
                s.last_progress = Instant::now();
            }
            shell.library_search_again(cx);
        })
        .detach();
    }

    pub(crate) fn attach_search_index(
        &mut self,
        roots: Vec<PathBuf>,
        index: &Entity<crate::backlinks::LibraryIndex>,
        cx: &mut Context<Self>,
    ) {
        let observe = if let Some(s) = self.search.as_mut() {
            s.roots = roots;
            s.store = index.read(cx).store();
            let need = !s.index_observed;
            s.index_observed = true;
            need
        } else {
            false
        };
        if observe {
            self.observe_search_index(index, cx);
        }
        self.library_search_again(cx);
    }

    pub(crate) fn update_search_roots(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(s) = &mut self.search else { return };
        s.roots = roots;
        self.library_search_again(cx);
    }

    pub(crate) fn library_search_outside_changed(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &mut self.search else { return };
        s.outside_cache = None;
        self.library_search_again(cx);
    }

    pub(crate) fn library_search_refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.search {
            s.outside_cache = None;
        }
        self.library_search_again(cx);
    }

    pub(crate) fn clear_library_search(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.search.as_mut() {
            s.input.update(cx, |i, cx| i.set_text("", cx));
            s.epoch += 1;
            s.enter_waits = None;
            s._type_pause = None;
            s._query = None;
            s.expanded.clear();
            s.reset_results();
        }
        self.dismiss_search_peek(cx);
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn library_search_query(&self, cx: &gpui::App) -> String {
        self.search
            .as_ref()
            .map(|s| s.input.read(cx).text.clone())
            .unwrap_or_default()
    }

    fn on_library_search_input(&mut self, ev: SearchEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SearchEvent::Query(_) | SearchEvent::Cleared => self.library_search_typed(cx),
            SearchEvent::Submit(_) => self.enter_library_result(0, OpenDisposition::Default, window, cx),
            SearchEvent::StepList(true) => self.select_library_result(Some(0), window, cx),
            SearchEvent::Cancel => {
                if self.search.as_mut().is_some_and(collapse_expanded) {
                    cx.notify();
                } else if self.search.as_ref().is_some_and(|s| search_field::clear_and_focus(&s.input, window, cx)) {
                    self.library_search_typed(cx);
                } else {
                    self.restore_focus(window, cx);
                }
            }
            SearchEvent::StepList(false) | SearchEvent::Tab => {}
        }
    }

    /// The query changed: results follow after a short pause; an empty box
    /// brings the tree back, its current note shown.
    pub(crate) fn library_search_typed(&mut self, cx: &mut Context<Self>) {
        let active = self.active_path().map(Path::to_path_buf);
        let Some(s) = self.search.as_mut() else { return };
        if s.input.read(cx).marked.is_some() {
            return;
        }
        let q = js::trim(&s.input.read(cx).text).to_string();
        s.epoch += 1;
        s.enter_waits = None;
        s._type_pause = None;
        s._query = None;
        s.expanded.clear();
        if q.is_empty() {
            s.reset_results();
            if let (Some(tree), Some(path)) = (self.tree.as_mut(), active) {
                tree.reveal(&path, cx);
            }
            self.dismiss_search_peek(cx);
            cx.notify();
            return;
        }
        s.query = q;
        let epoch = s.epoch;
        s._type_pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(css::TYPE_PAUSE_MS)).await;
            let _ = this.update(cx, |shell, cx| {
                if let Some(s) = shell.search.as_mut() {
                    s._type_pause = None;
                }
                shell.run_library_search(epoch, false, cx);
            });
        }));
        cx.notify();
    }

    /// The same query again (the notes changed), keeping the list's place.
    fn library_search_again(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.search.as_mut() else { return };
        if s.query.is_empty() || s._type_pause.is_some() {
            return;
        }
        s.epoch += 1;
        let epoch = s.epoch;
        self.run_library_search(epoch, true, cx);
    }

    fn run_library_search(&mut self, epoch: u64, keep: bool, cx: &mut Context<Self>) {
        let outside = self.tree.as_ref().and_then(|t| t.outside.clone());
        let excluded = crate::settings::current().search_exclude;
        let Some(s) = self.search.as_mut() else { return };
        if epoch != s.epoch || s.query.is_empty() {
            return;
        }
        let has_roots = !s.roots.is_empty();
        let cached_outside = outside.as_ref().and_then(|dir| {
            let c = s.outside_cache.as_ref()?;
            (c.root == *dir
                && c.excluded == excluded
                && c.walked_at.elapsed() < Duration::from_secs(css::OUTSIDE_MAX_AGE_SECS))
            .then(|| c.files.clone())
        });
        let (q, store) = (s.query.clone(), s.store.clone());
        let task = cx.background_executor().spawn(async move {
            let t0 = Instant::now();
            let found = if js::len16(&q) > MAX_QUERY {
                None
            } else if has_roots {
                Some(search_store_unlocked(&store, &q, MAX_NOTES, MAX_HITS, locale_compare))
            } else {
                Some(Results { terms: query::parse_query(&q), total: 0, results: Vec::new() })
            };
            let fresh_outside = match (found.is_some(), outside, cached_outside) {
                (true, Some(dir), Some(files)) => Some((dir, files, false)),
                (true, Some(dir), None) => {
                    let mut files = marklore_core::backlinks::scan_library_bfs_excluding(
                        std::slice::from_ref(&dir),
                        &excluded,
                        |_| true,
                    );
                    files.sort_by(|a, b| {
                        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        locale_compare(an, bn).then_with(|| a.cmp(b))
                    });
                    Some((dir, files, true))
                }
                _ => None,
            };
            (q, found, fresh_outside, excluded, t0.elapsed().as_secs_f64() * 1000.0)
        });
        s._query = Some(cx.spawn(async move |this, cx| {
            let (q, found, fresh_outside, excluded, ms) = task.await;
            let _ = this.update(cx, |shell, cx| {
                shell.show_library_results(epoch, q, found, fresh_outside, excluded, ms, keep, cx)
            });
        }));
    }

    fn show_library_results(
        &mut self,
        epoch: u64,
        query: String,
        found: Option<Results>,
        fresh_outside: Option<(PathBuf, Vec<PathBuf>, bool)>,
        excluded: Vec<String>,
        ms: f64,
        keep: bool,
        cx: &mut Context<Self>,
    ) {
        let invalid = found.is_none();
        let mut found = found.unwrap_or_default();
        let terms = if found.terms.is_empty() { vec![query.to_lowercase()] } else { found.terms.clone() };
        #[cfg(feature = "shot")]
        let outside_from = found.results.len();
        let mut outside_root = None;
        let mut outside_added = 0usize;
        if let Some((dir, files, refreshed)) = fresh_outside {
            outside_root = Some(dir.clone());
            let shown_paths: HashSet<String> =
                found.results.iter().map(|r| r.path.to_lowercase()).collect();
            let extra = match_outside_files(&files, &terms, &shown_paths, css::OUTSIDE_LIMIT);
            outside_added = extra.len();
            found.results.extend(extra);
            if refreshed && let Some(s) = self.search.as_mut() {
                s.outside_cache = Some(OutsideCache {
                    root: dir,
                    excluded,
                    walked_at: Instant::now(),
                    files,
                });
            }
        }
        let titles: Vec<Option<String>> = if invalid {
            Vec::new()
        } else {
            found
                .results
                .iter()
                .map(|r| {
                    r.title
                        .as_deref()
                        .or_else(|| self.tree.as_ref().and_then(|t| t.title_of(Path::new(&r.path))))
                        .map(str::to_string)
                })
                .collect()
        };
        let indexing = self.library_index.as_ref().and_then(|l| {
            let r = l.read(cx);
            r.is_indexing().then(|| r.size())
        });
        let Some(s) = self.search.as_mut() else { return };
        if epoch != s.epoch {
            return;
        }
        s._query = None;
        s.query_ms = Some(ms);
        // Notes that changed while a new query was being looked up started it
        // again, to keep the place: that place is the last query's.
        let keep = keep && s.shown.as_ref().is_some_and(|sh| sh.query == query);
        if !keep {
            s.expanded.clear();
        }
        let folders = duplicate_folders(&found.results, &titles, &s.roots, outside_root.as_deref());
        let info = summary(&found, indexing, invalid, outside_added);
        let mut shown = Shown {
            query,
            terms,
            titles,
            folders,
            found,
            notes: Vec::new(),
            rows: Vec::new(),
            info,
            no_roots_notice: s.roots.is_empty(),
            outside_root,
            #[cfg(feature = "shot")]
            outside_from,
        };
        rebuild_shown_rows(&mut shown, &s.expanded);
        s.shown = Some(shown);
        s.sync_hierarchy();
        if let Some((handle, disposition, _)) = s.enter_waits.take() {
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = weak.update(cx, |shell, cx| shell.open_awaited_result(disposition, window, cx));
                });
            });
        }
        if keep {
            s.selected = s.selected.filter(|&i| i < s.hierarchy.len());
        } else {
            s.selected = None;
            s.hierarchy.scroll_to_top();
        }
        if keep {
            // Even the same row number can now refer to a different note.
            self.stop_sidebar_wait();
        } else {
            // Also the card of a tree row: the results take the tree's place.
            self.dismiss_list_peek(cx);
        }
        cx.notify();
    }

    pub(crate) fn select_library_result(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let picked = {
            let Some(s) = self.search.as_mut() else { return };
            match row {
                Some(r) => s
                    .hierarchy
                    .step_and_reveal(Some(r), ListStep::By(0), ListEdge::Clamp)
                    .inspect(|&r| {
                        s.selected = Some(r);
                        window.focus(&s.list_focus, cx);
                    }),
                None => {
                    s.selected = None;
                    window.focus(&s.input.read(cx).focus_handle(cx), cx);
                    None
                }
            }
        };
        if let Some(r) = picked {
            self.retarget_search_peek(r, f32::from(window.viewport_size().width), cx);
        }
        cx.notify();
    }

    fn step_library_result(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.search.as_ref() else { return };
        let next = s.hierarchy.step_cursor(s.selected, ListStep::By(if down { 1 } else { -1 }), StepEdge::ExitStart);
        self.select_library_result(next, window, cx);
    }

    pub(crate) fn is_search_results_shown(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|s| s.shown.is_some() && !s.query.is_empty())
    }

    fn search_pane_bounds(&self, row_bounds: Bounds<Pixels>, viewport_w: f32) -> (Bounds<Pixels>, bool) {
        if let Some(tree) = self.tree.as_ref() {
            return tree.pane_bounds(row_bounds, viewport_w);
        }
        let width = crate::shell_style::sidebar::width(viewport_w);
        (
            Bounds::new(
                gpui::point(px(0.0), row_bounds.origin.y),
                gpui::size(px(width), row_bounds.size.height),
            ),
            true,
        )
    }

    fn open_search_target(
        &mut self,
        path: PathBuf,
        target: Option<(u32, u32, String)>,
        row: usize,
        disposition: OpenDisposition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.search.as_mut() {
            s.selected = Some(row);
        }
        self.open(&path, disposition, window, cx);
        if self.active_path() != Some(path.as_path()) {
            return;
        }
        self.recent_add(&path, cx);
        if let (Some((line, column, term)), Some(ed)) = (target, self.editor().cloned()) {
            ed.update(cx, |e, cx| e.reveal_search_hit(line, column, &term, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn build_search_peek_request(
        &self,
        row_ix: usize,
        trigger: PeekTrigger,
        return_focus: Option<FocusHandle>,
        viewport_w: f32,
        cx: &Context<Self>,
    ) -> Option<PeekRequest> {
        let s = self.search.as_ref()?;
        let shown = s.shown.as_ref()?;
        let (path, location, target) = search_row_location(shown, row_ix)?;
        let library_root = s
            .roots
            .iter()
            .chain(shown.outside_root.iter())
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.as_os_str().len())
            .cloned();
        let row_bounds = s
            .row_bounds
            .borrow()
            .get(&row_ix)
            .copied()
            .or_else(|| s.list_bounds.get())
            .unwrap_or_default();
        let (pane_bounds, prefer_right) = self.search_pane_bounds(row_bounds, viewport_w);
        let need_source = matches!(location, PeekLocation::LineCol { .. });
        let live_doc = self.open_tab_live_doc(&path, need_source, cx);
        let steps = peekable_search_rows(&shown.rows);
        let step_pos = steps.iter().position(|&r| r == row_ix);
        let weak_step = cx.weak_entity();
        let step = step_pos.map(|idx| PeekStepControl {
            index: idx,
            total: steps.len(),
            on_step: Rc::new(move |delta, window, cx| {
                let vp_w = f32::from(window.viewport_size().width);
                let next_req = weak_step
                    .update(cx, |shell, cx| {
                        let s = shell.search.as_mut()?;
                        let shown = s.shown.as_ref()?;
                        let steps = peekable_search_rows(&shown.rows);
                        if steps.is_empty() {
                            return None;
                        }
                        let target_idx =
                            (idx as isize + delta).clamp(0, (steps.len() - 1) as isize) as usize;
                        let target_row = *steps.get(target_idx)?;
                        s.selected = Some(target_row);
                        s.hierarchy.reveal_index(target_row);
                        let focus = Some(s.list_focus.clone());
                        cx.notify();
                        let req = shell.build_search_peek_request(
                            target_row,
                            PeekTrigger::Explicit,
                            focus,
                            vp_w,
                            cx,
                        )?;
                        Some((shell.note_peek().clone(), req))
                    })
                    .ok()
                    .flatten();
                if let Some((pk, req)) = next_req {
                    pk.update(cx, |p, cx| p.request(req, cx));
                }
            }),
        });
        let weak_open = cx.weak_entity();
        let on_open: Rc<dyn Fn(PathBuf, OpenDisposition, &mut Window, &mut App)> = Rc::new(move |open_path, disposition, window, cx| {
            let target = target.clone();
            let _ = weak_open.update(cx, |shell, cx| {
                shell.open_search_target(open_path, target, row_ix, disposition, window, cx);
            });
        });
        Some(PeekRequest {
            path,
            library_root,
            location,
            placement: PeekPlacement::BesidePane {
                row_bounds,
                pane_bounds,
                prefer_right,
            },
            trigger,
            source: PeekSourceKind::SearchResult { row: row_ix },
            return_focus,
            step,
            on_open: Some(on_open),
            above_modal: false,
            live_doc: Some(live_doc),
        })
    }

    pub(crate) fn peek_library_result(
        &mut self,
        row: usize,
        select_row: bool,
        return_to_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target_row, focus) = {
            let Some(s) = self.search.as_mut() else { return };
            let Some(shown) = s.shown.as_ref() else { return };
            let chosen = match shown.rows.get(row).map(|r| r.kind) {
                Some(RowKind::Name | RowKind::Hit(_)) => Some(row),
                Some(RowKind::More) if !select_row => {
                    peekable_search_rows(&shown.rows).first().copied()
                }
                _ => None,
            };
            let Some(chosen) = chosen else { return };
            if select_row {
                s.selected = Some(chosen);
                s.hierarchy.reveal_index(chosen);
                window.focus(&s.list_focus, cx);
            }
            let focus = if return_to_input {
                s.input.read(cx).focus_handle(cx)
            } else {
                s.list_focus.clone()
            };
            (chosen, focus)
        };
        let vp_w = f32::from(window.viewport_size().width);
        let Some(req) =
            self.build_search_peek_request(target_row, PeekTrigger::Explicit, Some(focus), vp_w, cx)
        else {
            return;
        };
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.toggle(req, window, cx));
        cx.notify();
    }

    fn retarget_search_peek(&mut self, row: usize, viewport_w: f32, cx: &mut Context<Self>) {
        if !self.note_peek().read(cx).is_search_active() {
            return;
        }
        let focus = self.search.as_ref().map(|s| s.list_focus.clone());
        let Some(req) =
            self.build_search_peek_request(row, PeekTrigger::Explicit, focus, viewport_w, cx)
        else {
            return;
        };
        let pk = self.note_peek().clone();
        pk.update(cx, |p, cx| p.retarget_if_open(req, motion::PEEK_RETARGET_KEY, cx));
    }

    #[cfg(feature = "shot")]
    pub(crate) fn search_row_bounds(&self, row_1based: usize) -> Option<Bounds<Pixels>> {
        let ix = row_1based.checked_sub(1)?;
        self.search.as_ref()?.row_bounds.borrow().get(&ix).copied()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn search_peek_btn_bounds(&self, row_1based: usize) -> Option<Bounds<Pixels>> {
        let ix = row_1based.checked_sub(1)?;
        self.search.as_ref()?.peek_btn_bounds.borrow().get(&ix).copied()
    }

    /// `Enter`: opens row `row` of the results of the query in the box. While
    /// the list still shows another query's, the first new one opens instead,
    /// once they are there.
    fn enter_library_result(&mut self, row: usize, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let list = focus_state(self, window, cx).list;
        let Some(s) = self.search.as_mut() else { return };
        if s.query.is_empty() || s.shown.as_ref().is_some_and(|sh| sh.query == s.query) {
            self.open_library_result(row, disposition, window, cx);
            return;
        }
        let focus = if list { s.list_focus.clone() } else { s.input.read(cx).focus_handle(cx) };
        let left = cx.on_blur(&focus, window, |shell, _, _| {
            if let Some(s) = shell.search.as_mut() {
                s.enter_waits = None;
            }
        });
        s.enter_waits = Some((window.window_handle(), disposition, left));
    }

    /// The results `Enter` waited for are there: opens the first one, unless
    /// the search was left or its box holds other text by now.
    fn open_awaited_result(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let focus = focus_state(self, window, cx);
        let current = self
            .search
            .as_ref()
            .is_some_and(|s| js::trim(&s.input.read(cx).text) == s.query);
        if current && self.sidebar_visible && (focus.input || focus.list) {
            self.open_library_result(0, disposition, window, cx);
        }
    }

    /// Opens row `row`: expands `+N 更多`, collapses an expanded note on name
    /// click, or opens the note (and find bar on hit).
    pub(crate) fn open_library_result(&mut self, row: usize, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.search.as_mut() else { return };
        s.enter_waits = None;
        let is_open_note = s.hierarchy.row(row).is_some_and(|r| r.disclosure == Disclosure::Open);
        let Some(shown) = &mut s.shown else { return };
        let Some(&Row { note, kind }) = shown.rows.get(row) else { return };
        let key = marklore_index::paths::path_key(&shown.found.results[note].path);
        match kind {
            RowKind::More => {
                s.expanded.insert(key);
                rebuild_shown_rows(shown, &s.expanded);
                s.sync_hierarchy();
                s.selected = s.hierarchy.step_cursor(Some(row), ListStep::By(0), ListEdge::Clamp);
                window.focus(&s.list_focus, cx);
                cx.notify();
                return;
            }
            RowKind::Name if is_open_note && disposition == OpenDisposition::Default => {
                s.expanded.remove(&key);
                rebuild_shown_rows(shown, &s.expanded);
                s.sync_hierarchy();
                s.selected = s.hierarchy.index_of_id(&key);
                cx.notify();
                return;
            }
            _ => {}
        }
        if let Some((path, _, target)) = search_row_location(shown, row) {
            self.open_search_target(path, target, row, disposition, window, cx);
        }
    }

    /// Ctrl+Shift+F: the search box, with a short selection as the query.
    pub(crate) fn focus_library_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocks_shell_keys(cx) || self.search.is_none() {
            return;
        }
        self.show_sidebar(window, cx);
        let seed = self.editor().and_then(|e| selection_query(e.read(cx), window, cx));
        let Some(s) = self.search.as_ref() else { return };
        let input = s.input.clone();
        let changed = seed.filter(|t| *t != input.read(cx).text);
        if let Some(text) = &changed {
            input.update(cx, |i, cx| i.set_text(text, cx));
        }
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        input.update(cx, |i, cx| i.select_all_text(cx));
        if changed.is_some() {
            self.library_search_typed(cx);
        }
        cx.notify();
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// Which part of the search has the keyboard.
#[derive(Clone, Copy, Default)]
pub(crate) struct SearchFocus {
    input: bool,
    list: bool,
}

pub(crate) fn focus_state(shell: &Shell, window: &Window, cx: &App) -> SearchFocus {
    shell.search.as_ref().map_or_else(SearchFocus::default, |s| SearchFocus {
        input: s.input.read(cx).is_focused(window),
        list: s.list_focus.is_focused(window),
    })
}

/// The box above the tree, and the results in the tree's place while there
/// are any to show.
pub(crate) fn sidebar_parts(shell: &Shell, focus: SearchFocus, cx: &Context<Shell>) -> Option<(AnyElement, Option<AnyElement>)> {
    let s = shell.search.as_ref()?;
    Some((search_box(s, focus, cx), s.shown.as_ref().filter(|_| !s.query.is_empty()).map(|v| results(shell, s, v, focus, cx))))
}

fn search_box(s: &LibrarySearch, focus: SearchFocus, cx: &Context<Shell>) -> AnyElement {
    let weak = cx.weak_entity();
    SearchField::new("library-search-box", s.input.clone(), focus.input)
        .hover_border()
        .clear_button("library-search-clear", false, move |_, cx| {
            let _ = weak.update(cx, |shell, cx| shell.library_search_typed(cx));
        })
        .render(cx)
        .flex_none()
        .w_full()
        .cursor_text()
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("搜索文件名和笔记内容（Ctrl+Shift+F）")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_action(cx.listener(|shell, _: &InputPeek, w, cx| {
            let row = shell.search.as_ref().and_then(|s| s.selected).unwrap_or(0);
            shell.peek_library_result(row, false, true, w, cx);
        }))
        .on_action(cx.listener(|shell, _: &ResultOpenNewTab, w, cx| {
            shell.enter_library_result(0, OpenDisposition::NewTab, w, cx);
        }))
        .into_any_element()
}

fn results(shell: &Shell, s: &LibrarySearch, shown: &Shown, focus: SearchFocus, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let ui = crate::shell_style::ui_scale();
    let (xs, sm) = (ui.xs, ui.sm);
    let nav = sm.size;
    let active = shell.active_path();
    // The result whose preview card is open stays lit while the pointer is on the card.
    let peek_open = shell.note_peek().read(cx).list_row();
    let relative = |path: &str| {
        s.roots
            .iter()
            .chain(shown.outside_root.iter())
            .filter_map(|root| Path::new(path).strip_prefix(root).ok())
            .min_by_key(|p| p.as_os_str().len())
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .or_else(|| {
                Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| path.to_string())
    };
    s.row_bounds.borrow_mut().clear();
    s.list_bounds.set(None);
    #[cfg(feature = "shot")]
    s.peek_btn_bounds.borrow_mut().clear();
    let row_bounds = s.row_bounds.clone();
    let list_bounds = s.list_bounds.clone();
    #[cfg(feature = "shot")]
    let peek_btn_bounds = s.peek_btn_bounds.clone();
    let info_row = |line: String| {
        div()
            .flex_none()
            .w_full()
            .p(px(css::INFO_PAD))
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .text_color(p.muted)
            .child(line)
    };
    let mut list = div()
        .id("library-search-results")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .track_focus(&s.list_focus)
        .key_context(LIST_CTX)
        .on_action(cx.listener(|shell, _: &ResultDown, w, cx| shell.step_library_result(true, w, cx)))
        .on_action(cx.listener(|shell, _: &ResultUp, w, cx| shell.step_library_result(false, w, cx)))
        .on_action(cx.listener(|shell, _: &ResultOpen, w, cx| {
            if let Some(row) = shell.search.as_ref().and_then(|s| s.selected) {
                shell.enter_library_result(row, OpenDisposition::Default, w, cx);
            }
        }))
        .on_action(cx.listener(|shell, _: &ResultOpenNewTab, w, cx| {
            if let Some(row) = shell.search.as_ref().and_then(|s| s.selected) {
                shell.enter_library_result(row, OpenDisposition::NewTab, w, cx);
            }
        }))
        .on_action(cx.listener(|shell, _: &ResultPeek, w, cx| {
            if let Some(row) = shell.search.as_ref().and_then(|s| s.selected) {
                shell.peek_library_result(row, true, false, w, cx);
            }
        }))
        .on_action(cx.listener(|shell, _: &ResultLeave, w, cx| {
            if shell.search.as_mut().is_some_and(collapse_expanded) {
                cx.notify();
            } else {
                shell.select_library_result(None, w, cx);
            }
        }))
        .on_action(cx.listener(|_, _: &ResultSwallow, _, _| {}));
    if shown.no_roots_notice {
        list = list.child(info_row(marklore_core::i18n::t("用“打开文件夹”加入笔记库后，可以搜索笔记内容").to_string()));
    }
    let make_peek_btn = |ix: usize, grp: String| {
        let ring = focus.list && s.selected == Some(ix);
        let btn = icons::compact_icon_box(("search-peek-btn", ix), Icon::Eye, p.muted)
            .when(!ring, |d| d.opacity(0.0).group_hover(grp, |st| st.opacity(1.0)))
            .cursor_pointer()
            .hover(move |st| st.bg(p.hover).text_color(p.ink))
            .active(move |st| st.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("预览笔记（Space）")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |shell, _, w, cx| {
                cx.stop_propagation();
                shell.peek_library_result(ix, true, false, w, cx);
            }));
        #[cfg(feature = "shot")]
        {
            let map = peek_btn_bounds.clone();
            div()
                .relative()
                .flex_none()
                .child(btn)
                .child(canvas(|_, _, _| (), move |bounds, _, _, _| { map.borrow_mut().insert(ix, bounds); }).absolute().inset_0())
                .into_any_element()
        }
        #[cfg(not(feature = "shot"))]
        btn.into_any_element()
    };
    let tail = shown.info.iter().enumerate().map(|(i, line)| {
        info_row(line.clone())
            .when(i == 0 && s.hierarchy.len() > 0, |d| d.mt(px(css::NOTE_GAP)))
            .into_any_element()
    });
    let scrolled = cx.weak_entity();
    let on_scroll: crate::smooth_scroll::OnScrollHook = Rc::new(move |_, cx| {
        let _ = scrolled.update(cx, |shell, cx| shell.on_sidebar_list_scrolled(cx));
    });
    let list = s.hierarchy.mount_fixed(
        list,
        "library-search-results-smooth",
        Some(on_scroll),
        |ix, hrow| {
            let row = &shown.rows[ix];
            let (view, result) = (&shown.notes[row.note], &shown.found.results[row.note]);
            let ring = focus.list && s.selected == Some(ix);
            let (is_name, is_more) = (hrow.depth == 0, matches!(row.kind, RowKind::More));
            let pad_left = s.hierarchy.row_indent_steps_px(
                ix,
                css::NAME_PAD_X - css::RING,
                css::HIT_PAD_LEFT - css::NAME_PAD_X,
                css::HIT_NEST_INDENT,
                None,
            );
            let pad_right = (if is_name { css::NAME_PAD_X } else { css::HIT_PAD_RIGHT }) - css::RING;
            let pad_y = (if is_name { css::NAME_PAD_Y } else { css::HIT_PAD_Y }) - css::RING;
            let row_group = format!("search-row-{ix}");
            let base = div()
                .id(("library-search-row", ix))
                .relative()
                .flex_none()
                .w_full()
                .rounded(px(radius::SM))
                .pl(px(pad_left))
                .pr(px(pad_right))
                .py(px(pad_y))
                .when(ring, |d| {
                    d.bg(p.hover)
                        .child(crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row))
                })
                .when(crate::linkpreview::row_lit(false, peek_open, crate::linkpreview::PeekListRow::Search(ix)), |d| d.bg(p.hover))
                .cursor_pointer()
                .when(!is_more, |d| d.group(row_group.clone()).hover(move |st| st.bg(p.hover)))
                .active(move |st| st.bg(p.pressed))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .map(|d| {
                    on_open_click(d, cx.listener(move |shell, ev, w, cx| {
                        shell.open_library_result(ix, OpenDisposition::of_click(ev), w, cx);
                    }))
                });
            let el = match row.kind {
                RowKind::Name => {
                    let current = active.is_some_and(|a| marklore_core::backlinks::same_path(a, Path::new(&result.path)));
                    let (text, marks) = highlights(&view.title, p.search_mark);
                    let title_el = div()
                        .when(view.folder.is_none(), |d| d.flex_1())
                        .when(view.folder.is_some(), |d| d.flex_initial())
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(StyledText::new(text).with_highlights(marks));
                    base.when(ix > 0, |d| d.mt(px(css::NOTE_GAP)))
                        .flex()
                        .items_center()
                        .gap(px(css::NAME_GAP))
                        .text_size(px(nav))
                        .line_height(px(sm.line_height))
                        .font_weight(css::NAME_WEIGHT)
                        .text_color(if current { p.accent } else { p.ink })
                        .when(current, |d| d.bg(p.hover))
                        .tooltip(crate::tooltip::Tooltip::text(relative(&result.path)))
                        .child(title_el)
                        .children(view.folder.as_deref().map(|folder| {
                            div()
                                .flex_1()
                                .min_w(px(css::FOLDER_MIN_W))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(xs.size))
                                .font_weight(xs.weight)
                                .text_color(p.muted)
                                .child(left_elide_path(folder, css::FOLDER_MAX_UNITS))
                        }))
                        .when(view.count > 0, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(px(xs.size))
                                    .font_weight(xs.weight)
                                    .font_features(crate::shell_style::tabular_nums())
                                    .text_color(p.muted)
                                    .child(view.count.to_string()),
                            )
                        })
                }
                RowKind::Hit(l) => {
                    let hit = &view.hits[l];
                    let line_no = result.hits[hit.hit].line;
                    let (text, marks) = highlights(&hit.parts, p.search_mark);
                    let inline_label = |flat, hits, size: f32, lh: f32, weight, wrap| {
                        let mut style = shell.style.clone();
                        style.font = ui_font(cx);
                        style.font.weight = weight;
                        (style.size, style.line_height, style.code_bg) = (px(size), lh / size, p.inline_code_bg);
                        crate::textblock::InlineLabel { flat, hits, hit_bg: p.search_mark, style, formulas: s.formulas.clone(), wrap }
                    };
                    let content = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .children(hit.section.as_ref().map(|name| {
                            let base_sec = div()
                                .w_full()
                                .mt(px(css::SECTION_TOP_GAP))
                                .overflow_hidden()
                                .text_size(px(xs.size))
                                .line_height(px(xs.line_height))
                                .text_color(p.muted);
                            match &hit.section_flat {
                                Some(flat) => base_sec
                                    .max_h(px(xs.line_height))
                                    .child(inline_label(flat.clone(), Vec::new(), xs.size, xs.line_height, xs.weight, false)),
                                None => base_sec.text_ellipsis().whitespace_nowrap().child(format!("§ {name}")),
                            }
                        }))
                        .child({
                            let lines = if hit.heading { 1 } else { css::HIT_LINES };
                            let weight = if hit.heading { css::HEADING_WEIGHT } else { sm.weight };
                            let line = div()
                                .w_full()
                                .overflow_hidden()
                                .font_weight(weight)
                                .when(hit.heading, |d| d.text_color(p.ink));
                            match hit_label(&hit.parts) {
                                // Formulas typeset (`typesetLater`); no ellipsis then.
                                Some((flat, hits)) => line
                                    .max_h(px(sm.line_height * lines as f32))
                                    .child(inline_label(flat, hits, sm.size, sm.line_height, weight, true)),
                                None => line
                                    .text_ellipsis()
                                    .line_clamp(lines)
                                    .child(StyledText::new(text).with_highlights(marks)),
                            }
                        });
                    base.flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S1))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.search_hit_fg)
                        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::tf!("第 {line_no} 行", line_no => line_no)))
                        .child(content)
                }
                RowKind::More => base
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight)
                    .text_color(p.muted)
                    .hover(move |st| st.bg(p.hover).text_color(p.ink))
                    .child(marklore_core::i18n::tf!("+{} 更多", view.more)),
            };
            el.when(!is_more, |d| {
                let rb = row_bounds.clone();
                d.child(make_peek_btn(ix, row_group)).child(
                    canvas(|_, _, _| (), move |bounds, _, _, _| { rb.borrow_mut().insert(ix, bounds); })
                        .absolute()
                        .inset_0(),
                )
            })
            .into_any_element()
        },
        tail,
    );
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(list)
        .child(crate::floating::record_bounds(list_bounds, None))
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Scripted runs
// ---------------------------------------------------------------------------

/// `search <query>`, `search-results`, `search-open <row>` (1-based),
/// `search-focus` (Ctrl+Shift+F), `search-state`.
#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "search" | "search-focus" | "search-results" | "search-open" | "search-state" | "search-style" => {
            Some(script_step(&handle.0, cmd, arg, cx))
        }
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(shell: &gpui::WindowHandle<Shell>, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    shell
        .update(cx, |shell, window, cx| {
            let Some(s) = shell.search.as_ref() else { return Err("no library search".to_string()) };
            match cmd {
                "search" => {
                    let input = s.input.clone();
                    input.update(cx, |i, cx| i.set_text(arg, cx));
                    shell.library_search_typed(cx);
                    Ok(String::new())
                }
                "search-focus" => {
                    shell.focus_library_search(window, cx);
                    Ok(s_text(shell, cx))
                }
                "search-results" => Ok(script_results(s)),
                "search-open" => {
                    let row: usize = arg.trim().parse().map_err(|_| format!("bad row {arg:?}"))?;
                    shell.open_library_result(row.saturating_sub(1), OpenDisposition::Default, window, cx);
                    let name = shell.active_path().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
                    let find = shell.editor().map(|e| {
                        let ed = e.read(cx);
                        match &ed.find {
                            Some(f) => format!(
                                "find={:?} match={}/{} block={}",
                                ed.find_input.read(cx).text,
                                f.current.map_or(0, |i| i + 1),
                                f.matches.len(),
                                f.current.and_then(|i| f.matches.get(i)).map_or(0, |m| m.block)
                            ),
                            None => "find closed".into(),
                        }
                    });
                    Ok(format!("opened {} {}", name.unwrap_or_else(|| "-".into()), find.unwrap_or_default()))
                }
                "search-state" => Ok(format!(
                    "query={:?} rows={} selected={:?} input_focused={} list_focused={}",
                    s.query,
                    s.hierarchy.len(),
                    s.selected.map(|i| i + 1),
                    s.input.read(cx).is_focused(window),
                    s.list_focus.is_focused(window)
                )),
                "search-style" => {
                    let p = crate::theme::palette();
                    Ok(format!(
                        "name_weight={:.0} heading_weight={:.0} hit_fg_muted={} hit_pad_y={:.0} section_gap={:.0} hit_nest_indent={:.0}",
                        css::NAME_WEIGHT.0,
                        css::HEADING_WEIGHT.0,
                        p.search_hit_fg != p.ink,
                        css::HIT_PAD_Y,
                        css::SECTION_TOP_GAP,
                        css::HIT_NEST_INDENT,
                    ))
                }
                other => Err(format!("unknown step {other:?}")),
            }
        })
        .map_err(|e| e.to_string())?
}

#[cfg(feature = "shot")]
fn s_text(shell: &Shell, cx: &App) -> String {
    shell.search.as_ref().map(|s| format!("box={:?}", s.input.read(cx).text)).unwrap_or_default()
}

#[cfg(feature = "shot")]
fn script_results(s: &LibrarySearch) -> String {
    let Some(shown) = &s.shown else { return "none".into() };
    let mark = |parts: &[(String, bool)]| -> String {
        parts.iter().map(|(t, m)| if *m { format!("[{t}]") } else { t.clone() }).collect()
    };
    let mut out = vec![format!("query={:?} terms={:?}", shown.query, shown.found.terms)];
    for (ix, row) in shown.rows.iter().enumerate() {
        let view = &shown.notes[row.note];
        let r = &shown.found.results[row.note];
        match row.kind {
            RowKind::Name => {
                let fname = Path::new(&r.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let folder = view
                    .folder
                    .as_deref()
                    .map(|f| format!(" [{}]", left_elide_path(f, css::FOLDER_MAX_UNITS)))
                    .unwrap_or_default();
                out.push(format!("{} {}{} ({}) count={}", ix + 1, mark(&view.title), folder, fname, view.count));
            }
            RowKind::Hit(l) => {
                let h = &view.hits[l];
                let line = r.hits[h.hit].line;
                let section = h.section.as_deref().map(|n| format!("§ {n} ")).unwrap_or_default();
                let indent = if h.under_heading { "    " } else { "  " };
                out.push(format!("{} {indent}L{line} {section}{}{}", ix + 1, if h.heading { "# " } else { "" }, mark(&h.parts)));
            }
            RowKind::More => {
                out.push(format!("{}   +{} 更多", ix + 1, view.more)); // i18n-ignore
            }
        }
    }
    out.extend(shown.info.iter().cloned());
    format!("\n{}", out.join("\n"))
}

#[cfg(feature = "shot")]
pub(crate) fn script_detail(shell: &gpui::WindowHandle<Shell>, cx: &App) -> Result<String, String> {
    let s = shell
        .read(cx)
        .map_err(|e| e.to_string())?
        .search
        .as_ref()
        .ok_or_else(|| "no library search".to_string())?;
    let Some(shown) = &s.shown else {
        return Ok("none".into());
    };
    let mut out = vec![format!(
        "no_roots_notice={} outside_root={}",
        shown.no_roots_notice,
        shown.outside_root.is_some()
    )];
    for (ix, row) in shown.rows.iter().enumerate() {
        let r = &shown.found.results[row.note];
        match row.kind {
            RowKind::Name => out.push(format!(
                "{} outside={} name={}",
                ix + 1,
                row.note >= shown.outside_from,
                r.name
            )),
            RowKind::Hit(l) => {
                let h = &shown.notes[row.note].hits[l];
                let atoms = h.section_flat.as_ref().map_or(0, |f| f.atoms.len());
                out.push(format!(
                    "{} section={:?} section_atoms={atoms}",
                    ix + 1,
                    h.section.as_deref().unwrap_or("")
                ));
            }
            RowKind::More => out.push(format!("{} more={}", ix + 1, shown.notes[row.note].more)),
        }
    }
    Ok(format!("\n{}", out.join("\n")))
}

/// Waits for the index and the query in flight; logs how long the first
/// read and the last query took.
#[cfg(feature = "shot")]
pub(crate) fn script_status(shell: &gpui::WindowHandle<Shell>, cx: &App) -> Option<(bool, String)> {
    let shell = shell.read(cx).ok()?;
    let s = shell.search.as_ref()?;
    let notes = store_read(&s.store).notes.len();
    let (lib_idle, index_ms) = shell
        .library_index
        .as_ref()
        .map_or((true, None), |l| {
            let r = l.read(cx);
            (r.is_idle(), r.last_scan_ms_f64())
        });
    Some((
        lib_idle && s.idle(),
        format!(
            "indexed={notes} index_ms={} query_ms={}",
            index_ms.map_or("-".into(), |v| format!("{v:.1}")),
            s.query_ms.map_or("-".into(), |v| format!("{v:.2}"))
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_index::query::Hit;

    #[cfg(feature = "shot")]
    impl LibrarySearch {
        pub(crate) fn show_test_hit(&mut self, path: &Path) {
            let result = NoteResult {
                path: path.to_string_lossy().into_owned(),
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                title: None,
                name_hit: false,
                count: 1,
                hits: vec![hit(3, false, "", "target")],
            };
            let terms = vec!["target".to_owned()];
            let mut shown = Shown {
                query: "target".into(), terms: terms.clone(), titles: vec![None], folders: vec![None],
                found: Results { terms, total: 1, results: vec![result] },
                notes: Vec::new(), rows: Vec::new(), info: Vec::new(),
                no_roots_notice: false, outside_root: None,
                #[cfg(feature = "shot")]
                outside_from: 1,
            };
            rebuild_shown_rows(&mut shown, &self.expanded);
            self.shown = Some(shown);
            self.sync_hierarchy();
        }
    }

    fn hit(line: u32, heading: bool, section: &str, text: &str) -> Hit {
        Hit { line, column: 1, section: section.into(), heading, snippet: vec![(text.into(), false)] }
    }

    #[test]
    fn a_result_reads_as_electron_lists_it() {
        let r = NoteResult {
            path: "/kb/Proof techniques.md".into(),
            name: "Proof techniques.md".into(),
            title: None,
            name_hit: true,
            count: 9,
            hits: vec![
                hit(1, true, "", "Proof techniques"),
                hit(3, false, "Proof techniques", "A proof is an argument."),
                hit(5, true, "", "Induction"),
                hit(7, false, "Induction", "Proof by induction"),
            ],
        };
        let terms = vec!["proof".to_string()];
        let v = note_view(&r, None, None, &terms, false);
        // The title's own line is left out; the name opens the first line listed.
        assert_eq!(v.open, Some(1));
        assert_eq!(v.hits.iter().map(|h| h.hit).collect::<Vec<_>>(), vec![1, 2, 3]);
        // The section under the name is not named again; a heading found names the next.
        assert_eq!(v.hits[0].section, None);
        assert!(v.hits[1].heading);
        assert!(!v.hits[1].under_heading);
        assert_eq!(v.hits[2].section, None);
        assert!(v.hits[2].under_heading);
        assert_eq!(v.title, vec![("Proof".to_string(), true), (" techniques".to_string(), false)]);
        // With a title from the tree, its line is not the title's, so it stays.
        let v = note_view(&r, Some("Techniques of proof"), None, &terms, false);
        assert_eq!(v.open, Some(0));
        assert_eq!(v.hits.len(), 3);
        // The heading found names the section of the line under it.
        assert!(v.hits[0].heading);
        assert_eq!(v.hits[1].section, None);
        assert!(v.hits[1].under_heading);
        let mut other = r.clone();
        other.hits[1].section = "Elsewhere".into();
        assert_eq!(note_view(&other, Some("x"), None, &terms, false).hits[1].section, Some("Elsewhere".into()));
        assert_eq!(v.more, 1);
        assert_eq!(rows(&[v.clone(), v]).len(), 10);
    }

    #[test]
    fn the_summary_says_how_many() {
        let mut found = Results { terms: vec!["x".into()], total: 0, results: Vec::new() };
        assert_eq!(summary(&found, None, false, 0), vec!["没有匹配的笔记".to_string()]);
        assert_eq!(summary(&found, None, false, 2), vec!["共 2 篇笔记".to_string()]);
        found.total = 3;
        assert_eq!(summary(&found, Some(120), false, 0)[1], "正在读取笔记库（已读 120 篇），结果会继续更新");
        assert_eq!(summary(&found, None, false, 0)[0], "共 3 篇笔记，仅显示前 0 篇");
        assert_eq!(summary(&found, None, false, 1)[0], "共 4 篇笔记");
        assert_eq!(summary(&found, None, true, 0), vec!["无效搜索".to_string()]);
    }

    #[test]
    fn outside_filename_matching_deduplicates_and_strips_note_extensions() {
        let files = vec![
            PathBuf::from("/out/Alpha Target.md"),
            PathBuf::from("/out/Beta_target.mkd"),
            PathBuf::from("/out/AlreadyIndexed.md"),
            PathBuf::from("/out/Other.txt"),
        ];
        let shown = HashSet::from(["/out/alreadyindexed.md".to_string()]);
        let hits = match_outside_files(&files, &["target".into()], &shown, 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].name, "Alpha Target.md");
        assert_eq!(hits[1].name, "Beta_target.mkd");
        assert!(hits.iter().all(|h| h.count == 0 && h.hits.is_empty()));
        assert_eq!(match_outside_files(&files, &["already".into()], &shown, 10).len(), 0);
        assert_eq!(match_outside_files(&files, &["other".into()], &shown, 10).len(), 1);
    }

    #[test]
    fn section_labels_parse_math_and_markdown_headings_into_flat_atoms() {
        assert!(section_label("Plain Heading").is_none());
        let f = section_label(r"梯度下降 $\nabla f(x)$ 与 收敛").expect("math section");
        assert_eq!(f.atoms.len(), 1);
        assert!(matches!(&f.atoms[0], Inline::Math { tex, .. } if tex == r"\nabla f(x)"));
        let paren = section_label(r"欧拉 \(e^{i\pi}+1=0\)").expect("paren math section");
        assert!(matches!(&paren.atoms[0], Inline::Math { tex, .. } if tex == r"e^{i\pi}+1=0"));

        let mut store = Store::default();
        let n = marklore_index::store::Note::searchable(
            "/kb/m.md",
            0.0,
            "# Title\n\n## **粗体** `code` $\\nabla f(x)$ [link](a.md)\n\nmatch line\n".to_string(),
        );
        store.notes.insert(n.key.clone(), Arc::new(n));
        let res = query::search_snapshot(&store.snapshot(), "match", 10, 4, |a, b| a.cmp(b));
        let view = note_view(&res.results[0], None, None, &res.terms, false);
        assert_eq!(view.hits[0].section.as_deref(), Some("粗体 code $\\nabla f(x)$ link"));
        assert_eq!(view.hits[0].section_flat.as_ref().map(|x| x.atoms.len()), Some(1));
    }

    #[test]
    fn the_find_bar_marks_the_term_the_line_shows() {
        let terms = vec!["proof".to_string(), "lemma".to_string()];
        let parts = vec![("A ".to_string(), false), ("Lemma".to_string(), true)];
        assert_eq!(hit_term(&parts, &terms), "lemma");
        assert_eq!(hit_term(&[("x".into(), false)], &terms), "proof");
    }

    #[test]
    fn hit_lines_typeset_formulas_and_mark_a_hit_inside_one_whole() {
        let part = |t: &str, hit: bool| (t.to_string(), hit);
        // A hit beside the formula: the formula typeset, the hit as written.
        let (flat, hits) = hit_label(&[part("Area", true), part(" is $x^2$ [a].", false)]).unwrap();
        assert_eq!(flat.text, format!("Area is {ATOM} [a]."));
        assert!(matches!(&flat.atoms[0], Inline::Math { tex, .. } if tex == "x^2"));
        assert_eq!(hits, vec![0..4]);
        // A hit inside a formula marks all of it.
        let (flat, hits) =
            hit_label(&[part("see ", false), part("y", true), part(" $$a+x_1$$ $x", false), part("_1$", true)]).unwrap();
        assert_eq!(flat.text, format!("see y {ATOM} {ATOM}"));
        assert_eq!(hits.iter().map(|r| &flat.text[r.clone()]).collect::<Vec<_>>(), vec!["y", ATOM.to_string().as_str()]);
        assert!(hit_label(&[part("no formula", true)]).is_none());
    }

    #[test]
    fn a_hit_lands_on_its_block_and_occurrence() {
        let src = "# Title\n\nFirst proof line\nsecond proof line, PROOF\n\n- item\n- a proof here\n";
        let doc = Document::open(src);
        // Line 4, at its first "proof": the paragraph (block 1), the second occurrence in it.
        assert_eq!(hit_target(&doc, src, 4, 8, "proof"), Some((1, 1)));
        // Line 4, at "PROOF" (column 20): the third.
        assert_eq!(hit_target(&doc, src, 4, 20, "proof"), Some((1, 2)));
        assert_eq!(hit_target(&doc, src, 7, 5, "proof").map(|t| t.1), Some(0));
        assert_eq!(hit_target(&doc, src, 0, 1, "proof"), None);
    }

    #[test]
    fn search_releases_store_read_lock_before_ranking_and_snippets() {
        let mut store = Store::default();
        for (name, body) in [
            ("/kb/a.md", "# Alpha\n\nTarget proof here.\n"),
            ("/kb/b.md", "# Beta\n\nAnother proof line.\n"),
        ] {
            let n = marklore_index::store::Note::searchable(name, 0.0, body.to_string());
            store.notes.insert(n.key.clone(), std::sync::Arc::new(n));
        }
        let lock = RwLock::new(store);
        let res = search_store_unlocked(&lock, "proof", 10, 4, |a, b| {
            assert!(lock.try_write().is_ok(), "store read lock still held during search");
            a.cmp(b)
        });
        assert_eq!(res.total, 2);
        assert_eq!(res.results.len(), 2);
    }

    #[test]
    fn search_hierarchy_tokens_restore_weights_and_hit_contrast() {
        assert_eq!(css::NAME_WEIGHT, gpui::FontWeight::SEMIBOLD);
        assert_eq!(css::HEADING_WEIGHT, gpui::FontWeight::SEMIBOLD);
        assert!(css::HIT_PAD_Y < css::NOTE_GAP);
        for theme in [crate::theme::Theme::Light, crate::theme::Theme::Dark] {
            let p = crate::theme::palette_for(theme);
            assert_ne!(p.search_hit_fg, p.ink);
            assert_ne!(p.search_hit_fg, p.muted);
        }
    }

    #[test]
    fn unexpanded_subfolder_resolves_indexed_title_and_dedups_h1() {
        let mut store = Store::default();
        let n = marklore_index::store::Note::searchable(
            "/kb/nested/sub-diff.md",
            0.0,
            "# Nested Target Heading\n\nLine in unexpanded subfolder mentioning target.\n".to_string(),
        );
        store.notes.insert(n.key.clone(), std::sync::Arc::new(n));
        let res = query::search_snapshot(&store.snapshot(), "target", 10, 4, str::cmp);
        assert_eq!(res.results.len(), 1);
        let r = &res.results[0];
        assert_eq!(r.title.as_deref(), Some("Nested Target Heading"));
        let view = note_view(r, r.title.as_deref(), None, &res.terms, false);
        let title_text: String = view.title.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(title_text, "Nested Target Heading");
        assert_eq!(view.hits.len(), 1);
        assert!(!view.hits[0].heading);
        assert_eq!(r.hits[view.hits[0].hit].line, 3);
    }

    #[test]
    fn duplicate_titles_show_relative_parent_and_keep_title_only_hit() {
        let root = PathBuf::from("/kb");
        let results = vec![
            NoteResult {
                path: "/kb/alpha/Overview.md".into(),
                name: "Overview.md".into(),
                title: Some("Overview".into()),
                name_hit: true,
                count: 2,
                hits: vec![
                    hit(1, true, "", "Overview"),
                    hit(3, false, "Overview", "Overview of alpha target."),
                ],
            },
            NoteResult {
                path: "/kb/beta/Overview.md".into(),
                name: "Overview.md".into(),
                title: Some("overview".into()),
                name_hit: true,
                count: 1,
                hits: vec![hit(1, true, "", "overview")],
            },
            NoteResult {
                path: "/kb/Unique.md".into(),
                name: "Unique.md".into(),
                title: Some("Unique".into()),
                name_hit: false,
                count: 1,
                hits: vec![hit(3, false, "", "Unique overview")],
            },
        ];
        let titles: Vec<Option<String>> = results.iter().map(|r| r.title.clone()).collect();
        let folders = duplicate_folders(&results, &titles, std::slice::from_ref(&root), None);
        assert_eq!(folders, vec![Some("alpha".into()), Some("beta".into()), None]);

        let multi = duplicate_folders(
            &results,
            &titles,
            &[PathBuf::from("/kb"), PathBuf::from("/notes")],
            None,
        );
        assert_eq!(multi, vec![Some("kb/alpha".into()), Some("kb/beta".into()), None]);

        let beta_view = note_view(&results[1], results[1].title.as_deref(), folders[1].clone(), &["overview".into()], false);
        assert_eq!(beta_view.folder.as_deref(), Some("beta"));
        assert_eq!(beta_view.hits.len(), 1);
        assert_eq!(beta_view.open, Some(0));

        assert_eq!(left_elide_path("alpha", 18), "alpha");
        assert_eq!(left_elide_path("very/long/nested/folder/alpha", 18), "…/folder/alpha");
        assert_eq!(left_elide_path("very-long-single-folder-name", 18), "…ingle-folder-name");
        assert_eq!(left_elide_path("上级目录/子目录/很长文件夹", 18), "…/很长文件夹");
    }

    #[test]
    fn hierarchy_indent_nested_sections_and_more_expansion() {
        assert_eq!(css::HIT_NEST_INDENT, 12.0);
        let r = NoteResult {
            path: "/kb/ManyHits.md".into(),
            name: "ManyHits.md".into(),
            title: Some("Many Hits".into()),
            name_hit: false,
            count: 7,
            hits: vec![
                hit(5, false, "Part 1", "target hit 1"),
                hit(7, false, "Part 1", "target hit 2"),
                hit(11, false, "Part 2", "target hit 3"),
                hit(13, false, "Part 2", "target hit 4"),
                hit(17, false, "Part 2 › Part 2.1", "target hit 5"),
                hit(21, false, "Part 3", "target hit 6"),
                hit(23, false, "Part 3", "target hit 7"),
            ],
        };
        let terms = vec!["target".to_string()];
        let collapsed = note_view(&r, r.title.as_deref(), None, &terms, false);
        assert_eq!(collapsed.hits.len(), 3);
        assert_eq!(collapsed.more, 4);
        assert!(!collapsed.expanded);
        assert_eq!(
            rows(&[collapsed.clone()]).last().map(|row| row.kind),
            Some(RowKind::More)
        );

        let expanded = note_view(&r, r.title.as_deref(), None, &terms, true);
        assert_eq!(expanded.hits.len(), 7);
        assert_eq!(expanded.more, 0);
        assert!(expanded.expanded);
        assert_eq!(expanded.hits[4].section.as_deref(), Some("Part 2 › Part 2.1"));
        assert_eq!(
            rows(&[expanded]).last().map(|row| row.kind),
            Some(RowKind::Hit(6))
        );

        let nested = NoteResult {
            path: "/kb/Nest.md".into(),
            name: "Nest.md".into(),
            title: Some("Nest".into()),
            name_hit: false,
            count: 3,
            hits: vec![
                hit(5, true, "", "Alpha target"),
                hit(7, false, "Alpha target", "Under heading"),
                hit(11, false, "Alpha target › Sub", "In sub"),
            ],
        };
        let nv = note_view(&nested, nested.title.as_deref(), None, &terms, false);
        assert!(!nv.hits[0].under_heading);
        assert!(nv.hits[1].under_heading);
        assert!(!nv.hits[2].under_heading);
        assert_eq!(nv.hits[2].section.as_deref(), Some("Alpha target › Sub"));
    }

    #[test]
    fn search_row_location_and_step_list_cover_name_and_hits() {
        let mut r = NoteResult {
            path: "/kb/Alpha.md".into(),
            name: "Alpha.md".into(),
            title: Some("Alpha".into()),
            name_hit: false,
            count: 5,
            hits: vec![
                hit(5, false, "Part 1", "target one"),
                hit(9, false, "Part 1", "target two"),
                hit(14, false, "Part 2", "target three"),
                hit(20, false, "Part 2", "target four"),
                hit(25, false, "Part 2", "target five"),
            ],
        };
        r.hits[0].column = 8;
        let terms = vec!["target".to_string()];
        let nv = note_view(&r, r.title.as_deref(), None, &terms, false);
        let row_list = rows(std::slice::from_ref(&nv));
        let peekable = peekable_search_rows(&row_list);
        assert_eq!(peekable, vec![0, 1, 2, 3]);
        let shown = Shown {
            query: "target".to_string(),
            terms: terms.clone(),
            titles: vec![r.title.clone()],
            folders: vec![None],
            found: Results { terms: terms.clone(), total: 5, results: vec![r] },
            notes: vec![nv],
            rows: row_list,
            info: Vec::new(),
            no_roots_notice: false,
            outside_root: None,
            #[cfg(feature = "shot")]
            outside_from: 1,
        };
        assert_eq!(
            search_row_location(&shown, 0).map(|(_, loc, _)| loc),
            Some(PeekLocation::LineCol {
                line: 5,
                col: 8,
                terms: terms.clone(),
                link_text: None,
                fallback_heading: Some("Part 1".to_string()),
            })
        );
        assert_eq!(
            search_row_location(&shown, 3).map(|(_, loc, _)| loc),
            Some(PeekLocation::LineCol {
                line: 14,
                col: 1,
                terms,
                link_text: None,
                fallback_heading: Some("Part 2".to_string()),
            })
        );
        assert!(search_row_location(&shown, 4).is_none());
    }

    #[test]
    fn pin_library_search_matching_order_unicode_and_mixed_case() {
        let mut store = Store::default();
        for (path, body) in [
            ("/kb/alpha.md", "# Äpfel Guide\n\nÄpfel and proof in body.\n"),
            ("/kb/beta.md", "# Other\n\näpfel mentioned once, plus 梯度下降 and PrOoF.\n"),
            ("/kb/梯度概览.md", "# 梯度概览\n\n收敛与梯度下降推导。\n"),
        ] {
            let n = marklore_index::store::Note::searchable(path, 0.0, body.to_string());
            store.notes.insert(n.key.clone(), Arc::new(n));
        }
        let lock = RwLock::new(store);

        let aepfel = search_store_unlocked(&lock, "ÄPFEL", MAX_NOTES, MAX_HITS, locale_compare);
        assert_eq!(
            aepfel.results.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            vec!["/kb/alpha.md", "/kb/beta.md"]
        );

        let proof = search_store_unlocked(&lock, "PrOoF", MAX_NOTES, MAX_HITS, locale_compare);
        assert_eq!(
            proof.results.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            vec!["/kb/alpha.md", "/kb/beta.md"]
        );

        let cjk = search_store_unlocked(&lock, "梯度", MAX_NOTES, MAX_HITS, locale_compare);
        assert_eq!(
            cjk.results.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            vec!["/kb/梯度概览.md", "/kb/beta.md"]
        );
        let views: Vec<NoteView> = cjk
            .results
            .iter()
            .map(|r| note_view(r, r.title.as_deref(), None, &cjk.terms, false))
            .collect();
        assert_eq!(
            rows(&views),
            vec![
                Row { note: 0, kind: RowKind::Name },
                Row { note: 0, kind: RowKind::Hit(0) },
                Row { note: 1, kind: RowKind::Name },
                Row { note: 1, kind: RowKind::Hit(0) },
            ]
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_library_search_ime_debounce_clear_escape_and_list_handoff() {
        use gpui::{EntityInputHandler as _, Modifiers, px, size};

        let dir = std::env::temp_dir().join(format!(
            "marklore-libsearch-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p_alpha = dir.join("Alpha.md");
        let p_beta = dir.join("Beta.md");
        let p_cjk = dir.join("梯度概览.md");
        std::fs::write(&p_alpha, "# Äpfel Guide\n\nFirst proof line.\n").unwrap();
        std::fs::write(&p_beta, "# Beta\n\nSecond PrOoF and 梯度下降 line.\n").unwrap();
        std::fs::write(&p_cjk, "# 梯度概览\n\n一阶梯度方法。\n\n二阶梯度收敛。\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            super::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = dir.join("settings.cfg");
        let open_dir = dir.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                Some(open_dir),
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();

        // Populate search store deterministically and open Alpha.md so restore_focus has an editor target.
        let ed_focus = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![p_alpha.clone()], w, cx);
                let canon = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                if let Some(ls) = s.search.as_mut() {
                    ls.roots = vec![canon.clone()];
                    let mut store = Store::default();
                    for p in [&p_alpha, &p_beta, &p_cjk] {
                        let cp = p.canonicalize().unwrap_or_else(|_| p.clone());
                        let body = std::fs::read_to_string(&cp).unwrap();
                        let n = marklore_index::store::Note::searchable(
                            &cp.to_string_lossy(),
                            0.0,
                            body,
                        );
                        store.notes.insert(n.key.clone(), Arc::new(n));
                    }
                    ls.store = Arc::new(RwLock::new(store));
                }
                let fh = s.editor().unwrap().read(cx).focus.clone();
                w.focus(&fh, cx);
                s.focus_library_search(w, cx);
                fh
            })
        });
        let _ = ed_focus;
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
        });

        // 1. IME composition: marked preedit starts no debounce and runs no search; Escape cancels only preedit.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).search.as_ref().unwrap().input.clone();
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "tidu", None, w, cx));
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 20));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.input.read(cx).committed_text(), "");
            assert!(s.query.is_empty());
            assert!(s.shown.is_none());
            assert!(s.input.read(cx).is_focused(w));
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.input.read(cx).text, "");
            assert!(s.input.read(cx).marked.is_none());
            assert!(s.input.read(cx).is_focused(w));
        });

        // 2. Debounce timing (TYPE_PAUSE_MS = 60 ms): resets when edited before 60 ms, runs once elapsed.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).search.as_ref().unwrap().input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "PrOoF", w, cx));
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(30));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.query, "PrOoF");
            assert!(s._type_pause.is_some());
            assert!(s.shown.is_none());
        });

        // Replace query at t=30ms -> new 60ms window; at +40ms (70ms total) still pending.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).search.as_ref().unwrap().input.clone();
            inp.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.replace_text_in_range(None, "梯度", w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(40));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.query, "梯度");
            assert!(s._type_pause.is_some());
            assert!(s.shown.is_none());
        });

        vcx.executor().advance_clock(Duration::from_millis(25));
        vcx.run_until_parked();
        let row_count = vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s._type_pause.is_none());
            let shown = s.shown.as_ref().expect("debounced search results shown");
            assert_eq!(shown.notes.len(), 2);
            shown.rows.len()
        });
        assert!(row_count >= 4);

        // 3. Down enters results at row 0, steps and clamps at bottom; Up from 0 returns focus to input.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(!fs.input && fs.list);
            assert_eq!(shell.read(cx).search.as_ref().unwrap().selected, Some(0));
        });
        for expected in 1..row_count {
            vcx.simulate_keystrokes("down");
            vcx.run_until_parked();
            assert_eq!(
                vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected),
                Some(expected)
            );
        }
        // Clamps at last row.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected),
            Some(row_count - 1)
        );
        // Escape in result list returns focus to input while keeping query & results.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.selected, None);
            assert!(s.shown.is_some());
        });
        // Down -> 0, Down -> 1, Up -> 0, Up -> None (back to input).
        vcx.simulate_keystrokes("down down up");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(0));
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            assert_eq!(shell.read(cx).search.as_ref().unwrap().selected, None);
        });

        // Enter opens result 0 (梯度概览.md), then refocus library search.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert_eq!(
                shell.read(cx).active_path().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
                Some("梯度概览.md")
            );
            shell.update(cx, |s, cx| {
                let fh = s.search.as_ref().unwrap().input.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
            });
        });
        vcx.run_until_parked();

        // 4. Clear button (4 px gap + 24x24 compact box right of input) clears query & results and keeps input focused.
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let (inp_with_clear, clear_pt) = vcx.update(|_, cx| {
            let b = shell
                .read(cx)
                .search
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .bounds_for_script()
                .expect("library search input painted");
            (b, gpui::point(b.right() + px(16.0), b.center().y))
        });
        vcx.simulate_click(clear_pt, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.input.read(cx).text.is_empty());
            assert!(s.query.is_empty());
            assert!(s.shown.is_none());
            assert!(s.input.read(cx).is_focused(w));
        });
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let inp_without_clear = vcx.update(|_, cx| {
            shell
                .read(cx)
                .search
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .bounds_for_script()
                .unwrap()
        });
        assert!(inp_without_clear.size.width > inp_with_clear.size.width);

        // 5. Escape in input: non-empty clears query first; empty restores focus to editor.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let inp = s.search.as_ref().unwrap().input.clone();
                let fh = inp.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "PrOoF", w, cx));
            });
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 10));
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().shown.is_some()));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.input.read(cx).text.is_empty());
            assert!(s.shown.is_none());
            assert!(s.input.read(cx).is_focused(w));
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(!fs.input && !fs.list);
            assert!(shell.read(cx).editor().unwrap().read(cx).focus.is_focused(w));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Enter` opens a result of the query in the box only: before its results
    /// are there it waits for them, and typing, `Esc` or leaving gives it up.
    #[cfg(feature = "shot")]
    #[test]
    fn enter_waits_for_the_results_of_the_query_in_the_box() {
        use gpui::{EntityInputHandler as _, VisualTestContext, px, size};

        let dir = std::env::temp_dir().join(format!(
            "marklore-libsearch-enter-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let [p_alpha, p_beta, p_home] = [("Alpha.md", "alpha"), ("Beta.md", "beta"), ("Home.md", "home")].map(|(name, word)| {
            let p = dir.join(name);
            std::fs::write(&p, format!("# Note\n\nthe {word} line\n")).unwrap();
            p
        });

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            super::bind_keys(cx);
        });
        let settings_path = dir.join("settings.cfg");
        let open_dir = dir.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                Some(open_dir),
                Default::default(),
                crate::editor::state_tests::test_style(),
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.update(cx, |s, _| {
                let ls = s.search.as_mut().unwrap();
                ls.roots = vec![dir.canonicalize().unwrap_or_else(|_| dir.clone())];
                let mut store = Store::default();
                for p in [&p_alpha, &p_beta, &p_home] {
                    let cp = p.canonicalize().unwrap_or_else(|_| p.clone());
                    let body = std::fs::read_to_string(&cp).unwrap();
                    let n = marklore_index::store::Note::searchable(&cp.to_string_lossy(), 0.0, body);
                    store.notes.insert(n.key.clone(), Arc::new(n));
                }
                ls.store = Arc::new(RwLock::new(store));
            })
        });

        let home = |vcx: &mut VisualTestContext| {
            vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_paths(vec![p_home.clone()], w, cx)));
            vcx.run_until_parked();
        };
        let type_query = |vcx: &mut VisualTestContext, text: &str| {
            vcx.update(|w, cx| {
                let input = shell.read(cx).search.as_ref().unwrap().input.clone();
                let focus = input.read(cx).focus_handle(cx);
                w.focus(&focus, cx);
                input.update(cx, |f, cx| {
                    f.select_all_text(cx);
                    f.replace_text_in_range(None, text, w, cx);
                });
            });
            vcx.run_until_parked();
        };
        let results_in = |vcx: &mut VisualTestContext| {
            vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 20));
            vcx.run_until_parked();
        };
        let open_note = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                shell.read(cx).active_path().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned())
            })
        };

        // The first query: nothing is listed yet.
        home(vcx);
        type_query(vcx, "alpha");
        vcx.simulate_keystrokes("enter");
        assert_eq!(open_note(vcx).as_deref(), Some("Home.md"));
        results_in(vcx);
        assert_eq!(open_note(vcx).as_deref(), Some("Alpha.md"));

        // The next one: the last query's results are still listed.
        home(vcx);
        type_query(vcx, "beta");
        vcx.update(|_, cx| assert_eq!(shell.read(cx).search.as_ref().unwrap().shown.as_ref().unwrap().query, "alpha"));
        vcx.simulate_keystrokes("enter");
        assert_eq!(open_note(vcx).as_deref(), Some("Home.md"), "a result of another query");
        results_in(vcx);
        assert_eq!(open_note(vcx).as_deref(), Some("Beta.md"));

        // `Enter` in the list of the last query waits as well.
        home(vcx);
        type_query(vcx, "alpha");
        vcx.simulate_keystrokes("down");
        vcx.simulate_keystrokes("enter");
        assert_eq!(open_note(vcx).as_deref(), Some("Home.md"), "a result of another query");
        results_in(vcx);
        assert_eq!(open_note(vcx).as_deref(), Some("Alpha.md"));

        // Typing again, `Esc`, or leaving the search gives it up.
        for give_up in ["type", "escape", "leave"] {
            home(vcx);
            type_query(vcx, "beta");
            vcx.simulate_keystrokes("enter");
            match give_up {
                "type" => type_query(vcx, "alpha"),
                "escape" => vcx.simulate_keystrokes("escape"),
                _ => vcx.update(|w, cx| {
                    let focus = shell.read(cx).editor().unwrap().read(cx).focus.clone();
                    w.focus(&focus, cx);
                }),
            }
            results_in(vcx);
            assert_eq!(open_note(vcx).as_deref(), Some("Home.md"), "{give_up}");
            type_query(vcx, "alpha");
            results_in(vcx);
            assert_eq!(open_note(vcx).as_deref(), Some("Home.md"), "{give_up}: the next query");
        }

        // No result: nothing opens, now or with the next query.
        type_query(vcx, "zzzz");
        vcx.simulate_keystrokes("enter");
        results_in(vcx);
        type_query(vcx, "beta");
        results_in(vcx);
        assert_eq!(open_note(vcx).as_deref(), Some("Home.md"));

        // `Enter` follows the setting; `Ctrl+Enter` and the middle button open a new tab.
        let opens_in_current_tab = |on: bool| {
            let mut settings = crate::settings::current();
            settings.open_in_current_tab = on;
            crate::settings::set(settings);
        };
        let tabs = |vcx: &mut VisualTestContext| {
            vcx.update(|_, cx| {
                let name = |tab: &crate::tabs::Tab| tab.path.file_stem().unwrap().to_string_lossy().into_owned();
                shell.read(cx).tabs.iter().map(name).collect::<Vec<_>>().join(" ")
            })
        };
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                for ix in (0..s.tabs.len()).rev() {
                    if !s.tabs[ix].path.ends_with("Home.md") {
                        s.close(ix, w, cx);
                    }
                }
            })
        });
        vcx.run_until_parked();
        opens_in_current_tab(true);
        type_query(vcx, "alpha");
        results_in(vcx);
        vcx.simulate_keystrokes("ctrl-enter");
        vcx.run_until_parked();
        assert_eq!(tabs(vcx), "Home Alpha");
        type_query(vcx, "beta");
        vcx.simulate_keystrokes("enter");
        results_in(vcx);
        assert_eq!(tabs(vcx), "Home Beta");
        type_query(vcx, "alpha");
        results_in(vcx);
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let row = vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().row_bounds.borrow()[&0].center());
        vcx.simulate_mouse_move(row, None, gpui::Modifiers::default());
        vcx.simulate_mouse_down(row, MouseButton::Middle, gpui::Modifiers::default());
        vcx.simulate_mouse_up(row, MouseButton::Middle, gpui::Modifiers::default());
        vcx.run_until_parked();
        opens_in_current_tab(false);
        assert_eq!(tabs(vcx), "Home Beta Alpha");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_shown_rebuild_expand_collapse_and_field_stepping() {
        let mk_note = |path: &str, name: &str, title: &str, n_hits: u32| NoteResult {
            path: path.into(),
            name: name.into(),
            title: Some(title.into()),
            name_hit: false,
            count: n_hits,
            hits: (0..n_hits)
                .map(|i| hit(3 + i * 2, i == 1, if i == 1 { "" } else if i == 2 { "target line" } else { "Sec" }, "target line"))
                .collect(),
        };
        let r0 = mk_note("/kb/A.md", "A.md", "A", 5);
        let r1 = mk_note("/kb/B.md", "B.md", "B", 4);
        let r2 = mk_note("/kb/C.md", "C.md", "C", 2);
        let terms = vec!["target".to_string()];
        let mut expanded = HashSet::new();
        let mut shown = Shown {
            query: "target".into(),
            terms: terms.clone(),
            titles: vec![Some("A".into()), Some("B".into()), Some("C".into())],
            folders: vec![None, None, None],
            found: Results { terms, total: 11, results: vec![r0, r1, r2] },
            notes: Vec::new(),
            rows: Vec::new(),
            info: Vec::new(),
            no_roots_notice: false,
            outside_root: None,
            #[cfg(feature = "shot")]
            outside_from: 3,
        };
        rebuild_shown_rows(&mut shown, &expanded);
        assert_eq!(
            shown.rows,
            vec![
                Row { note: 0, kind: RowKind::Name },
                Row { note: 0, kind: RowKind::Hit(0) },
                Row { note: 0, kind: RowKind::Hit(1) },
                Row { note: 0, kind: RowKind::Hit(2) },
                Row { note: 0, kind: RowKind::More },
                Row { note: 1, kind: RowKind::Name },
                Row { note: 1, kind: RowKind::Hit(0) },
                Row { note: 1, kind: RowKind::Hit(1) },
                Row { note: 1, kind: RowKind::Hit(2) },
                Row { note: 1, kind: RowKind::More },
                Row { note: 2, kind: RowKind::Name },
                Row { note: 2, kind: RowKind::Hit(0) },
                Row { note: 2, kind: RowKind::Hit(1) },
            ]
        );
        assert!(shown.notes[0].hits[1].heading && !shown.notes[0].hits[1].under_heading);
        assert!(shown.notes[0].hits[2].under_heading);

        // Stepping policy across all 13 rows (including `+N 更多`): enters 0, clamps at 12, exits to None at 0.
        assert_eq!(search_field::step_results_or_field(None, true, shown.rows.len()), Some(0));
        assert_eq!(search_field::step_results_or_field(Some(3), true, shown.rows.len()), Some(4));
        assert_eq!(search_field::step_results_or_field(Some(12), true, shown.rows.len()), Some(12));
        assert_eq!(search_field::step_results_or_field(Some(0), false, shown.rows.len()), None);

        // Expand Note 0 (`+2 更多` disappears on Note 0; Note 1 keeps `+1 更多`).
        let k0 = marklore_index::paths::path_key("/kb/A.md");
        expanded.insert(k0.clone());
        rebuild_shown_rows(&mut shown, &expanded);
        assert!(shown.notes[0].expanded && shown.notes[0].more == 0 && shown.notes[0].hits.len() == 5);
        assert!(!shown.notes[1].expanded && shown.notes[1].more == 1);
        assert_eq!(shown.rows.len(), 14);
        assert_eq!(shown.rows[5], Row { note: 0, kind: RowKind::Hit(4) });
        assert_eq!(shown.rows[6], Row { note: 1, kind: RowKind::Name });

        // Collapse Note 0 back to 3 hits + `+2 更多`.
        expanded.remove(&k0);
        rebuild_shown_rows(&mut shown, &expanded);
        assert!(!shown.notes[0].expanded && shown.notes[0].more == 2);
        assert_eq!(shown.rows.len(), 13);
        assert_eq!(shown.rows[4], Row { note: 0, kind: RowKind::More });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_library_search_results_indent_expand_collapse_reveal_escape_and_rebuild() {
        use gpui::{EntityInputHandler as _, px, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-libsearch-results-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();

        let p_alpha = dir.0.join("01_Alpha.md");
        let p_beta = dir.0.join("02_Beta.md");
        let p_gamma = dir.0.join("03_Gamma.md");
        std::fs::write(
            &p_alpha,
            "# target alpha\n\ntarget alpha intro\n\n## target alpha head\n\ntarget alpha nested one\n\ntarget alpha nested two\n\n## Other Section\n\ntarget alpha sec five\n\ntarget alpha sec six\n",
        )
        .unwrap();
        std::fs::write(
            &p_beta,
            "# Beta Guide\n\ntarget beta one\n\ntarget beta two\n\ntarget beta three\n\ntarget beta four\n\ntarget beta five\n",
        )
        .unwrap();
        std::fs::write(
            &p_gamma,
            "# Gamma Guide\n\ntarget gamma one\n\ntarget gamma two\n",
        )
        .unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
            super::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = dir.0.join("settings.cfg");
        let open_dir = dir.0.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            crate::shell::Shell::new(
                Some(open_dir),
                Default::default(),
                style,
                "test-libsearch-results-pin",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(280.0)));
        vcx.run_until_parked();

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_paths(vec![p_gamma.clone()], w, cx);
                let canon = dir.0.canonicalize().unwrap_or_else(|_| dir.0.clone());
                if let Some(ls) = s.search.as_mut() {
                    ls.roots = vec![canon];
                    let mut store = Store::default();
                    for p in [&p_alpha, &p_beta, &p_gamma] {
                        let cp = p.canonicalize().unwrap_or_else(|_| p.clone());
                        let body = std::fs::read_to_string(&cp).unwrap();
                        let n = marklore_index::store::Note::searchable(
                            &cp.to_string_lossy(),
                            0.0,
                            body,
                        );
                        store.notes.insert(n.key.clone(), Arc::new(n));
                    }
                    ls.store = Arc::new(RwLock::new(store));
                }
                let fh = s.editor().unwrap().read(cx).focus.clone();
                w.focus(&fh, cx);
                s.focus_library_search(w, cx);
                let inp = s.search.as_ref().unwrap().input.clone();
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "target", w, cx));
            });
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 20));
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // 1. Row order and rendered indentation for notes, regular/heading/nested hits, and `+N 更多`.
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let s = shell.read(cx).search.as_ref().unwrap();
            let shown = s.shown.as_ref().expect("results shown");
            let expected_collapsed = vec![
                Row { note: 0, kind: RowKind::Name },
                Row { note: 0, kind: RowKind::Hit(0) },
                Row { note: 0, kind: RowKind::Hit(1) },
                Row { note: 0, kind: RowKind::Hit(2) },
                Row { note: 0, kind: RowKind::More },
                Row { note: 1, kind: RowKind::Name },
                Row { note: 1, kind: RowKind::Hit(0) },
                Row { note: 1, kind: RowKind::Hit(1) },
                Row { note: 1, kind: RowKind::Hit(2) },
                Row { note: 1, kind: RowKind::More },
                Row { note: 2, kind: RowKind::Name },
                Row { note: 2, kind: RowKind::Hit(0) },
                Row { note: 2, kind: RowKind::Hit(1) },
            ];
            assert_eq!(shown.rows, expected_collapsed);
            assert_eq!((shown.notes[0].more, shown.notes[1].more, shown.notes[2].more), (3, 2, 0));

            let rendered_script = script_results(s);
            assert!(rendered_script.contains("2   L3 [target] alpha intro"));
            assert!(rendered_script.contains("3   L5 # [target] alpha head"));
            assert!(rendered_script.contains("4     L7 [target] alpha nested one"));
            assert!(rendered_script.contains("5   +3 更多"));
            assert!(rendered_script.contains("10   +2 更多"));

            let lb = s.list_bounds.get().expect("list_bounds painted");
            let rb = s.row_bounds.borrow();
            let sf = w.scale_factor();
            let mark_bg = crate::theme::palette().search_mark;
            let mark_quads: Vec<(f32, f32)> = w
                .painted_quads()
                .into_iter()
                .filter_map(|q| {
                    let (qx, qy) = (q.bounds.origin.x.as_f32() / sf, q.bounds.origin.y.as_f32() / sf);
                    (q.background.as_solid() == Some(mark_bg)
                        && qx >= f32::from(lb.left())
                        && qx < f32::from(lb.right())
                        && qy >= f32::from(lb.top()) - 1.0
                        && qy <= f32::from(lb.bottom()) + 1.0)
                        .then_some((qx, qy))
                })
                .collect();
            let row_mark_indent = |row_ix: usize| -> f32 {
                let b = rb.get(&row_ix).expect("row bounds recorded");
                mark_quads
                    .iter()
                    .filter(|&&(_, qy)| qy >= f32::from(b.top()) - 0.5 && qy <= f32::from(b.bottom()) + 0.5)
                    .map(|&(qx, _)| qx - f32::from(lb.left()))
                    .fold(f32::INFINITY, f32::min)
            };

            let name_indent = css::NAME_PAD_X - css::RING;
            let hit_indent = css::HIT_PAD_LEFT - css::RING;
            let nested_indent = css::HIT_PAD_LEFT + css::HIT_NEST_INDENT - css::RING;
            assert!((row_mark_indent(0) - name_indent).abs() < 0.75, "note name indent");
            assert!((row_mark_indent(1) - hit_indent).abs() < 0.75, "regular hit indent");
            assert!((row_mark_indent(2) - hit_indent).abs() < 0.75, "heading hit indent");
            assert!((row_mark_indent(3) - nested_indent).abs() < 0.75, "under-heading hit indent");

            let more_b = s.scroll.bounds_for_item(4).expect("more row bounds in scroll handle");
            assert!((f32::from(more_b.left() - lb.left())).abs() < 0.75);
            assert!((f32::from(more_b.top() - rb[&3].bottom())).abs() < 0.75);
            assert!((f32::from(rb[&5].top() - more_b.bottom()) - css::NOTE_GAP).abs() < 0.75);

            // Off-screen at start in 280px window.
            assert_eq!(s.scroll_offset_y(), Some(0.0));
            assert!(rb[&12].bottom() > lb.bottom(), "last row starts off screen");
        });

        // A background refresh preserves the query but replaces the note at row zero.
        let first = vcx.update(|_, cx| shell.read(cx).search_row_bounds(1).unwrap().center());
        vcx.simulate_mouse_move(first, None, gpui::Modifiers { control: true, ..Default::default() });
        let refresh = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.update(cx, |s, cx| {
                let search = s.search.as_ref().unwrap();
                let mut found = search.shown.as_ref().unwrap().found.clone();
                found.results.swap(0, 1);
                s.show_library_results(search.epoch, search.query.clone(), Some(found), None, Vec::new(), 0.0, true, cx);
            }));
        };
        assert!(vcx.update(|_, cx| shell.read(cx).sidebar_waiting()));
        refresh(vcx);
        assert!(!vcx.update(|_, cx| shell.read(cx).sidebar_waiting()));
        vcx.executor().advance_clock(crate::shell_style::motion::LINK_PREVIEW_CTRL * 2);
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_search_active()));
        vcx.simulate_modifiers_change(gpui::Modifiers::default());
        refresh(vcx);
        vcx.run_until_parked();

        // A wheel that moves the results closes the preview of the row that was under the
        // pointer; one that goes sideways moves nothing and leaves it open.
        crate::smooth_scroll::forget_glides_for_test();
        let preview_open = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_search_active())
        };
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.peek_library_result(1, false, true, w, cx)));
        vcx.run_until_parked();
        assert!(preview_open(vcx), "setup: a result's preview is open");
        let wheel = |vcx: &mut gpui::VisualTestContext, delta: gpui::Point<f32>| {
            vcx.update(|w, cx| {
                w.dispatch_event(
                    gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                        position: first,
                        delta: gpui::ScrollDelta::Lines(delta),
                        ..Default::default()
                    }),
                    cx,
                );
            });
            vcx.run_until_parked();
            vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().scroll_offset_y())
        };
        assert_eq!(wheel(vcx, gpui::point(-3.0, -1.0)), Some(0.0), "sideways moves no results");
        assert!(preview_open(vcx), "sideways leaves the preview open");
        assert!(wheel(vcx, gpui::point(0.0, -1.0)).is_some_and(|y| y > 0.0), "the results scroll");
        assert!(!preview_open(vcx), "the preview closes with its row gone");
        assert_eq!(wheel(vcx, gpui::point(0.0, 9.0)), Some(0.0), "back at the top");

        // 2. Keyboard stepping at both ends (Up in input no-op, Down enters 0, clamps at end, Home/End unhandled,
        //    Up from 0 returns focus to input) and off-screen reveal into view.
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            assert_eq!(shell.read(cx).search.as_ref().unwrap().selected, None);
        });

        for expected in 0..13usize {
            vcx.simulate_keystrokes("down");
            vcx.run_until_parked();
            assert_eq!(
                vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected),
                Some(expected)
            );
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.list && !fs.input);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.scroll_offset_y().unwrap() > 0.0, "scrolled down to reveal last row");
            let lb = s.list_bounds.get().unwrap();
            let last_b = s.row_bounds.borrow()[&12];
            assert!(last_b.top() >= lb.top() - px(1.0) && last_b.bottom() <= lb.bottom() + px(1.0));
        });

        // Clamp at bottom end; Home and End are unhandled in LIST_CTX today.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(12));
        vcx.simulate_keystrokes("home");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(12));
        vcx.simulate_keystrokes("end");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(12));

        // Step Up back to row 0 (revealing top into view), then one more Up exits list to input.
        for _ in 0..12 {
            vcx.simulate_keystrokes("up");
        }
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.selected, Some(0));
            assert_eq!(s.scroll_offset_y(), Some(0.0));
            let lb = s.list_bounds.get().unwrap();
            let first_b = s.row_bounds.borrow()[&0];
            assert!(first_b.top() >= lb.top() - px(1.0) && first_b.bottom() <= lb.bottom() + px(1.0));
        });
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            assert_eq!(shell.read(cx).search.as_ref().unwrap().selected, None);
        });

        // 3. Expanding `+N 更多`, collapsing a note under selection (name activation vs Esc), and opening.
        // Step Down to row 4 (`+3 更多` of Note A) and press Enter -> Note A expands to 6 hits (15 rows total),
        // Note B stays collapsed, and selection stays at row 4 (now Note A's Hit(3)).
        for _ in 0..5 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(4));
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.list && !fs.input);
            let s = shell.read(cx).search.as_ref().unwrap();
            let shown = s.shown.as_ref().unwrap();
            assert!(shown.notes[0].expanded && shown.notes[0].more == 0 && shown.notes[0].hits.len() == 6);
            assert!(!shown.notes[1].expanded && shown.notes[1].more == 2);
            assert_eq!(shown.rows.len(), 15);
            assert_eq!(shown.rows[4], Row { note: 0, kind: RowKind::Hit(3) });
            assert_eq!(shown.rows[6], Row { note: 0, kind: RowKind::Hit(5) });
            assert_eq!(shown.rows[7], Row { note: 1, kind: RowKind::Name });
            assert_eq!(s.selected, Some(4));
        });

        // Expand Note B too (now at row 11: `+2 更多` of Note B) -> 16 rows total.
        for _ in 0..7 {
            vcx.simulate_keystrokes("down");
        }
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| {
                let s = shell.read(cx).search.as_ref().unwrap();
                (s.selected, s.shown.as_ref().unwrap().rows[11])
            }),
            (Some(11), Row { note: 1, kind: RowKind::More })
        );
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        // Move selection to Note B's Hit(4) (row 12), then collapse Note B via its Name row (row 7):
        // selection moves to Note B's Name row (Some(7)), Note A stays expanded, active tab remains Gamma.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).search.as_ref().unwrap().selected), Some(12));
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_library_result(7, OpenDisposition::Default, w, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let sh = shell.read(cx);
            assert_eq!(
                sh.active_path().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
                Some("03_Gamma.md"),
                "collapsing an expanded note name row does not open the note"
            );
            let s = sh.search.as_ref().unwrap();
            let shown = s.shown.as_ref().unwrap();
            assert!(shown.notes[0].expanded);
            assert!(!shown.notes[1].expanded && shown.notes[1].more == 2);
            assert_eq!(shown.rows.len(), 15);
            assert_eq!(s.selected, Some(7));
        });

        // With Note A still expanded (15 rows), move selection past collapsed length (row 14 >= 13) and press Esc:
        // Esc collapses Note A (back to 13 rows) and filters out-of-range selection to None while keeping list focus.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.select_library_result(Some(14), w, cx)));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.list && !fs.input);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.expanded.is_empty());
            assert_eq!(s.shown.as_ref().unwrap().rows.len(), 13);
            assert_eq!(s.selected, None);
        });

        // 4. Esc collapse-then-close order (from list with in-range selection, and from input with expanded note).
        // Expand Note A again (row 4), keep selection in-range (row 5 < 13), then step through all 4 Esc presses.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_library_result(4, OpenDisposition::Default, w, cx);
                s.select_library_result(Some(5), w, cx);
            });
        });
        vcx.run_until_parked();
        // 1st Esc (in list): collapses expanded notes, keeps selection Some(5) and list focus.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.list && !fs.input);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.expanded.is_empty());
            assert_eq!(s.shown.as_ref().unwrap().rows.len(), 13);
            assert_eq!(s.selected, Some(5));
        });
        // 2nd Esc (in list, nothing expanded): clears selection and moves focus to input, keeping query & results.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.selected, None);
            assert!(s.shown.is_some());
        });

        // Also pin Esc in INPUT_CTX while a note is expanded: 1st Esc collapses, 2nd Esc clears/closes, 3rd Esc restores editor.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_library_result(4, OpenDisposition::Default, w, cx);
                s.select_library_result(None, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            assert!(!shell.read(cx).search.as_ref().unwrap().expanded.is_empty());
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.expanded.is_empty());
            assert!(s.shown.is_some());
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(fs.input && !fs.list);
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.query.is_empty());
            assert!(s.shown.is_none());
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let fs = focus_state(shell.read(cx), w, cx);
            assert!(!fs.input && !fs.list);
            assert!(shell.read(cx).editor().unwrap().read(cx).focus.is_focused(w));
        });

        // 5. Results rebuilt: same-query refresh (`keep = true`) preserves expansion & selection;
        //    new query (`keep = false`) resets expansion, selection, and scroll offset.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.focus_library_search(w, cx);
                let inp = s.search.as_ref().unwrap().input.clone();
                inp.update(cx, |f, cx| f.replace_text_in_range(None, "target", w, cx));
            });
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 20));
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.open_library_result(4, OpenDisposition::Default, w, cx);
                s.select_library_result(Some(14), w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Same-query refresh keeps Note A expanded and keeps selection.
        vcx.update(|_, cx| shell.update(cx, |s, cx| s.library_search_refresh(cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            let shown = s.shown.as_ref().unwrap();
            assert!(shown.notes[0].expanded);
            assert_eq!(shown.rows.len(), 15);
            assert_eq!(s.selected, Some(14));
            assert!(s.scroll_offset_y().unwrap() > 0.0);
        });

        // Typing a new query ("alpha", which still matches all 6 lines of 01_Alpha.md) resets expansion, selection, and scroll.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                let inp = s.search.as_ref().unwrap().input.clone();
                let fh = inp.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
                inp.update(cx, |f, cx| {
                    f.select_all_text(cx);
                    f.replace_text_in_range(None, "alpha", w, cx);
                });
            });
        });
        vcx.run_until_parked();
        vcx.executor().advance_clock(Duration::from_millis(css::TYPE_PAUSE_MS + 20));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert!(s.expanded.is_empty());
            assert_eq!(s.selected, None);
            assert_eq!(s.scroll_offset_y(), Some(0.0));
            let shown = s.shown.as_ref().unwrap();
            assert!(!shown.notes[0].expanded);
            assert_eq!(shown.notes[0].more, 3);
            assert_eq!(shown.rows.last().map(|r| r.kind), Some(RowKind::More));
        });

        // Activating collapsed Note A's Name row (row 0) opens 01_Alpha.md at its first listed hit.
        vcx.update(|w, cx| shell.update(cx, |s, cx| s.open_library_result(0, OpenDisposition::Default, w, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let sh = shell.read(cx);
            assert_eq!(
                sh.active_path().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
                Some("01_Alpha.md")
            );
            let ed = sh.editor().unwrap().read(cx);
            assert_eq!(ed.find_input.read(cx).text, "alpha");
        });

        // A new query starts at the top also when the notes change before its results are in.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.select_library_result(Some(4), w, cx);
                s.search.as_ref().unwrap().scroll.set_offset(gpui::point(px(0.0), px(-24.0)));
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.update(cx, |sh, cx| {
                let s = sh.search.as_mut().unwrap();
                assert!(s.scroll_offset_y().unwrap() > 0.0);
                s.query = "target".into();
                s.epoch += 1;
                let epoch = s.epoch;
                sh.run_library_search(epoch, false, cx);
                sh.library_search_refresh(cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx).search.as_ref().unwrap();
            assert_eq!(s.shown.as_ref().unwrap().query, "target");
            assert_eq!(s.selected, None);
            assert_eq!(s.scroll_offset_y(), Some(0.0));
        });
    }
}
