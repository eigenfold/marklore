//! What a start brings back ("启动时恢复标签页"), and how a window started by
//! opening a file leaves the saved tabs alone. Pure session transforms; the
//! session file itself is read and written only by `session.rs`.

use std::path::PathBuf;

use marklore_core::backlinks::same_path;

use crate::session::{Session, TabState};
use crate::settings::StartupTabs;

/// The command-line switch an in-app restart (update, portable mode) passes,
/// so the restarted window always comes back as it was.
pub(crate) const RESTORE_SESSION_ARG: &str = "--restore-session";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StartupRestore {
    /// Bring back every saved tab; otherwise only tabs with unsaved drafts.
    pub tabs: bool,
    /// This window was started by opening a file: closing it keeps the saved
    /// tabs as they were (`merge_quick_look`).
    pub quick_look: bool,
}

pub(crate) fn startup_restore(mode: StartupTabs, opens_file: bool, restarted: bool) -> StartupRestore {
    let (tabs, quick_look) = match mode {
        _ if restarted => (true, false),
        StartupTabs::Always => (true, false),
        StartupTabs::NotForFiles => (!opens_file, opens_file),
        StartupTabs::Never => (false, false),
    };
    StartupRestore { tabs, quick_look }
}

/// Splits the saved session for a start into what this window restores and
/// the session a quick-look window keeps (`merge_quick_look`). A start opens a
/// file when any incoming path is not a folder.
pub(crate) fn startup_sessions(
    saved: Option<Session>,
    mode: StartupTabs,
    incoming: &[PathBuf],
    restarted: bool,
) -> (Option<Session>, Option<Session>) {
    let plan = startup_restore(mode, incoming.iter().any(|p| !p.is_dir()), restarted);
    match saved {
        Some(s) if !plan.tabs => (Some(drafts_only(&s)), plan.quick_look.then_some(s)),
        saved => (saved, None),
    }
}

fn has_draft(t: &TabState) -> bool {
    t.draft.is_some() || t.file_draft.is_some()
}

fn keep_used_groups(s: &mut Session, extra: &[crate::tabgroups::TabGroup]) {
    let mut groups = Vec::new();
    for g in s.groups.iter().chain(extra) {
        let used = s.tabs.iter().any(|t| t.group_id.as_deref() == Some(g.id.as_str()));
        if used && !groups.iter().any(|x: &crate::tabgroups::TabGroup| x.id == g.id) {
            groups.push(g.clone());
        }
    }
    s.groups = groups;
}

/// The saved session without its clean tabs: the library and every unsaved
/// draft still come back.
pub(crate) fn drafts_only(s: &Session) -> Session {
    let mut out = Session {
        active: None,
        active_ix: None,
        tabs: s.tabs.iter().filter(|t| has_draft(t)).cloned().collect(),
        ..s.clone()
    };
    keep_used_groups(&mut out, &[]);
    out
}

/// The session a quick-look window writes: the tabs, groups, active tab and
/// library tree state saved before it started, with this window's unsaved
/// drafts in place of (or after) the saved tab of the same note. Drafts saved
/// before the start came back into this window, so only `live` says whether
/// they are still unsaved.
pub(crate) fn merge_quick_look(kept: &Session, live: Option<Session>) -> Option<Session> {
    let live = live.unwrap_or_default();
    let mut tabs = Vec::new();
    let mut active_ix = None;
    for (ix, t) in kept.tabs.iter().enumerate() {
        if t.draft.is_some() {
            continue;
        }
        if kept.active_ix == Some(ix) {
            active_ix = Some(tabs.len());
        }
        tabs.push(TabState { file_draft: None, ..t.clone() });
    }
    for t in live.tabs.into_iter().filter(has_draft) {
        let same = if t.draft.is_none() {
            tabs.iter().position(|k: &TabState| !k.generated && same_path(&k.path, &t.path))
        } else {
            None
        };
        match same {
            Some(ix) => tabs[ix] = t,
            None => tabs.push(t),
        }
    }
    let root = kept.root.clone().or(live.root);
    if root.is_none() && tabs.is_empty() {
        return None;
    }
    let mut out = Session {
        root,
        active: kept.active.clone(),
        active_ix,
        groups: kept.groups.clone(),
        tabs,
        unlisted_open: kept.unlisted_open.clone(),
        focus_folder: kept.focus_folder.clone(),
        diagram_sizes: live.diagram_sizes,
    };
    keep_used_groups(&mut out, &live.groups);
    Some(out)
}

