//! Connect the generated reader document to the patch's plain-text source.

use std::ops::Range;
use std::path::Path;

use gpui::prelude::*;
use gpui::{App, Context, Window};
use marklore_core::edit::{Step, TextPath};
use marklore_core::{Document, diffview, library};

use crate::editor::Editor;
use crate::modes::{Mode, ModeState};

pub const UNSUPPORTED_FILE: &str = "仅支持 Markdown 或文本文件"; // i18n-key

pub fn is_diff(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| diffview::is_diff_name(&name.to_string_lossy()))
}

pub fn check_open(path: &Path) -> Result<(), String> {
    if is_diff(path) && !crate::settings::current().other_formats {
        return Err(marklore_core::i18n::t(UNSUPPORTED_FILE).into());
    }
    Ok(())
}

pub fn read_library_file(root: &Path, path: &Path) -> Result<String, String> {
    check_open(path)?;
    let read = || {
        if !is_diff(path) {
            return library::read_note(root, path);
        }
        let relative = library::relative_to_root(root, path).map_err(std::io::Error::other)?;
        library::read_text_capped(&library::resolve(root, &relative)?)
    };
    read().map_err(|e| format!("{}: {e}", marklore_core::paths::display_path(path)))
}

pub fn read_standalone_file(path: &Path) -> Result<String, String> {
    library::read_text_capped(path)
        .map_err(|e| format!("{}: {e}", marklore_core::paths::display_path(path)))
}

pub struct Offsets(Vec<usize>);

pub fn opening_checked(ok: bool, text: &str, diff: bool) -> ModeState {
    if diff {
        let mut m = ModeState::default();
        m.mode = Mode::Read;
        m.rich_ok = false;
        m.verbatim = Some(text.to_string());
        m
    } else {
        ModeState::opening_checked(ok, text)
    }
}

pub fn reader(text: &str, diff: bool) -> (Document, Option<Offsets>) {
    let (doc, offsets, _) = reader_checked(text, diff);
    (doc, offsets)
}

pub fn reader_checked(text: &str, diff: bool) -> (Document, Option<Offsets>, bool) {
    if !diff {
        let (doc, ok) = Document::open_checked(text);
        return (doc, None, ok);
    }
    let patch = diffview::document(text);
    let doc = Document::open(&patch.markdown);
    let slots = crate::modes::slot_offsets(&doc, patch.markdown.len());
    let offsets = doc
        .blocks
        .iter()
        .map(|entry| {
            entry
                .origin
                .and_then(|slot| slots.get(slot))
                .map_or(0, |&at| patch.source_offset(at))
        })
        .collect();
    (doc, Some(Offsets(offsets)), false)
}

fn col_unindent(line: &str) -> Option<&str> {
    let spaces = line.len() - line.trim_start_matches(' ').len();
    (spaces < 4).then(|| &line[spaces..])
}

fn col_is_columns_open(line: &str) -> bool {
    col_unindent(line)
        .and_then(|l| l.strip_prefix("<div class=\"columns\">"))
        .is_some_and(|rest| rest.trim().is_empty())
}

fn col_is_column_open(line: &str) -> bool {
    let Some(rest) = col_unindent(line).and_then(|l| l.strip_prefix("<div class=\"column\"")) else {
        return false;
    };
    let rest = match rest.strip_prefix(" data-width=\"") {
        Some(w) => match w.find("%\"") {
            Some(end) => &w[end + 2..],
            None => return false,
        },
        None => rest,
    };
    rest.strip_prefix('>').is_some_and(|r| r.trim().is_empty())
}

fn col_is_div_open(line: &str) -> bool {
    let Some(l) = col_unindent(line) else { return false };
    let Some(rest) = l.get(..4).filter(|h| h.eq_ignore_ascii_case("<div")).map(|_| &l[4..]) else {
        return false;
    };
    let rest = rest.trim_end();
    rest == ">"
        || (rest.starts_with(char::is_whitespace)
            && rest.ends_with('>')
            && !rest[..rest.len() - 1].contains('>'))
}

fn col_is_div_close(line: &str) -> bool {
    col_unindent(line)
        .and_then(|l| l.get(..6).filter(|h| h.eq_ignore_ascii_case("</div>")).map(|_| &l[6..]))
        .is_some_and(|r| r.trim().is_empty())
}

