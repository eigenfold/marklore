//! Outgoing link status of the note open in an editor (the broken-link marks).
//!
//! Links to a heading of the note itself are checked against its document on
//! the UI thread. Every other link needs the library index and the disk (does
//! the file exist, does it have the anchor), so `FileLinkCheck` runs on the
//! background executor and its result is applied afterwards: render never
//! touches the disk (ARCHITECTURE.md "Side effects"). The check reads the index
//! under a short lock and releases it before any disk probe, and stops between
//! links once its `CheckHandle` is dropped (editor closed, check replaced).
//! In-note marks are published at once, without waiting for it; the result is
//! dropped when the index changed meanwhile (`LibraryIndex::store_rev`). Text
//! layouts take the marks as `BrokenMarks`, keyed by the destinations.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use gpui::Task;
use marklore_core::Document;
use marklore_core::backlinks::{parse_line_col_anchor, resolve_note_link};
use marklore_core::linktarget::{LinkTarget, Place};
use marklore_index::store::Store;

use super::{LinkStatus, store_read};
use crate::links::AnchorLookup;

/// Every link destination in `doc`, each once, in document order.
pub(super) fn collect_note_hrefs(doc: &Document) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut seen = HashSet::new();
    for path in doc.text_paths() {
        if let Some(flat) = doc.flat(&path) {
            for (_, meta) in flat.link_ranges() {
                if !meta.dest.is_empty() && seen.insert(meta.dest.clone()) {
                    hrefs.push(meta.dest);
                }
            }
        }
    }
    hrefs
}

/// Status of a link to an anchor in the note itself (`#...`, or `<#...>` as
/// the link editor writes it), from its document alone; `None` for a link that leaves the note.
pub(super) fn anchor_status(
    anchors: &AnchorLookup,
    footnotes: Option<&marklore_core::footnotes::FootnoteIndex>,
    href: &str,
) -> Option<LinkStatus> {
    let link = LinkTarget::read(href);
    if link.place != Place::Own {
        return None;
    }
    let dec = link.anchor.unwrap_or_default();
    if dec.is_empty() || parse_line_col_anchor(&dec).is_some() {
        return Some(LinkStatus::Ok);
    }
    if footnotes.is_some_and(|fns| fns.has_anchor(&dec)) {
        return Some(LinkStatus::Ok);
    }
    Some(if anchors.path(&dec).is_some() { LinkStatus::Ok } else { LinkStatus::MissingAnchor })
}

/// One link that leaves the note: the file it points to, the anchor it needs
/// (empty: none) and whether the index knew that file to have it.
pub(super) struct LinkProbe {
    href: String,
    file: PathBuf,
    anchor: String,
    indexed: Option<bool>,
}

/// Memory only (`from` and the index): the probe for `href`, or `None` when
/// the link is fine without looking at the disk.
pub(super) fn link_probe(store: &Store, from: &Path, href: &str) -> Option<LinkProbe> {
    let link = LinkTarget::read(href);
    if link.place == Place::Own && link.anchor.is_none() {
        return None;
    }
    let (file, frag) = resolve_note_link(from, href)?;
    let anchor = if frag.is_empty() || parse_line_col_anchor(&frag).is_some() {
        String::new()
    } else {
        frag
    };
    let indexed = (!anchor.is_empty())
        .then(|| store.get(&file.to_string_lossy()).map(|n| n.has_anchor(&anchor)))
        .flatten();
    Some(LinkProbe { href: href.to_string(), file, anchor, indexed })
}

impl LinkProbe {
    /// Disk: does the file exist, and (when the index did not know it) does it have the anchor.
    pub(super) fn status(&self) -> LinkStatus {
        #[cfg(test)]
        if let Some(st) = probe_hook::call(self) {
            return st;
        }
        if !self.file.is_file() {
            return LinkStatus::MissingFile;
        }
        if self.anchor.is_empty() {
            return LinkStatus::Ok;
        }
        if let Some(has) = self.indexed {
            return if has { LinkStatus::Ok } else { LinkStatus::MissingAnchor };
        }
        if let Ok(text) = marklore_core::library::read_text_capped(&self.file) {
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            let parsed = marklore_index::parse::parse_note(text, &self.file.to_string_lossy());
            return if parsed.has_anchor(&self.anchor) {
                LinkStatus::Ok
            } else {
                LinkStatus::MissingAnchor
            };
        }
        LinkStatus::Ok
    }
}

/// Status of a link from `from`, matching `desktop/link-index.mjs::status`.
#[cfg(test)]
pub(crate) fn store_link_status(store: &Store, from: &Path, href: &str) -> LinkStatus {
    link_probe(store, from, href).map_or(LinkStatus::Ok, |p| p.status())
}

