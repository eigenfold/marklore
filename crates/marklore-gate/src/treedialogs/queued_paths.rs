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