fn col_fence_of(line: &str) -> Option<(u8, usize)> {
    let t = col_unindent(line)?;
    let c = *t.as_bytes().first()?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let n = t.bytes().take_while(|&b| b == c).count();
    (n >= 3).then_some((c, n))
}

fn column_body_ranges(slice: &str) -> Option<Vec<Range<usize>>> {
    let mut ls = Vec::new();
    let mut at = 0usize;
    for raw in slice.split('\n') {
        ls.push((at, raw.strip_suffix('\r').unwrap_or(raw)));
        at += raw.len() + 1;
    }
    let start = ls.iter().position(|(_, l)| col_is_columns_open(l))?;
    let mut cols = Vec::new();
    let mut current: Option<usize> = None;
    let mut depth = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    for (n, &(_, text)) in ls.iter().enumerate().skip(start + 1) {
        let Some(open) = current else {
            if col_is_column_open(text) {
                current = Some(n);
                depth = 0;
                fence = None;
            } else if col_is_div_close(text) && !cols.is_empty() {
                return Some(cols);
            } else if !text.trim().is_empty() {
                return None;
            }
            continue;
        };
        if let Some(f) = col_fence_of(text) {
            match fence {
                None => fence = Some(f),
                Some(o) if f.0 == o.0 && f.1 >= o.1 => fence = None,
                _ => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if col_is_div_open(text) {
            depth += 1;
        } else if col_is_div_close(text) {
            if depth > 0 {
                depth -= 1;
            } else {
                let range = if open + 1 == n {
                    ls[open].0..ls[open].0
                } else {
                    let s = ls[open + 1].0;
                    let e = ls[n - 1].0 + ls[n - 1].1.len();
                    s..e
                };
                cols.push(range);
                current = None;
            }
        }
    }
    None
}

fn strip_quote_layer(slice: &str) -> (String, Vec<(Range<usize>, usize)>) {
    let mut out = String::with_capacity(slice.len());
    let mut map = Vec::new();
    let mut orig_at = 0usize;
    for chunk in slice.split_inclusive('\n') {
        let leading = chunk.bytes().take_while(|&b| b == b' ').count().min(3);
        let skip = if chunk.as_bytes().get(leading) == Some(&b'>') {
            let after_gt = leading + 1;
            if chunk.as_bytes().get(after_gt) == Some(&b' ') {
                after_gt + 1
            } else {
                after_gt
            }
        } else {
            0
        };
        let s0 = out.len();
        out.push_str(&chunk[skip..]);
        let s1 = out.len();
        map.push((s0..s1, orig_at + skip));
        orig_at += chunk.len();
    }
    (out, map)
}

fn remap_stripped_offset(map: &[(Range<usize>, usize)], pos: usize) -> usize {
    if map.is_empty() {
        return 0;
    }
    let idx = map.partition_point(|(r, _)| r.end <= pos);
    if let Some((r, orig)) = map.get(idx) {
        orig + pos.saturating_sub(r.start)
    } else if let Some((r, orig)) = map.last() {
        orig + r.len()
    } else {
        0
    }
}

/// Resolves a document [`TextPath`] (including nested headings and anchors in
/// `<details>`, blockquotes, lists, and columns) to a byte offset on its own line in `source_text`.
pub(crate) fn source_offset_for_doc_path(
    doc: &Document,
    source_text: &str,
    ranges: &[Range<usize>],
    path: &TextPath,
) -> usize {
    let fallback = ranges
        .get(path.block)
        .map(|r| r.start.min(source_text.len()))
        .unwrap_or(source_text.len());
    if path.steps.is_empty() {
        return fallback;
    }
    if path.steps.iter().any(|s| matches!(s, Step::Column(..))) {
        if let Some(raw_range) = ranges.get(path.block) {
            let r0 = raw_range.start.min(source_text.len());
            let r1 = raw_range.end.clamp(r0, source_text.len());
            if let Some(off) = resolve_column_path(source_text, r0..r1, &path.steps, path.cell) {
                return off.min(source_text.len());
            }
        }
    }
    crate::editsplit::preview_path_range_to_source_range_with_ranges(
        doc,
        source_text,
        ranges,
        path,
        0..0,
    )
    .map(|r| r.start.min(source_text.len()))
    .unwrap_or(fallback)
}

fn resolve_column_path(
    source_text: &str,
    block_range: Range<usize>,
    steps: &[Step],
    cell: Option<(usize, usize)>,
) -> Option<usize> {
    let (&first, rest) = steps.split_first()?;
    let slice = source_text.get(block_range.clone())?;
    match first {
        Step::Column(col_ix, child_ix) => {
            let cols = column_body_ranges(slice)?;
            let rel = cols.get(col_ix)?;
            let col_start = block_range.start + rel.start;
            let col_body = source_text.get(col_start..block_range.start + rel.end)?;
            let sub_doc = Document::open(col_body);
            let sub_ranges = crate::editsplit::block_source_ranges(&sub_doc, col_body);
            let sub_path = TextPath {
                block: child_ix,
                steps: rest.to_vec(),
                cell,
            };
            Some(col_start + source_offset_for_doc_path(&sub_doc, col_body, &sub_ranges, &sub_path))
        }
        Step::Details(child_ix) if child_ix >= 1 => {
            let lower = slice.to_ascii_lowercase();
            let sum_end = lower.find("</summary>")?;
            let body_rel_start = slice.get(sum_end..)?.find('>').map(|k| sum_end + k + 1)?;
            let body_rel_end = lower
                .rfind("</details>")
                .filter(|&k| k >= body_rel_start)
                .unwrap_or(slice.len());
            let body_start = block_range.start + body_rel_start;
            let body_slice = source_text.get(body_start..block_range.start + body_rel_end)?;
            let sub_doc = Document::open(body_slice);
            let sub_ranges = crate::editsplit::block_source_ranges(&sub_doc, body_slice);
            let sub_path = TextPath {
                block: child_ix - 1,
                steps: rest.to_vec(),
                cell,
            };
            Some(body_start + source_offset_for_doc_path(&sub_doc, body_slice, &sub_ranges, &sub_path))
        }
        Step::Quote(child_ix) => {
            let (stripped, map) = strip_quote_layer(slice);
            let sub_doc = Document::open(&stripped);
            let sub_ranges = crate::editsplit::block_source_ranges(&sub_doc, &stripped);
            let sub_path = TextPath {
                block: child_ix,
                steps: rest.to_vec(),
                cell,
            };
            let rel = source_offset_for_doc_path(&sub_doc, &stripped, &sub_ranges, &sub_path);
            Some(block_range.start + remap_stripped_offset(&map, rel))
        }
        _ => None,
    }
}

impl Editor {
    pub(crate) fn is_diff(&self) -> bool {
        self.diff_offsets.is_some()
    }

    pub(crate) fn source_offset_for_block(&self, block: usize, len: usize) -> usize {
        match &self.diff_offsets {
            Some(Offsets(offsets)) => offsets
                .get(block)
                .or_else(|| offsets.last())
                .copied()
                .unwrap_or(0),
            None => {
                let (_, ranges) = self.cached_source_map();
                ranges
                    .get(block)
                    .map(|r| r.start.min(len))
                    .unwrap_or_else(|| len)
            }
        }
    }

    pub(crate) fn block_for_source_offset(&self, at: usize, len: usize) -> usize {
        match &self.diff_offsets {
            Some(Offsets(offsets)) => {
                let i = offsets.partition_point(|&offset| offset < at);
                if offsets.get(i) == Some(&at) {
                    i
                } else {
                    i.saturating_sub(1)
                }
            }
            None => {
                let (_, ranges) = self.cached_source_map();
                if ranges.is_empty() {
                    0
                } else {
                    let at = at.min(len);
                    ranges.partition_point(|r| r.start <= at).saturating_sub(1)
                }
            }
        }
    }

    /// Convert only at restoration: the editor that captured a line may
    /// have left Source or even closed in the meantime.
    /// An unmapped row has no position in the other view.
    pub(crate) fn anchor_for_mode<'a>(
        &self, anchor: &'a crate::history::NavAnchor, cx: &App,
    ) -> Option<std::borrow::Cow<'a, crate::history::NavAnchor>> {
        use std::borrow::Cow;
        let in_source = self.modes.is_source();
        if anchor.target_id.is_some() || anchor.in_source == in_source {
            return Some(Cow::Borrowed(anchor));
        }
        let block = if in_source {
            let src = self.modes.source.as_ref()?.read(cx);
            let block = match &self.index_view {
                Some(ix) => ix.item_to_block.get(anchor.block).copied().flatten()?,
                None => anchor.block,
            };
            src.buf.line_of(self.source_offset_for_block(block, src.text().len()))
        } else {
            let text = self.note_text();
            let starts = crate::sourcebuf::line_starts(&text);
            let at = starts.get(anchor.block).copied().unwrap_or(text.len());
            let block = self.block_for_source_offset(at, text.len());
            if self.is_index_view() { self.block_to_list_item(block)? } else { block }
        };
        Some(Cow::Owned(crate::history::NavAnchor { block, in_source, offset_y: 0.0, ..anchor.clone() }))
    }

    fn jump_source_to_offset(
        &mut self,
        at: usize,
        exact_caret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source) = self
            .modes
            .source
            .clone()
            .filter(|_| self.modes.is_source())
        else {
            return false;
        };
        if let Some(edit) = source.update(cx, |v, cx| v.commit_composition_for_editor(cx)) {
            self.record_source_edit(
                edit.kind,
                edit.at,
                edit.old_len,
                edit.new_len,
                std::time::Instant::now(),
                edit.before_sel,
                || edit.before_text,
            );
            self.modes.mark_source_pending();
        }
        self.modes.source_entry = None;
        let focus = source.update(cx, |view, cx| {
            if exact_caret {
                view.show_caret_at(at);
            } else {
                view.show_offset(at);
            }
            cx.notify();
            view.focus.clone()
        });
        window.focus(&focus, cx);
        true
    }

    pub(crate) fn jump_source_to_line_col(
        &mut self,
        line: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source) = self
            .modes
            .source
            .clone()
            .filter(|_| self.modes.is_source())
        else {
            return false;
        };
        let at = marklore_core::backlinks::line_col_byte(source.read(cx).text(), line, col);
        self.jump_source_to_offset(at, true, window, cx)
    }

    pub(crate) fn source_offset_for_path(&self, path: &TextPath, len: usize) -> usize {
        if self.is_diff() || path.steps.is_empty() {
            return self.source_offset_for_block(path.block, len);
        }
        let (text, ranges) = self.cached_source_map();
        source_offset_for_doc_path(&self.doc, &text, &ranges, path).min(len)
    }

    pub(crate) fn jump_outline_in_source(
        &mut self,
        path: &TextPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source) = self
            .modes
            .source
            .clone()
            .filter(|_| self.modes.is_source())
        else {
            return false;
        };
        let origin = self.nav_anchor(None);
        if self.modes.source_pending() {
            self.commit_pending_source(cx);
        }
        if path.block >= self.doc.blocks.len() {
            return true;
        }
        let text_len = source.read(cx).text().len();
        let at = self.source_offset_for_path(path, text_len);
        if !self.jump_source_to_offset(at, false, window, cx) {
            return false;
        }
        let target_line = source.read(cx).top_line();
        let dest = crate::history::NavAnchor {
            block: target_line,
            in_source: true,
            offset_y: 0.0,
            caret_path: None,
            caret_at: 0,
            target_id: None,
        };
        self.emit_event(crate::editor::EditorEvent::HeadingJump { origin, dest }, cx);
        true
    }

    pub(crate) fn jump_in_diff_source(
        &mut self,
        block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source) = self
            .modes
            .source
            .clone()
            .filter(|_| self.modes.is_source())
        else {
            return false;
        };
        if self.modes.source_pending() {
            self.commit_pending_source(cx);
        }
        let text_len = source.read(cx).text().len();
        let at = self.source_offset_for_block(block, text_len);
        self.jump_source_to_offset(at, false, window, cx)
    }

    /// Reconciles diff-view vs note state after `self.file` switches across `.diff`/`.patch` and notes.
    pub(crate) fn reconcile_diff_for_path(
        &mut self,
        text: &str,
        dirty: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let now_diff = is_diff(&self.file);
        if now_diff == self.is_diff() {
            return false;
        }
        self.ctx_menu = None;
        // Only the reader changes. apply_document_text materializes block
        // snapshots against the old document before discarding it.
        self.undo.close();
        self.undo.forget_index_effects();
        let rev = self.doc_rev();
        self.diff_offsets = now_diff.then(|| Offsets(Vec::new()));
        // The 源码 view is rebuilt for the new kind; if it held focus, hand
        // focus back to the editor so keys keep going to this tab.
        self.stop_source_scrolling(cx);
        if let Some(src) = self.modes.source.take() {
            let ed = cx.entity().downgrade();
            cx.defer(move |cx| {
                for handle in cx.windows() {
                    let _ = cx.update_window(handle, |_, window, cx| {
                        if src.read(cx).focus.is_focused(window)
                            && let Ok(fh) = ed.read_with(cx, |e, _| e.focus.clone())
                        {
                            window.focus(&fh, cx);
                        }
                    });
                }
            });
        }
        let (_, _, ok) = Self::open_checked_doc(&self.file, text);
        self.modes = opening_checked(ok, text, now_diff);
        self.apply_document_text(text.to_string(), dirty, cx);
        self.undo.follow_rev(rev, self.doc_rev());
        self.modes_opened(cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(feature = "shot")]
    #[test]
    fn changing_file_kind_commits_property_input_and_keeps_undo() {
        gpui::TestAppContext::single().update(|cx| {
            let before = "Body\n";
            let ed = crate::editor::state_tests::test_editor("a.md".into(), before, cx);
            ed.update(cx, |ed, cx| {
                ed.prop_card.editing = Some(crate::propcard::PropEdit::First);
                ed.prop_key_input.update(cx, |v, cx| v.set_text("tags", cx));
                ed.prop_value_input.update(cx, |v, cx| v.set_text("alpha", cx));
                ed.set_file_path("a.diff".into(), cx);
                assert!(ed.is_dirty());
                assert!(ed.note_text().contains("tags: [alpha]"));
                ed.set_file_path("b.md".into(), cx);
                let text = ed.note_text();
                assert!(text.contains("tags: [alpha]"));
                let (restored, _) = ed.travel_from_source(false, &text, (0, 0), None, cx).unwrap();
                assert_eq!(restored, before);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_index_page_saved_as_a_diff_cannot_undo_the_page_it_created() {
        gpui::TestAppContext::single().update(|cx| {
            let ed = crate::editor::state_tests::test_editor("SUMMARY.md".into(), "- [A](a.md)\n", cx);
            ed.update(cx, |ed, cx| {
                let op = crate::indexview::CreatedPageEffect {
                    folder: std::path::PathBuf::new(),
                    path: "a.md".into(),
                    title: "A".into(),
                    initial_text: String::new(),
                    file_id: None,
                    add_on_restore: false,
                    is_folder: false,
                    starter_index_name: None,
                    created: None,
                    recycled: None,
                };
                for text in ["", "- [B](b.md)\n"] {
                    let mut snap = ed.snapshot();
                    snap.raw_text = Some(text.into());
                    snap.index_line = Some(0);
                    snap.index_page_op = Some(op.clone());
                    ed.push_undo(snap);
                }
                let redo = ed.undo.past.pop().unwrap();
                ed.undo.future.push(redo);
                ed.set_file_path("a.diff".into(), cx);
                assert_eq!((ed.undo.past.len(), ed.undo.future.len()), (1, 1));
                for snap in ed.undo.past.iter().chain(&ed.undo.future) {
                    assert!(snap.index_line.is_none() && snap.index_page_op.is_none());
                }
                let text = ed.note_text();
                let (restored, _) = ed.travel_from_source(false, &text, (0, 0), None, cx).unwrap();
                assert_eq!(restored, "");
            });
        });
    }

    #[test]
    fn read_library_file_opens_non_md_notes_and_keeps_other_extensions_rejected() {
        let dir = std::env::temp_dir().join(format!("marklore-diffview-nonmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let canon_root = root.canonicalize().unwrap();

        for (name, body) in [
            ("note.md", "# Md\n"),
            ("memo.txt", "Plain text\n"),
            ("notes.markdown", "# Markdown\n"),
            ("alt.mdown", "# Mdown\n"),
            ("short.mkd", "# Mkd\n"),
        ] {
            let p = root.join(name);
            fs::write(&p, body).unwrap();
            assert_eq!(read_library_file(&canon_root, &p).unwrap(), body);
        }

        let rs = root.join("other.rs");
        fs::write(&rs, "fn main() {}\n").unwrap();
        assert!(read_library_file(&canon_root, &rs).is_err());

        let diff = root.join("sample.diff");
        fs::write(&diff, "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n").unwrap();
        assert_eq!(read_library_file(&canon_root, &diff).unwrap_err(), UNSUPPORTED_FILE);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_opening_checked_keeps_verbatim_in_read_mode() {
        let raw = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let state = opening_checked(false, raw, true);
        assert_eq!(state.mode, Mode::Read);
        assert!(!state.rich_ok);
        assert_eq!(state.verbatim.as_deref(), Some(raw));
    }

    #[test]
    fn markdown_heading_block_ranges_match_source_offsets() {
        let initial = "# Top Heading\n\nBody\n\n## Middle Heading\n\nMore\n\n## Bottom Heading\n";
        let doc = Document::open(initial);
        let outline = marklore_core::outline::extract_outline(&doc);
        let ranges = crate::editsplit::block_source_ranges(&doc, initial);
        assert_eq!(outline.len(), 2);
        for (item, expected_prefix) in outline.iter().zip([
            "## Middle Heading",
            "## Bottom Heading",
        ]) {
            let at = ranges[item.path.block].start;
            assert!(initial[at..].starts_with(expected_prefix), "offset {at} for {expected_prefix}");
        }

        let edited = format!("## Inserted Heading\n\n{initial}");
        let doc2 = Document::open(&edited);
        let outline2 = marklore_core::outline::extract_outline(&doc2);
        let ranges2 = crate::editsplit::block_source_ranges(&doc2, &edited);
        assert_eq!(outline2.len(), 4);
        for (item, expected_prefix) in outline2.iter().zip([
            "## Inserted Heading",
            "# Top Heading",
            "## Middle Heading",
            "## Bottom Heading",
        ]) {
            let at = ranges2[item.path.block].start;
            assert!(edited[at..].starts_with(expected_prefix), "edited offset {at} for {expected_prefix}");
        }
    }

    #[test]
    fn reader_and_mode_transitions_across_diff_and_markdown_paths() {
        let diff_raw = "--- a/x.md\n+++ b/x.md\n@@ -1 +1 @@\n-old\n+new\n";
        let (diff_doc, diff_off, diff_ok) = reader_checked(diff_raw, true);
        assert!(diff_off.is_some());
        assert!(!diff_ok);
        assert!(!diff_doc.blocks.is_empty());
        let diff_mode = opening_checked(diff_ok, diff_raw, true);
        assert_eq!(diff_mode.mode, Mode::Read);
        assert!(!diff_mode.rich_ok);
        assert_eq!(diff_mode.verbatim.as_deref(), Some(diff_raw));

        // Saving a diff as `.md` leaves diff view: `diff_offsets` is None and rich note opens editable.
        let note_raw = "# Heading\n\nBody\n";
        let (_, md_off, md_ok) = reader_checked(note_raw, false);
        assert!(md_off.is_none());
        assert!(md_ok);
        let md_mode = opening_checked(md_ok, note_raw, false);
        assert!(md_mode.rich_ok);
        assert!(!md_mode.rich_blocked);
        assert_eq!(md_mode.verbatim, None);
    }

    #[test]
    fn nested_headings_and_anchors_resolve_to_their_own_source_lines() {
        let src = concat!(
            "# Top\n\n",
            "<details open>\n<summary>Fold</summary>\n\n",
            "Intro in fold\n\n",
            "## Details Heading\n\n",
            "<a id=\"det-inline\"></a>Details anchored line\n\n",
            "<a id=\"det-prev\"></a>\n\n",
            "Details after anchor\n\n",
            "</details>\n\n",
            "> Quote intro\n>\n> ## Quote Heading\n>\n> <a id=\"qt-inline\"></a>Quote anchored line\n\n",
            "- List intro\n\n  ## List Heading\n\n  <a id=\"lst-inline\"></a>List anchored line\n\n",
            "<div class=\"columns\">\n",
            "<div class=\"column\" data-width=\"50%\">\n\nCol 1 text\n\n</div>\n",
            "<div class=\"column\" data-width=\"50%\">\n\nCol 2 intro\n\n## Column Heading\n\n</div>\n",
            "</div>\n",
        );
        let doc = Document::open(src);
        let ranges = crate::editsplit::block_source_ranges(&doc, src);
        let items = marklore_core::outline::extract_outline_with_anchors(
            &doc,
            marklore_core::outline::AnchorOutlineMode::All,
            &std::collections::HashMap::new(),
        );
        let line_of = |off: usize| src[..off].bytes().filter(|&b| b == b'\n').count();
        let line_text = |line: usize| src.lines().nth(line).unwrap_or("");

        for (label, needle) in [
            ("Details Heading", "## Details Heading"),
            ("Details anchored line", "<a id=\"det-inline\"></a>Details anchored line"),
            ("Details after anchor", "Details after anchor"),
            ("Quote Heading", "> ## Quote Heading"),
            ("Quote anchored line", "> <a id=\"qt-inline\"></a>Quote anchored line"),
            ("List Heading", "  ## List Heading"),
            ("List anchored line", "  <a id=\"lst-inline\"></a>List anchored line"),
        ] {
            let item = items.iter().find(|it| it.label == label).expect(label);
            let off = source_offset_for_doc_path(&doc, src, &ranges, &item.path);
            let line = line_of(off);
            let top_line = line_of(ranges[item.path.block].start);
            assert!(
                line > top_line,
                "{label} should jump past container line {top_line}, got line {line} ({:?})",
                line_text(line)
            );
            assert_eq!(line_text(line), needle, "wrong line for {label}");
        }

        // Heading inside second column (`Step::Column(1, 1)`).
        let col_block = doc
            .blocks
            .iter()
            .position(|e| matches!(e.block, marklore_core::Block::Columns(_)))
            .expect("columns block");
        let col_heading_path = TextPath {
            block: col_block,
            steps: vec![Step::Column(1, 1)],
            cell: None,
        };
        let col_off = source_offset_for_doc_path(&doc, src, &ranges, &col_heading_path);
        let col_line = line_of(col_off);
        assert!(col_line > line_of(ranges[col_block].start));
        assert_eq!(line_text(col_line), "## Column Heading");
    }

    #[test]
    fn index_document_headings_after_index_runs_resolve_to_exact_source_lines() {
        let src = "# Folder\n\n- [Page A](a.md)\n- [Page B](b.md)\n\n## Second Section\n\n- [Page C](c.md)\n\n## Third Section\n";
        let doc = Document::open_index(src);
        let ranges = crate::editsplit::block_source_ranges(&doc, src);
        let items = marklore_core::outline::extract_outline(&doc);
        assert_eq!(items.len(), 2);
        for (item, expected) in items.iter().zip(["## Second Section", "## Third Section"]) {
            let off = source_offset_for_doc_path(&doc, src, &ranges, &item.path);
            assert!(src[off..].starts_with(expected), "off={off} expected={expected}");
        }
    }

    #[test]
    fn read_errors_strip_verbatim_prefix() {
        let root = Path::new(r"\\?\D:\nonexistent-marklore-lib");
        let note = Path::new(r"\\?\D:\nonexistent-marklore-lib\note.md");
        let lib_err = read_library_file(root, note).unwrap_err();
        assert!(lib_err.starts_with(r"D:\nonexistent-marklore-lib\note.md: "), "{lib_err}");
        assert!(!lib_err.contains(r"\\?\"), "{lib_err}");

        let standalone_err = read_standalone_file(note).unwrap_err();
        assert!(standalone_err.starts_with(r"D:\nonexistent-marklore-lib\note.md: "), "{standalone_err}");
        assert!(!standalone_err.contains(r"\\?\"), "{standalone_err}");
    }
}