/// Status of a link from `from`, in two parts: the index is read here (memory
/// only, under a short lock), and the returned job probes the disk, to run on
/// the background executor; a scan batch never waits on the disk.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(super) fn link_status_job(store: &RwLock<Store>, from: &Path, href: &str) -> impl FnOnce() -> LinkStatus + Send + use<> {
    let probe = link_probe(&store_read(store), from, href);
    move || probe.map_or(LinkStatus::Ok, |p| p.status())
}

/// The links of one note that leave it, to look up in the library index (or,
/// without one, on disk alone).
pub(super) struct FileLinkCheck {
    pub(super) from: PathBuf,
    pub(super) store: Option<Arc<RwLock<Store>>>,
    pub(super) hrefs: Vec<String>,
    pub(super) cancel: Arc<AtomicBool>,
}

impl FileLinkCheck {
    /// Off the UI thread: the links whose status is not `Ok`.
    pub(super) fn run(self) -> Vec<(String, LinkStatus)> {
        self.run_with(LinkProbe::status)
    }

    fn run_with(self, mut probe: impl FnMut(&LinkProbe) -> LinkStatus) -> Vec<(String, LinkStatus)> {
        let probes: Vec<LinkProbe> = {
            let empty = Store::default();
            let guard = self.store.as_ref().map(|s| store_read(s));
            let store = guard.as_deref().unwrap_or(&empty);
            self.hrefs.iter().filter_map(|h| link_probe(store, &self.from, h)).collect()
        };
        let mut out = Vec::new();
        for p in probes {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            let st = probe(&p);
            if st != LinkStatus::Ok {
                out.push((p.href, st));
            }
        }
        out
    }
}

/// The link destinations an editor marks broken, as a block layout depends on
/// them: the cache shared by every tab keys layouts by the destinations
/// themselves, so two notes with the same paragraph never share their marks.
#[derive(Clone, Default)]
pub(crate) struct BrokenMarks {
    dests: Option<Rc<HashSet<String>>>,
    key: u64,
}

impl BrokenMarks {
    /// `key` is `key_of(dests)`, kept by the editor so a lookup does not hash the set again.
    pub(crate) fn new(dests: &Rc<HashSet<String>>, key: u64) -> Self {
        if dests.is_empty() {
            Self::default()
        } else {
            Self { dests: Some(Rc::clone(dests)), key }
        }
    }

    pub(crate) fn key_of(dests: &HashSet<String>) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut sorted: Vec<&String> = dests.iter().collect();
        sorted.sort_unstable();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sorted.hash(&mut h);
        h.finish()
    }

    pub(crate) fn dests(&self) -> Option<&Rc<HashSet<String>>> {
        self.dests.as_ref()
    }

    pub(crate) fn key(&self) -> u64 {
        self.key
    }

    /// Whether a layout drawn with `self` shows the marks `other` asks for.
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.key == other.key
            && match (&self.dests, &other.dests) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a == b,
                _ => false,
            }
    }
}

/// A running `FileLinkCheck`: dropping it (editor closed, check replaced)
/// stops the worker at the next link and drops the result.
pub(super) struct CheckHandle {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl CheckHandle {
    pub(super) fn new(cancel: Arc<AtomicBool>, task: Task<()>) -> Self {
        CheckHandle { cancel, _task: task }
    }
}

impl Drop for CheckHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Tests: stands in for the disk in `LinkProbe::status` on this thread (the
/// test executor runs background tasks on it); `None` falls through to the disk.
#[cfg(test)]
pub(super) mod probe_hook {
    use std::cell::RefCell;

    use super::{LinkProbe, LinkStatus};

    type Hook = Box<dyn FnMut(&LinkProbe) -> Option<LinkStatus>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Installs `hook` until the returned guard drops.
    pub(in crate::backlinks) fn set(hook: impl FnMut(&LinkProbe) -> Option<LinkStatus> + 'static) -> Guard {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        Guard
    }

    /// Runs the hook outside the slot's borrow, so it may drop a `CheckHandle`.
    pub(super) fn call(p: &LinkProbe) -> Option<LinkStatus> {
        let mut hook = HOOK.with(|h| h.borrow_mut().take())?;
        let st = hook(p);
        HOOK.with(|h| {
            let mut slot = h.borrow_mut();
            if slot.is_none() {
                *slot = Some(hook);
            }
        });
        st
    }

    pub(in crate::backlinks) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|h| *h.borrow_mut() = None);
        }
    }
}

