use std::path::{Path, PathBuf};
use marklore_core::treeops;

/// Where the tree stands for a queued index page write in its turn: the
/// confirmed moves and recycle-bin trashes applied while it waited (oldest
/// first) and the library roots when it starts. The write reads the paths
/// it was asked for through `path`, refuses those `trashed` names, and
/// checks its target against `root_for`.
#[derive(Default, Clone, Debug)]
pub(crate) struct MovedSince {
    changes: Vec<TreeChange>,
    roots: Option<Vec<PathBuf>>,
}

#[derive(Clone, Debug)]
enum TreeChange {
    Moved(Vec<(String, String)>, treeops::CaseTwins),
    Trashed(PathBuf, treeops::CaseTwins),
    Saved(treeops::FileIdentity, treeops::FileIdentity),
}

impl MovedSince {
    pub(crate) fn push(&mut self, moves: &[(String, String)], twins: &treeops::CaseTwins) {
        if !moves.is_empty() {
            self.changes.push(TreeChange::Moved(moves.to_vec(), twins.clone()));
        }
    }

    pub(crate) fn push_trashed(&mut self, path: &Path, twins: &treeops::CaseTwins) {
        self.changes.push(TreeChange::Trashed(path.to_path_buf(), twins.clone()));
    }

    /// The program saved a note: the file it was before and the one it is now.
    pub(super) fn push_saved(&mut self, before: &treeops::FileIdentity, after: &treeops::FileIdentity) {
        self.changes.push(TreeChange::Saved(before.clone(), after.clone()));
    }

    /// What the program's own saves made of the file `id`.
    pub(super) fn saved(&self, mut id: treeops::FileIdentity) -> treeops::FileIdentity {
        for change in &self.changes {
            if let TreeChange::Saved(before, after) = change && *before == id {
                id.clone_from(after);
            }
        }
        id
    }

    /// The library roots when the job starts (the queue sets them).
    pub(crate) fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.roots = Some(roots);
    }

    pub(crate) fn path(&self, p: &Path) -> PathBuf {
        if self.changes.is_empty() {
            return p.to_path_buf();
        }
        let mut s = p.to_string_lossy().into_owned();
        for change in &self.changes {
            if let TreeChange::Moved(moves, twins) = change {
                s = twins.moved_path(&s, moves);
            }
        }
        PathBuf::from(s)
    }

    /// Whether `p` (as asked) was inside an entry trashed while the write
    /// waited, following the moves made before that trash.
    pub(crate) fn trashed(&self, p: &Path) -> bool {
        let mut s = p.to_string_lossy().into_owned();
        for change in &self.changes {
            match change {
                TreeChange::Moved(moves, twins) => s = twins.moved_path(&s, moves),
                TreeChange::Trashed(t, twins) => {
                    if twins.under(&s, &t.to_string_lossy()) {
                        return true;
                    }
                }
                TreeChange::Saved(..) => {}
            }
        }
        false
    }

    /// The library root holding `p` (where it is now) when the write starts:
    /// the innermost current root, none once no library holds it. Without
    /// roots from the queue (an editor with no Shell) it is `asked`.
    pub(crate) fn root_for(&self, asked: &Path, p: &Path) -> Option<PathBuf> {
        match &self.roots {
            None => Some(asked.to_path_buf()),
            Some(roots) => crate::aimarks::root_for_dest(roots, p),
        }
    }
}
