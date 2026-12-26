//! Events emitted by `Editor` for `Shell` to consume after the editor lease
//! ends (`ARCHITECTURE.md` "No reentrancy"), plus a lease-depth counter that
//! asserts no `Shell` event handler runs inline inside an `Editor` lease.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{App, ClickEvent, Modifiers, MouseButton, MouseDownEvent, StatefulInteractiveElement, Window};
use marklore_core::backlinks::RepairAction;
use marklore_core::outline::OutlineItem;

use crate::history::NavAnchor;

/// What `Shell::open_target` opens.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OpenTarget {
    Note {
        path: PathBuf,
        anchor: Option<String>,
    },
    /// The folder's index page, or its generated contents when it has none.
    Folder(PathBuf),
}

impl OpenTarget {
    pub(crate) fn note(path: &Path) -> Self {
        Self::Note { path: path.to_owned(), anchor: None }
    }
}

/// Where the user asked for it: as notes open here, or in a tab of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenDisposition {
    Default,
    NewTab,
}

impl OpenDisposition {
    /// Ctrl (⌘) asks for a new tab.
    pub(crate) fn of(modifiers: &Modifiers) -> Self {
        if modifiers.control || modifiers.platform { Self::NewTab } else { Self::Default }
    }

    /// So does the middle button.
    pub(crate) fn of_click(ev: &ClickEvent) -> Self {
        if ev.is_middle_click() { Self::NewTab } else { Self::of(&ev.modifiers()) }
    }

    pub(crate) fn of_press(ev: &MouseDownEvent) -> Self {
        if ev.button == MouseButton::Middle { Self::NewTab } else { Self::of(&ev.modifiers) }
    }
}

/// `el` opens a note: `open` runs for a click and for the middle button.
pub(crate) fn on_open_click<E: StatefulInteractiveElement>(
    el: E,
    open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> E {
    let open = Rc::new(open);
    let middle = open.clone();
    el.on_click(move |ev, window, cx| open(ev, window, cx)).on_aux_click(move |ev, window, cx| {
        if ev.is_middle_click() {
            cx.stop_propagation();
            middle(ev, window, cx);
        }
    })
}

/// Events `Editor` emits to its owning `Shell` via `gpui::EventEmitter`.
/// GPUI delivers these from `flush_effects` after the emitting `Editor` lease
/// has ended, eliminating inline `Editor -> Shell` double-lease paths.
pub(crate) enum EditorEvent {
    LibraryCreated(PathBuf),
    RepairRequest {
        note_path: PathBuf,
        href: String,
        target: PathBuf,
        action: RepairAction,
        message: String,
    },
    SaveRequest,
    Open {
        target: OpenTarget,
        disposition: OpenDisposition,
    },
    HeadingJump {
        origin: NavAnchor,
        dest: NavAnchor,
    },
    OutlineItems(Rc<Vec<OutlineItem>>),
    OutlineSpy(Option<usize>),
    ManualScroll,
    /// The note's own keys or wheel changed the text size, which all notes share.
    Zoomed,
}

impl EditorEvent {
    pub(crate) fn needs_window(&self) -> bool {
        matches!(
            self,
            Self::RepairRequest { .. }
                | Self::SaveRequest
                | Self::Open { .. }
        )
    }

    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::LibraryCreated(_) => "LibraryCreated",
            Self::RepairRequest { .. } => "RepairRequest",
            Self::SaveRequest => "SaveRequest",
            Self::Open { .. } => "Open",
            Self::HeadingJump { .. } => "HeadingJump",
            Self::OutlineItems(_) => "OutlineItems",
            Self::OutlineSpy(_) => "OutlineSpy",
            Self::ManualScroll => "ManualScroll",
            Self::Zoomed => "Zoomed",
        }
    }
}

thread_local! {
    static EDITOR_LEASE_DEPTH: Cell<usize> = const { Cell::new(0) };
}

static DELIVERED_EDITOR_EVENTS: AtomicU64 = AtomicU64::new(0);
static INLINE_SHELL_UPDATES: AtomicU64 = AtomicU64::new(0);

/// RAII guard marking an active `Editor` lease on the UI thread.
pub(crate) struct EditorLeaseGuard {
    _private: (),
}