#[cfg(test)]
impl LinkProbe {
    pub(super) fn href(&self) -> &str {
        &self.href
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn check(store: Option<Arc<RwLock<Store>>>, hrefs: &[&str]) -> FileLinkCheck {
        FileLinkCheck {
            from: PathBuf::from("/lib/note.md"),
            store,
            hrefs: hrefs.iter().map(|h| h.to_string()).collect(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn disk_probes_run_without_the_index_lock() {
        let store = Arc::new(RwLock::new(Store::default()));
        let c = check(Some(store.clone()), &["a.md", "b.md#part", "https://example.com"]);
        let mut probed = Vec::new();
        let out = c.run_with(|p| {
            // An index batch applied on the UI thread takes the write lock: it must not wait.
            assert!(store.try_write().is_ok(), "index lock held while probing {}", p.href);
            probed.push(p.href.clone());
            LinkStatus::MissingFile
        });
        assert_eq!(probed, vec!["a.md", "b.md#part"]);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn a_dropped_check_stops_between_links() {
        let c = check(None, &["a.md", "b.md", "c.md"]);
        let cancel = c.cancel.clone();
        let calls = Cell::new(0);
        let out = c.run_with(|_| {
            calls.set(calls.get() + 1);
            cancel.store(true, Ordering::Relaxed);
            LinkStatus::MissingFile
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(out.len(), 1);
    }

    /// `LibraryIndex::link_status_job` (the `srcwiring-state` step): the UI thread reads the
    /// index only; the job probes the disk, after the index lock is released.
    #[test]
    fn a_link_status_job_probes_the_disk_only_when_run() {
        let store = Arc::new(RwLock::new(Store::default()));
        let probed = std::rc::Rc::new(Cell::new(0));
        let (seen, held) = (probed.clone(), store.clone());
        let _hook = probe_hook::set(move |p| {
            assert!(held.try_write().is_ok(), "index lock held while probing {}", p.href());
            seen.set(seen.get() + 1);
            Some(LinkStatus::MissingFile)
        });
        let job = link_status_job(&store, Path::new("/lib/note.md"), "a.md");
        assert_eq!(probed.get(), 0, "the disk was probed before the job ran");
        assert_eq!(job(), LinkStatus::MissingFile);
        assert_eq!(probed.get(), 1);
    }

    /// `<#draft>` (as the link box stores a destination typed in angle brackets) is an
    /// anchor in the note itself, decided from the document as `#draft` is, never by the file check.
    #[test]
    fn an_angle_wrapped_in_note_anchor_is_checked_against_the_document() {
        let linked = |text: &str| {
            let mut doc = Document::open(text);
            assert!(doc.set_link(&marklore_core::edit::TextPath::top(1), 0, 1, "<#draft>", ""));
            doc
        };
        let (before, after) = (linked("# Note\n\nd\n"), linked("# Note\n\nd\n\n## Draft\n"));
        assert_eq!(collect_note_hrefs(&before), vec!["<#draft>".to_string()]);
        for href in ["<#draft>", " <#draft> ", "#draft"] {
            assert_eq!(anchor_status(&AnchorLookup::new(&before), None, href), Some(LinkStatus::MissingAnchor), "{href}");
            assert_eq!(anchor_status(&AnchorLookup::new(&after), None, href), Some(LinkStatus::Ok), "{href}");
        }
        assert_eq!(anchor_status(&AnchorLookup::new(&after), None, "<draft.md#draft>"), None);

        let with_fn = Document::open("# Note\n\nBody^[one].\n");
        let fns = marklore_core::footnotes::FootnoteIndex::build(&with_fn);
        let lookup = AnchorLookup::new(&with_fn);
        assert_eq!(anchor_status(&lookup, Some(&fns), "#fn1"), Some(LinkStatus::Ok));
        assert_eq!(anchor_status(&lookup, Some(&fns), "#fnref1"), Some(LinkStatus::Ok));
        assert_eq!(anchor_status(&lookup, Some(&fns), "#fn2"), Some(LinkStatus::MissingAnchor));
        assert_eq!(anchor_status(&lookup, Some(&fns), "#fn-missing"), Some(LinkStatus::MissingAnchor));
    }

    /// Dropping a real handle while a probe runs stops the worker before the next link.
    #[test]
    fn dropping_the_handle_during_a_probe_stops_the_check() {
        let c = check(None, &["a.md", "b.md", "c.md"]);
        let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(CheckHandle::new(c.cancel.clone(), Task::ready(())))));
        let calls = std::rc::Rc::new(Cell::new(0));
        let (seen, handle) = (calls.clone(), slot.clone());
        let _hook = probe_hook::set(move |_| {
            seen.set(seen.get() + 1);
            drop(handle.borrow_mut().take());
            Some(LinkStatus::MissingFile)
        });
        let out = c.run();
        assert_eq!(calls.get(), 1);
        assert_eq!(out.len(), 1);
    }
}
