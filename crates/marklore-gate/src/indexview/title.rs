//! One open field and the entry it names. The place of that entry follows every change of the page;
//! what was begun for it follows the saves and moves the program made itself.
//! A rename identifies an attempt, so a late reply cannot settle a retry.
use super::*;
use super::actions::{RenameAction, classify_index_title_edit};
use crate::indexrow::RowKind;
use index_list::TextChange;
use treeops::{FileIdentity, TextPatchEdit};

#[derive(Clone, Debug)]
pub(crate) struct RenameRequest(Rc<()>);

/// How an attempt ended.
pub(crate) enum RenameEnd {
    Done,
    /// It changed nothing.
    Failed,
    /// Another file stands where the one asked for was.
    OtherFile,
    /// A part of it was written under this undo record.
    Partly { undo_move_id: u64 },
}

/// What changed the page, as far as it is known.
#[derive(Clone, Copy)]
pub(crate) enum PageEdit<'a> {
    /// One piece of `before`, or none.
    Change { before: &'a str, change: Option<&'a TextChange> },
    /// The edits of a tree operation, by their places in `before`.
    Patch { before: &'a str, edits: &'a [TextPatchEdit] },
    /// The person typed, in this page's own text, or a change nobody told of.
    Typing,
    /// Another text came in its place.
    Replaced,
}

/// The page file a rename was asked for, until that is done, undone or given up.
struct Asked {
    path: PathBuf,
    id: Option<FileIdentity>,
    shown: String,
    /// The text of a partly written attempt. Leaving the field alone is not a retry.
    partial: Option<String>,
    undo_move_id: Option<u64>,
}

enum Phase {
    Editing,
    Renaming(RenameRequest),
}

struct Place {
    scan: Arc<IndexScan>,
    index: usize,
}

pub(crate) struct TitleEditState {
    input: Entity<FindInput>,
    text: crate::find::InputText,
    first: Option<String>,
    last: Place,
    /// Another text came in the page's place and the entry was not in it: from then on only
    /// the very same entry brings the title back.
    replaced: bool,
    row: Option<String>,
    kind: RowKind,
    phase: Phase,
    asked: Option<Asked>,
    _left: [Subscription; 2],
}

/// The page file to rename, and what an attempt before this one left.
pub(crate) struct Rename {
    pub(crate) path: PathBuf,
    pub(crate) file_id: Option<FileIdentity>,
    pub(crate) shown: String,
    pub(crate) next: String,
    pub(crate) undo_move_id: Option<u64>,
}

pub(super) enum Submission {
    Nothing,
    Renaming,
    Held(&'static str),
    Rename(Rename),
    Label(index_list::IndexEdit, usize),
}

struct Piece<'a> {
    from: usize,
    to: usize,
    insert: &'a str,
}

impl<'a> From<&'a TextChange> for Piece<'a> {
    fn from(c: &'a TextChange) -> Self {
        Self { from: c.from, to: c.to, insert: &c.insert }
    }
}