/// What keeping a quick-look window (`Shell::keep_window`) brings back: the
/// saved tabs that are not among its `open` files. Drafts are left out, as the
/// start already brought them into the window.
pub(crate) fn tabs_to_bring_back(kept: &Session, open: &[PathBuf]) -> Option<Session> {
    let mut s = merge_quick_look(kept, None)?;
    s.active_ix = None;
    s.tabs.retain(|t| !open.iter().any(|p| same_path(p, &t.path)));
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::Mode;
    use crate::session::{DraftState, FileDraftState};
    use crate::tabgroups::{GroupColor, TabGroup};

    fn tab(path: &str) -> TabState {
        TabState {
            path: PathBuf::from(path),
            mode: Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id: None,
            draft: None,
            file_draft: None,
        }
    }

    fn file_draft(path: &str, text: &str) -> TabState {
        TabState {
            file_draft: Some(FileDraftState { text: text.into(), base: "old".into() }),
            ..tab(path)
        }
    }

    fn untitled(title: &str) -> TabState {
        TabState {
            draft: Some(DraftState { title: title.into(), text: "new".into(), base: String::new() }),
            ..tab(title)
        }
    }

    fn group(id: &str) -> TabGroup {
        TabGroup { id: id.into(), name: id.into(), color: GroupColor::ALL[0], collapsed: false }
    }

    fn saved() -> Session {
        let mut a = tab("lib/a.md");
        a.group_id = Some("g1".into());
        Session {
            root: Some(PathBuf::from("lib")),
            active: Some(PathBuf::from("lib/c.md")),
            active_ix: Some(3),
            groups: vec![group("g1"), group("g2")],
            tabs: vec![a, file_draft("lib/b.md", "edited"), untitled("Untitled 1"), tab("lib/c.md")],
            unlisted_open: vec![PathBuf::from("lib/u")],
            focus_folder: Some(PathBuf::from("lib/f")),
            diagram_sizes: Vec::new(),
        }
    }

    #[test]
    fn each_mode_decides_what_a_start_restores() {
        let all = StartupRestore { tabs: true, quick_look: false };
        let drafts = StartupRestore { tabs: false, quick_look: false };
        let look = StartupRestore { tabs: false, quick_look: true };
        assert_eq!(startup_restore(StartupTabs::Always, true, false), all);
        assert_eq!(startup_restore(StartupTabs::NotForFiles, false, false), all);
        assert_eq!(startup_restore(StartupTabs::NotForFiles, true, false), look);
        assert_eq!(startup_restore(StartupTabs::Never, false, false), drafts);
        for mode in StartupTabs::ALL {
            assert_eq!(startup_restore(mode, true, true), all, "restart {mode:?}");
        }
    }

    #[test]
    fn a_file_start_restores_drafts_and_keeps_the_saved_session() {
        let dir = std::env::temp_dir();
        let file = vec![dir.join("startup-tabs-note.md")];
        let folder = vec![dir.clone()];
        let (s, kept) = startup_sessions(Some(saved()), StartupTabs::NotForFiles, &file, false);
        assert_eq!(s.unwrap().tabs.len(), 2);
        assert_eq!(kept, Some(saved()));
        for incoming in [&folder, &Vec::new()] {
            let (s, kept) = startup_sessions(Some(saved()), StartupTabs::NotForFiles, incoming, false);
            assert_eq!((s, kept), (Some(saved()), None));
        }
        let (s, kept) = startup_sessions(Some(saved()), StartupTabs::Never, &folder, false);
        assert_eq!((s.unwrap().tabs.len(), kept), (2, None));
        assert_eq!(startup_sessions(None, StartupTabs::Never, &file, false), (None, None));
    }

    #[test]
    fn drafts_only_keeps_library_and_unsaved_work() {
        let s = drafts_only(&saved());
        assert_eq!(s.root, Some(PathBuf::from("lib")));
        let paths: Vec<_> = s.tabs.iter().map(|t| t.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, ["lib/b.md", "Untitled 1"]);
        assert!(s.groups.is_empty());
        assert_eq!((s.active, s.active_ix), (None, None));
    }

    #[test]
    fn quick_look_keeps_saved_tabs_and_takes_live_drafts() {
        let kept = saved();
        // The quick look opened x.md and d.md, kept editing b.md and saved the
        // untitled draft, and started a new untitled draft in group g3.
        let mut new_draft = untitled("Untitled 2");
        new_draft.group_id = Some("g3".into());
        let live = Session {
            root: Some(PathBuf::from("lib")),
            active: Some(PathBuf::from("x.md")),
            active_ix: Some(0),
            groups: vec![group("g3")],
            tabs: vec![tab("x.md"), file_draft("lib/b.md", "edited more"), tab("lib/d.md"), new_draft],
            unlisted_open: Vec::new(),
            focus_folder: None,
            diagram_sizes: vec![(1, 2, 3.0, 4.0)],
        };
        let s = merge_quick_look(&kept, Some(live)).unwrap();
        let paths: Vec<_> = s.tabs.iter().map(|t| t.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, ["lib/a.md", "lib/b.md", "lib/c.md", "Untitled 2"]);
        assert_eq!(s.tabs[1].file_draft.as_ref().unwrap().text, "edited more");
        assert_eq!(s.active_ix, Some(2));
        assert_eq!(s.active, Some(PathBuf::from("lib/c.md")));
        let ids: Vec<_> = s.groups.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["g1", "g3"]);
        assert_eq!(s.unlisted_open, kept.unlisted_open);
        assert_eq!(s.focus_folder, kept.focus_folder);
        assert_eq!(s.diagram_sizes, vec![(1, 2, 3.0, 4.0)]);
    }

    #[test]
    fn keeping_the_window_brings_back_saved_tabs_not_open_in_it() {
        let s = tabs_to_bring_back(&saved(), &[PathBuf::from("lib/a.md"), PathBuf::from("x.md")]).unwrap();
        let paths: Vec<_> = s.tabs.iter().map(|t| t.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, ["lib/b.md", "lib/c.md"]);
        assert!(s.tabs.iter().all(|t| !has_draft(t)));
        assert_eq!(s.groups, vec![group("g1")]);
        assert_eq!((s.active, s.active_ix), (Some(PathBuf::from("lib/c.md")), None));
        assert_eq!(tabs_to_bring_back(&Session::default(), &[]), None);
    }

    #[test]
    fn quick_look_drops_a_draft_resolved_in_the_window() {
        let s = merge_quick_look(&saved(), None).unwrap();
        assert!(s.tabs.iter().all(|t| !has_draft(t)));
        assert_eq!(s.tabs.len(), 3);
        assert_eq!(merge_quick_look(&Session::default(), None), None);
    }
}
