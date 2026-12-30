//! One open field. Only a confirmed match advances its last known place.
//! A rename identifies an attempt, so a late reply cannot settle a retry.
use super::*;
use super::actions::{RenameAction, classify_index_title_edit, remap_byte_offset};
use crate::indexrow::RowKind;

#[derive(Clone, Debug)]
pub(crate) struct RenameRequest(Rc<()>);

#[derive(Clone, Copy)]
pub(crate) struct RenameFollow<'a> {
    pub(crate) old_name: &'a str,
    pub(crate) new_name: &'a str,
    pub(crate) entry_title: Option<&'a str>,
    pub(crate) shown: &'a str,
    pub(crate) target_id: Option<&'a treeops::FileIdentity>,
    pub(crate) index_written: bool,
    pub(crate) confirmed_entry: Option<usize>,
    pub(crate) undo_move_id: Option<u64>,
}

struct UnfinishedRename {
    current_name: String,
    file_id: Option<treeops::FileIdentity>,
    index_old_name: String,
    shown: String,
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
    row: Option<String>,
    kind: RowKind,
    phase: Phase,
    unfinished: Option<UnfinishedRename>,
    _left: [Subscription; 2],
}

pub(super) enum Submission {
    Nothing,
    Renaming,
    Held(&'static str),
    Rename {
        folder: PathBuf,
        old_name: String,
        index_old_name: Option<String>,
        file_id: Option<treeops::FileIdentity>,
        shown: String,
        next: String,
        origin_scan: Arc<IndexScan>,
        origin_entry: usize,
        line: usize,
        undo_move_id: Option<u64>,
    },
    Label(index_list::IndexEdit, usize),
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
            kind,
            phase: Phase::Editing,
            unfinished: None,
            _left: left,
        }
    }

    pub(crate) fn input(&self) -> &Entity<FindInput> { &self.input }
    pub(crate) fn text(&self) -> String { self.text.get() }
    pub(super) fn kind(&self) -> RowKind { self.kind }
    pub(super) fn listed(&self) -> bool { self.row.is_some() }
    #[cfg(all(test, feature = "shot"))]
    pub(super) fn current_entry(&self) -> Option<usize> { self.row.as_ref().map(|_| self.last.index) }
    pub(super) fn is_in_row(&self, id: &str) -> bool { self.row.as_deref() == Some(id) }
    pub(super) fn row_id(&self) -> Option<&str> { self.row.as_deref() }

    pub(crate) fn renaming(&self) -> bool { matches!(self.phase, Phase::Renaming(_)) }

    pub(crate) fn waiting_for(&self, request: &RenameRequest) -> bool {
        matches!(&self.phase, Phase::Renaming(active) if Rc::ptr_eq(&active.0, &request.0))
    }

    pub(crate) fn submit(&mut self, cx: &mut Context<Editor>) -> Option<RenameRequest> {
        if self.renaming() || !self.listed() { return None; }
        let request = RenameRequest(Rc::new(()));
        self.input.update(cx, |field, cx| {
            field.end_composition(cx);
            field.set_read_only(true, cx);
        });
        self.phase = Phase::Renaming(request.clone());
        Some(request)
    }

    pub(crate) fn retry(&mut self, cx: &mut Context<Editor>) {
        self.phase = Phase::Editing;
        self.input.update(cx, |field, cx| field.set_read_only(false, cx));
    }

    /// The field goes away: an input method still composing in it ends with it.
    pub(crate) fn close(self, cx: &mut Context<Editor>) {
        self.input.update(cx, |field, cx| field.end_composition(cx));
    }

    fn next(&self) -> Option<String> {
        let next = index_list::writable_title(&self.text())?;
        (Some(&next) != self.first.as_ref()).then_some(next)
    }

    fn place_in(&self, now: &IndexScan) -> Option<usize> {
        index_list::same_entry(&self.last.scan, self.last.index, now)
    }

    fn after_edit(&self, now: &IndexScan, before: &str, change: Option<&index_list::TextChange>) -> Option<usize> {
        if !self.listed() || self.last.scan.source != before {
            return self.place_in(now);
        }
        let was = &self.last.scan;
        let entry = &was.entries[self.last.index];
        // Insertion at the beginning of a line precedes the entry.
        let line = &was.lines[entry.line];
        let end = line.start + line.text.len() - 1;
        let mapped = match change {
            Some(c) => remap_byte_offset(end, c)?,
            None => end,
        };
        now.entries.iter().position(|e| {
            let l = &now.lines[e.line];
            l.start + l.text.len() - 1 == mapped && e.href == entry.href && e.title == entry.title
        })
    }

    /// False lets the editor drop a field whose row went away when the caller
    /// decided before the replacement that nothing unfinished must be kept.
    pub(crate) fn relocate(
        &mut self,
        scan: Option<&Arc<IndexScan>>,
        edit: Option<(&str, Option<&index_list::TextChange>)>,
        keep_unlisted: bool,
    ) -> bool {
        self.row = scan.and_then(|now| {
            let index = match edit {
                Some((before, change)) => self.after_edit(now, before, change),
                None => self.place_in(now),
            }?;
            self.last = Place { scan: now.clone(), index };
            Some(slots::own_row_id(now.entries[index].line))
        });
        self.listed() || keep_unlisted
    }

    pub(crate) fn follow_rename(&mut self, now: &Arc<IndexScan>, rename: &RenameFollow<'_>) {
        let index = rename
            .confirmed_entry
            .filter(|&i| i < now.entries.len())
            .or_else(|| self.place_in(now))
            .or_else(|| {
                index_list::same_entry_after_rename(
                    &self.last.scan,
                    self.last.index,
                    now,
                    rename.old_name,
                    rename.new_name,
                    rename.entry_title,
                )
            });
        self.row = index.map(|index| {
            self.last = Place { scan: now.clone(), index };
            slots::own_row_id(now.entries[index].line)
        });
        if rename.old_name != rename.new_name || rename.undo_move_id.is_some() || self.unfinished.is_some() {
            let index_old_name = if rename.index_written {
                rename.new_name.to_string()
            } else {
                self.unfinished
                    .as_ref()
                    .map(|u| u.index_old_name.clone())
                    .unwrap_or_else(|| rename.old_name.to_string())
            };
            let undo_move_id = rename
                .undo_move_id
                .or_else(|| self.unfinished.as_ref().and_then(|u| u.undo_move_id));
            let file_id = rename
                .target_id
                .cloned()
                .or_else(|| self.unfinished.as_ref().and_then(|u| u.file_id.clone()));
            self.unfinished = Some(UnfinishedRename {
                current_name: rename.new_name.to_string(),
                file_id,
                index_old_name,
                shown: rename.shown.to_string(),
                undo_move_id,
            });
        }
    }

    pub(super) fn submission(&self, ed: &Editor) -> Submission {
        self.submission_in(ed, &actions::current_scan(ed))
    }

    pub(super) fn submission_in(&self, ed: &Editor, now: &Arc<IndexScan>) -> Submission {
        if self.renaming() { return Submission::Renaming; }
        let held = || Submission::Held(actions::unlisted_title_message(ed, self));
        if let Some(u) = &self.unfinished {
            let Some(next) = index_list::writable_title(&self.text()) else {
                return Submission::Nothing;
            };
            if !ed.is_index_view()
                || !self.listed()
                || ed.library_root.is_none()
                || ed.ai_marks.shell.is_none()
            {
                return held();
            }
            let Some(folder) = ed
                .index_view
                .as_ref()
                .and_then(|ix| ix.folder.as_ref())
                .map(|f| f.folder_path.clone())
                .or_else(|| ed.file.parent().map(Path::to_path_buf))
            else {
                return held();
            };
            let Some(at) = self.place_in(now) else { return held() };
            return Submission::Rename {
                folder,
                old_name: u.current_name.clone(),
                index_old_name: Some(u.index_old_name.clone()),
                file_id: u.file_id.clone(),
                shown: u.shown.clone(),
                next,
                origin_scan: now.clone(),
                origin_entry: at,
                line: now.entries[at].line,
                undo_move_id: u.undo_move_id,
            };
        }
        let Some(next) = self.next() else { return Submission::Nothing };
        let Some(ix) = ed.index_view.as_ref().filter(|_| ed.is_index_view() && self.listed()) else {
            return held();
        };
        let Some(at) = self.place_in(now) else { return held() };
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
            RenameAction::RenameNote { folder, old_name, shown } =>
                Submission::Rename {
                    folder,
                    old_name,
                    index_old_name: None,
                    file_id: None,
                    shown,
                    next,
                    origin_scan: now.clone(),
                    origin_entry: at,
                    line: entry.line,
                    undo_move_id: None,
                },
            RenameAction::EditLabel => match now.retitle(at, &next) {
                Some(edit) => Submission::Label(edit, entry.line),
                None => Submission::Nothing,
            },
        }
    }
}