impl Drop for EditorLeaseGuard {
    fn drop(&mut self) {
        EDITOR_LEASE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

pub(crate) fn enter_editor_lease() -> EditorLeaseGuard {
    EDITOR_LEASE_DEPTH.with(|d| d.set(d.get() + 1));
    EditorLeaseGuard { _private: () }
}

pub(crate) fn editor_lease_depth() -> usize {
    EDITOR_LEASE_DEPTH.with(Cell::get)
}

fn trace_editor_events_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MARKLORE_TRACE_EDITOR_EVENTS").is_some_and(|v| v == "1"))
}

fn check_event_delivery(depth: usize) -> bool {
    DELIVERED_EDITOR_EVENTS.fetch_add(1, Ordering::Relaxed);
    if depth > 0 {
        INLINE_SHELL_UPDATES.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    true
}

/// Records an `EditorEvent` delivery into `Shell` and asserts in debug builds
/// that no `Editor` lease is active on the current thread.
pub(crate) fn record_shell_event_delivery(kind: &'static str) {
    let depth = editor_lease_depth();
    let ok = check_event_delivery(depth);
    let inline = INLINE_SHELL_UPDATES.load(Ordering::Relaxed);
    let total = DELIVERED_EDITOR_EVENTS.load(Ordering::Relaxed);
    if trace_editor_events_enabled() || !ok {
        crate::log(&format!(
            "editor-event {kind} lease_depth={depth} inline_shell_updates={inline} total={total}"
        ));
    }
    debug_assert!(
        ok,
        "Shell handled EditorEvent::{kind} inline inside an Editor lease (depth={depth})"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_window_requirements_and_names() {
        let created = EditorEvent::LibraryCreated(PathBuf::from("a.md"));
        assert!(!created.needs_window());
        assert_eq!(created.kind_name(), "LibraryCreated");

        let repair = EditorEvent::RepairRequest {
            note_path: PathBuf::from("a.md"),
            href: "b.md".into(),
            target: PathBuf::from("b.md"),
            action: RepairAction::Create,
            message: "created".into(),
        };
        assert!(repair.needs_window());
        assert_eq!(repair.kind_name(), "RepairRequest");

        assert!(EditorEvent::SaveRequest.needs_window());
        assert_eq!(EditorEvent::SaveRequest.kind_name(), "SaveRequest");

        let targets = [
            OpenTarget::Note { path: PathBuf::from("b.md"), anchor: Some("sec".into()) },
            OpenTarget::Folder(PathBuf::from("dir")),
        ];
        for target in targets {
            let open = EditorEvent::Open { target, disposition: OpenDisposition::Default };
            assert!(open.needs_window());
            assert_eq!(open.kind_name(), "Open");
        }

        let nav = NavAnchor { block: 0, in_source: false, offset_y: 0.0, caret_path: None, caret_at: 0, target_id: None };
        let jump = EditorEvent::HeadingJump { origin: nav.clone(), dest: nav };
        assert!(!jump.needs_window());
        assert_eq!(jump.kind_name(), "HeadingJump");

        let outline = EditorEvent::OutlineItems(Rc::new(Vec::new()));
        assert!(!outline.needs_window());
        assert_eq!(outline.kind_name(), "OutlineItems");

        let spy = EditorEvent::OutlineSpy(Some(2));
        assert!(!spy.needs_window());
        assert_eq!(spy.kind_name(), "OutlineSpy");

        assert!(!EditorEvent::ManualScroll.needs_window());
        assert_eq!(EditorEvent::ManualScroll.kind_name(), "ManualScroll");

        assert!(!EditorEvent::Zoomed.needs_window());
        assert_eq!(EditorEvent::Zoomed.kind_name(), "Zoomed");
    }

    #[test]
    fn lease_guard_tracks_nested_depth_and_flags_inline_updates() {
        assert_eq!(editor_lease_depth(), 0);
        let inline_before = INLINE_SHELL_UPDATES.load(Ordering::Relaxed);
        let delivered_before = DELIVERED_EDITOR_EVENTS.load(Ordering::Relaxed);

        // Post-lease delivery: depth is 0 -> ok, inline counter unchanged.
        assert!(check_event_delivery(editor_lease_depth()));
        assert_eq!(INLINE_SHELL_UPDATES.load(Ordering::Relaxed), inline_before);
        assert_eq!(DELIVERED_EDITOR_EVENTS.load(Ordering::Relaxed), delivered_before + 1);

        {
            let _g1 = enter_editor_lease();
            assert_eq!(editor_lease_depth(), 1);
            {
                let _g2 = enter_editor_lease();
                assert_eq!(editor_lease_depth(), 2);
                // Delivery inside a lease must be flagged as inline.
                assert!(!check_event_delivery(editor_lease_depth()));
                assert_eq!(INLINE_SHELL_UPDATES.load(Ordering::Relaxed), inline_before + 1);
            }
            assert_eq!(editor_lease_depth(), 1);
        }
        assert_eq!(editor_lease_depth(), 0);

        // After the lease ends, delivery is clean again.
        assert!(check_event_delivery(editor_lease_depth()));
        assert_eq!(INLINE_SHELL_UPDATES.load(Ordering::Relaxed), inline_before + 1);
    }
}