/// The entry on the line that the line of `was.entries[index]` became, and whether it is still
/// that line for certain: a piece holding a line break may have put another one in its place.
/// `patched`: a tree operation keeps the order of the lines it writes anew.
fn follow_line(
    was: &IndexScan,
    index: usize,
    now: &IndexScan,
    pieces: &[Piece<'_>],
    patched: bool,
) -> Option<(usize, bool)> {
    let line = &was.lines[was.entries[index].line];
    let (first, last) = (line.start, line.start + line.text.len() - 1);
    let moved = |at: usize, gain: isize| (at as isize + gain) as usize;
    let mut gain = 0isize;
    let (mut start, mut end) = (None, None);
    let mut sure = true;
    for p in pieces.iter().take_while(|p| p.from <= last) {
        let old = &was.source[p.from..p.to];
        // An insertion at the beginning of the line goes before the entry.
        if p.to > first {
            let start = start.get_or_insert(moved(first, gain));
            let at = moved(p.from, gain);
            if p.from <= first && p.to > last {
                if !patched || old.matches('\n').count() != p.insert.matches('\n').count() {
                    return None;
                }
                let above = old[..first - p.from].matches('\n').count();
                let line_at = match above {
                    0 => 0,
                    n => p.insert.match_indices('\n').nth(n - 1)?.0 + 1,
                };
                *start = at + line_at;
                end = Some(*start);
                break;
            }
            sure &= patched || !(old.contains('\n') || p.insert.contains('\n'));
            if p.from <= first {
                *start = at + (first - p.from).min(p.insert.len());
            }
            if p.to > last {
                end = Some(at + p.insert.len().saturating_sub(p.to - last));
            }
        }
        gain += p.insert.len() as isize - old.len() as isize;
    }
    let start = start.unwrap_or(moved(first, gain));
    let end = end.unwrap_or(moved(last, gain));
    let found = now.entries.iter().position(|e| {
        let l = &now.lines[e.line];
        let holds = |at: usize| (l.start..=l.start + l.text.len()).contains(&at);
        holds(start) && holds(end)
    })?;
    Some((found, sure))
}

impl TitleEditState {
    pub(super) fn open(
        input: Entity<FindInput>,
        scan: Arc<IndexScan>,
        index: usize,
        kind: RowKind,
        left: [Subscription; 2],
        cx: &mut Context<Editor>,
    ) -> Self {
        let text = input.update(cx, |field, _| field.text_handle());
        Self {
            first: index_list::writable_title(&text.get()),
            input,
            text,
            row: Some(slots::own_row_id(scan.entries[index].line)),
            last: Place { scan, index },
            replaced: false,
            kind,
            phase: Phase::Editing,
            asked: None,
            _left: left,
        }
    }

    pub(crate) fn input(&self) -> &Entity<FindInput> { &self.input }
    pub(crate) fn text(&self) -> String { self.text.get() }
    pub(super) fn kind(&self) -> RowKind { self.kind }
    pub(super) fn listed(&self) -> bool { self.row.is_some() }
    #[cfg(all(test, feature = "shot"))]
    pub(super) fn current_entry(&self) -> Option<usize> { self.row.as_ref().map(|_| self.last.index) }
    #[cfg(all(test, feature = "shot"))]
    pub(super) fn asked_for_test(&self) -> String {
        let Some(a) = &self.asked else { return "none".into() };
        format!("file={:?} id={:?} shown={:?} partial={:?} undo={:?}",
            a.path.file_name(), a.id, a.shown, a.partial, a.undo_move_id)
    }

    pub(super) fn is_in_row(&self, id: &str) -> bool { self.row.as_deref() == Some(id) }
    pub(super) fn row_id(&self) -> Option<&str> { self.row.as_deref() }

    /// The entry on the page as it was last read.
    pub(crate) fn place(&self) -> (&Arc<IndexScan>, usize) { (&self.last.scan, self.last.index) }

    pub(crate) fn line(&self) -> Option<usize> {
        self.listed().then(|| self.last.scan.entries[self.last.index].line)
    }

    pub(crate) fn renaming(&self) -> bool { matches!(self.phase, Phase::Renaming(_)) }

    pub(crate) fn waiting_for(&self, request: &RenameRequest) -> bool {
        matches!(&self.phase, Phase::Renaming(active) if Rc::ptr_eq(&active.0, &request.0))
    }

    pub(super) fn submit(&mut self, rename: &Rename, cx: &mut Context<Editor>) -> Option<RenameRequest> {
        if self.renaming() || !self.listed() { return None; }
        if self.asked.as_ref().is_none_or(|a| a.path != rename.path) {
            self.asked = Some(Asked {
                path: rename.path.clone(),
                id: rename.file_id.clone(),
                shown: rename.shown.clone(),
                partial: None,
                undo_move_id: None,
            });
        }
        let request = RenameRequest(Rc::new(()));
        self.input.update(cx, |field, cx| {
            field.end_composition(cx);
            field.set_read_only(true, cx);
        });
        self.phase = Phase::Renaming(request.clone());
        Some(request)
    }

    /// The file asked for was read: from here on only this one is meant.
    pub(crate) fn source_read(&mut self, id: &FileIdentity) {
        if let Some(asked) = &mut self.asked {
            asked.id = Some(id.clone());
        }
    }

    pub(crate) fn retry(&mut self, end: RenameEnd, cx: &mut Context<Editor>) {
        self.phase = Phase::Editing;
        self.input.update(cx, |field, cx| field.set_read_only(false, cx));
        match end {
            RenameEnd::Done | RenameEnd::Failed => {}
            RenameEnd::OtherFile => self.asked = None,
            RenameEnd::Partly { undo_move_id } => {
                if let Some(asked) = &mut self.asked {
                    asked.partial = Some(self.text.get());
                    asked.undo_move_id = Some(undo_move_id);
                }
            }
        }
    }

    pub(super) fn submit_on_leave(&self) -> bool {
        self.asked.as_ref().and_then(|a| a.partial.as_ref()).is_none_or(|text| *text != self.text())
    }

    pub(crate) fn follow_moves(&mut self, moved: impl FnOnce(&Path) -> PathBuf) {
        if let Some(asked) = &mut self.asked {
            asked.path = moved(&asked.path);
        }
    }

    pub(crate) fn follow_save(&mut self, before: &FileIdentity, after: &FileIdentity, shown: Option<&str>) {
        if let Some(asked) = &mut self.asked && asked.id.as_ref() == Some(before) {
            asked.id = Some(after.clone());
            if let Some(name) = shown {
                asked.shown = name.to_owned();
            }
        }
    }

    /// The page is what it was before the title was handed in.
    pub(crate) fn rename_undone(&mut self, move_id: u64) {
        let renaming = self.renaming();
        self.asked.take_if(|a| {
            let undone = a.undo_move_id == Some(move_id);
            if undone {
                (a.partial, a.undo_move_id) = (None, None);
            }
            undone && !renaming
        });
    }

    /// The field goes away: an input method still composing in it ends with it.
    pub(crate) fn close(self, cx: &mut Context<Editor>) {
        self.input.update(cx, |field, cx| field.end_composition(cx));
    }

    fn place_in(&self, now: &IndexScan, edit: PageEdit<'_>) -> Option<usize> {
        let (was, index) = (&*self.last.scan, self.last.index);
        if was.source == now.source {
            return Some(index);
        }
        let whole;
        let (pieces, patched): (Vec<Piece<'_>>, bool) = match edit {
            _ if self.replaced => return index_list::same_entry(was, index, now),
            PageEdit::Replaced => return index_list::same_entry(was, index, now),
            PageEdit::Patch { before, edits } if was.source == before => {
                (edits.iter().map(|e| Piece { from: e.start, to: e.end, insert: &e.new }).collect(), true)
            }
            PageEdit::Change { before, change } if was.source == before => {
                (change.into_iter().map(Piece::from).collect(), false)
            }
            _ => {
                whole = index_list::difference(&was.source, &now.source);
                (whole.iter().map(Piece::from).collect(), false)
            }
        };
        let old = &was.entries[index];
        let led = follow_line(was, index, now, &pieces, patched);
        if let Some((i, _)) = led {
            let e = &now.entries[i];
            if patched || e.href == old.href && e.title == old.title {
                return Some(i);
            }
        }
        index_list::same_entry(was, index, now).or_else(|| {
            // The person may give the entry another label; with another address it names
            // another page, unless that is where the page asked for went.
            let (i, sure) = led?;
            let e = &now.entries[i];
            let goes_along = || {
                let went = self.asked.as_ref().and_then(|a| a.path.file_name()).and_then(|n| n.to_str());
                e.name.is_some() && e.name.as_deref() == went
            };
            (sure && (e.href == old.href || goes_along())).then_some(i)
        })
    }

    /// `shown`: the page is shown as an index. False lets the editor drop a field whose row went
    /// away when the caller decided before the change that nothing unfinished must be kept.
    pub(crate) fn relocate(
        &mut self,
        now: &Arc<IndexScan>,
        shown: bool,
        edit: PageEdit<'_>,
        keep_unlisted: bool,
    ) -> bool {
        let found = self.place_in(now, edit);
        self.replaced = found.is_none() && (self.replaced || matches!(edit, PageEdit::Replaced));
        if let Some(index) = found {
            self.last = Place { scan: now.clone(), index };
        }
        self.row = found.filter(|_| shown).map(|i| slots::own_row_id(now.entries[i].line));
        self.listed() || keep_unlisted
    }

    pub(super) fn submission(&self, ed: &Editor) -> Submission {
        self.submission_in(ed, &actions::current_scan(ed))
    }

    pub(super) fn submission_in(&self, ed: &Editor, now: &Arc<IndexScan>) -> Submission {
        if self.renaming() { return Submission::Renaming; }
        let changed = self.asked.as_ref().is_some_and(|a| a.partial.is_some());
        let Some(next) = index_list::writable_title(&self.text())
            .filter(|next| changed || Some(next) != self.first.as_ref())
        else {
            return Submission::Nothing;
        };
        let held = || Submission::Held(actions::unlisted_title_message(ed, self));
        let Some(ix) = ed.index_view.as_ref().filter(|_| ed.is_index_view() && self.listed()) else {
            return held();
        };
        let Some(at) = self.place_in(now, PageEdit::Typing) else { return held() };
        let here = ed.file.parent().map(marklore_core::paths::strip_verbatim_path);
        // Moved to another folder, it is no page of this index any more.
        if let Some(asked) = self.asked.as_ref().filter(|a| {
            here.is_some() && a.path.parent().map(marklore_core::paths::strip_verbatim_path) == here
        }) && ed.library_root.is_some()
            && ed.ai_marks.shell.is_some()
        {
            return Submission::Rename(Rename {
                path: asked.path.clone(),
                file_id: asked.id.clone(),
                shown: asked.shown.clone(),
                next,
                undo_move_id: asked.undo_move_id,
            });
        }
        let entry = &now.entries[at];
        let folder = ix.folder.as_ref();
        match classify_index_title_edit(
            entry.name.as_deref(),
            folder.map(|f| f.status),
            folder.map(|f| f.folder_path.as_path()),
            folder.and_then(|f| f.child(entry.name.as_deref())),
            &entry.title,
            ed.library_root.is_some(),
            ed.ai_marks.shell.is_some(),
        ) {
            RenameAction::WaitFolderLoading =>
                Submission::Held(marklore_core::i18n::t("目录正在更新，请稍后再试。")),
            RenameAction::RenameNote { folder, old_name, shown } => Submission::Rename(Rename {
                path: folder.join(old_name),
                file_id: None,
                shown,
                next,
                undo_move_id: None,
            }),
            RenameAction::EditLabel => match now.retitle(at, &next) {
                Some(edit) => Submission::Label(edit, entry.line),
                None => Submission::Nothing,
            },
        }
    }
}
