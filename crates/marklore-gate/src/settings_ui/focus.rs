use std::rc::Rc;

use gpui::{App, Context, Focusable, KeyBinding, KeyDownEvent, Window, actions};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::shell::Shell;

use super::{PageId, SettingsPanelState};

actions!(settings_ui, [SettingsShiftTab]);

struct SettingsKeysBound;
impl gpui::Global for SettingsKeysBound {}

/// Binds `Shift+Tab` inside `SettingsSearch` so it overrides `find.rs`
/// and moves keyboard focus backward out of the search box.
pub fn bind_keys(cx: &mut App) {
    if cx.has_global::<SettingsKeysBound>() {
        return;
    }
    cx.set_global(SettingsKeysBound);
    crate::keys::bind_keys(cx, [KeyBinding::new(
        "shift-tab",
        SettingsShiftTab,
        Some("SettingsSearch"),
    )]);
}

pub(super) type ActivateFn = Rc<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FocusTarget {
    Close,
    Search,
    SearchClear,
    Nav(PageId),
    SearchHit { page: PageId, key: &'static str },
    GroupToggle(&'static str),
    Info(&'static str),
    Switch(&'static str),
    Select(&'static str),
    StepperOut(&'static str),
    StepperReset(&'static str),
    StepperIn(&'static str),
    Button(String),
    TemplateInput,
    AiLibrarySwitch(usize),
}

impl FocusTarget {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn id_str(&self) -> String {
        match self {
            Self::Close => "close".to_string(),
            Self::Search => "search".to_string(),
            Self::SearchClear => "search-clear".to_string(),
            Self::Nav(p) => format!("nav:{}", p.id()),
            Self::SearchHit { key, .. } => format!("hit:{key}"),
            Self::GroupToggle(id) => format!("group:{id}"),
            Self::Info(k) => format!("info:{k}"),
            Self::Switch(k) => format!("switch:{k}"),
            Self::Select(k) => format!("select:{k}"),
            Self::StepperOut(k) => format!("{k}-out"),
            Self::StepperReset(k) => format!("{k}-reset"),
            Self::StepperIn(k) => format!("{k}-in"),
            Self::Button(id) => format!("btn:{id}"),
            Self::TemplateInput => "template-input".to_string(),
            Self::AiLibrarySwitch(ix) => format!("ai-lib:{ix}"),
        }
    }

    pub(crate) fn is_info(&self) -> bool {
        matches!(self, Self::Info(_))
    }

    pub(crate) fn info_key(&self) -> Option<&'static str> {
        match self {
            Self::Info(k) => Some(k),
            _ => None,
        }
    }

    pub(crate) fn is_page_control(&self) -> bool {
        !matches!(
            self,
            Self::Close | Self::Search | Self::SearchClear | Self::Nav(_)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingFocus {
    FirstPageControl,
    RowControl(&'static str),
}

#[derive(Clone)]
pub(super) struct FocusEntry {
    pub target: FocusTarget,
    pub row_key: Option<&'static str>,
    pub activate: Option<ActivateFn>,
}

#[derive(Default)]
pub(super) struct FocusState {
    pub current: Option<FocusTarget>,
    pub pending: Option<PendingFocus>,
    pub order: Vec<FocusEntry>,
}

impl FocusState {
    pub(super) fn focused_row_key(&self) -> Option<&'static str> {
        let cur = self.current.as_ref()?;
        self.order.iter().find(|e| &e.target == cur).and_then(|e| e.row_key)
    }
}

/// Collects enabled Settings controls in the exact order they are drawn so
/// `Tab`/`Shift+Tab` traversal and visual focus rings share one source of truth.
pub(super) struct FocusCollector {
    pub active_enabled: bool,
    pub entries: Vec<FocusEntry>,
    pub active: Option<FocusTarget>,
    pub pending: Option<PendingFocus>,
    pub scroll_key: Option<&'static str>,
}

impl FocusCollector {
    pub fn from_panel(
        panel: &SettingsPanelState,
        search_focused: bool,
        template_focused: bool,
    ) -> Self {
        let st = panel.focus.borrow();
        let active = if st.pending.is_some() {
            st.current.clone()
        } else if search_focused {
            Some(FocusTarget::Search)
        } else if template_focused {
            Some(FocusTarget::TemplateInput)
        } else {
            st.current.clone()
        };
        Self {
            active_enabled: true,
            entries: Vec::new(),
            active,
            pending: st.pending,
            scroll_key: None,
        }
    }

    /// Throwaway collector used for non-interactive control previews inside
    /// search-hit rows so they do not register into the page focus order.
    pub fn inactive() -> Self {
        Self {
            active_enabled: false,
            entries: Vec::new(),
            active: None,
            pending: None,
            scroll_key: None,
        }
    }

    pub fn register(
        &mut self,
        target: FocusTarget,
        row_key: Option<&'static str>,
        activate: Option<ActivateFn>,
    ) -> bool {
        if !self.active_enabled {
            return false;
        }
        if let Some(pending) = self.pending {
            let matched = match pending {
                PendingFocus::FirstPageControl => target.is_page_control() && !target.is_info(),
                PendingFocus::RowControl(k) => row_key == Some(k) && !target.is_info(),
            };
            if matched {
                self.active = Some(target.clone());
                self.pending = None;
                self.scroll_key = row_key;
            }
        }
        let focused = self.active.as_ref() == Some(&target);
        self.entries.push(FocusEntry {
            target,
            row_key,
            activate,
        });
        focused
    }

    fn resolve_fallback(&mut self, active_page: PageId) -> bool {
        if let Some(pending) = self.pending.take() {
            let fallback = match pending {
                PendingFocus::FirstPageControl => self
                    .entries
                    .iter()
                    .find(|e| e.target.is_page_control())
                    .map(|e| (e.target.clone(), e.row_key)),
                PendingFocus::RowControl(k) => self
                    .entries
                    .iter()
                    .find(|e| e.row_key == Some(k))
                    .map(|e| (e.target.clone(), e.row_key)),
            };
            let (target, row_key) = fallback.unwrap_or((FocusTarget::Nav(active_page), None));
            self.scroll_key = row_key;
            self.active = Some(target);
            return true;
        }
        false
    }

    pub fn finish(mut self, panel: &SettingsPanelState, window: &mut Window) {
        let fell_back = self.resolve_fallback(panel.active_page);
        if let Some(cur) = &self.active
            && !self.entries.iter().any(|e| &e.target == cur)
        {
            self.active = None;
        }
        if fell_back {
            window.refresh();
        }
        if let Some(key) = self.scroll_key {
            *panel.pending_scroll_row.borrow_mut() = Some(key);
        }
        let mut st = panel.focus.borrow_mut();
        st.order = self.entries;
        st.current = self.active;
        st.pending = None;
    }
}

pub(super) fn step_index(len: usize, current: Option<usize>, back: bool) -> Option<usize> {
    step_list_cursor(current, ListStep::By(if back { -1 } else { 1 }), len, |_| true, ListEdge::Wrap)
}

pub(super) fn step_nav_page(pages: &[PageId], current: PageId, down: bool) -> Option<PageId> {
    let cur = pages.iter().position(|&p| p == current);
    step_index(pages.len(), cur, !down).map(|ix| pages[ix])
}

pub(super) fn step_select_option(disabled: &[bool], current: usize, down: bool) -> Option<usize> {
    let step = ListStep::By(if down { 1 } else { -1 });
    step_list_cursor(Some(current), step, disabled.len(), |i| !disabled[i], ListEdge::Wrap)
}

pub(super) fn edge_select_option(disabled: &[bool], last: bool) -> Option<usize> {
    step_list_cursor(None, ListStep::Edge(last), disabled.len(), |i| !disabled[i], ListEdge::Wrap)
}

pub(crate) fn current_focus_target(
    shell: &Shell,
    window: &Window,
    cx: &App,
) -> Option<FocusTarget> {
    let panel = shell.settings_panel.as_ref()?;
    if shell.settings_search.read(cx).is_focused(window) {
        return Some(FocusTarget::Search);
    }
    if panel
        .template_input
        .as_ref()
        .is_some_and(|t| t.read(cx).is_focused(window))
    {
        return Some(FocusTarget::TemplateInput);
    }
    panel.focus.borrow().current.clone()
}

pub(crate) fn apply_focus_target(
    shell: &mut Shell,
    target: FocusTarget,
    row_key: Option<&'static str>,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    let prev_info = shell
        .settings_panel
        .as_ref()
        .and_then(|p| p.focus.borrow().current.as_ref().and_then(FocusTarget::info_key));
    if prev_info.is_some() && prev_info != target.info_key()
        && let Some(prev) = prev_info
    {
        shell.hide_settings_info(prev, cx);
    }

    let search_fh = shell.settings_search.read(cx).focus_handle(cx);
    let template_fh = shell
        .settings_panel
        .as_ref()
        .and_then(|p| p.template_input.as_ref().map(|t| t.read(cx).focus.clone()));
    let dialog_fh = shell.settings_focus_handle();

    match &target {
        FocusTarget::Search => window.focus(&search_fh, cx),
        FocusTarget::TemplateInput => {
            if let Some(fh) = template_fh {
                window.focus(&fh, cx);
            } else {
                window.focus(&dialog_fh, cx);
            }
        }
        _ => window.focus(&dialog_fh, cx),
    }

    if let Some(panel) = &shell.settings_panel {
        {
            let mut st = panel.focus.borrow_mut();
            st.current = Some(target.clone());
            st.pending = None;
        }
        if let Some(k) = row_key {
            *panel.pending_scroll_row.borrow_mut() = Some(k);
        }
    }

    if let Some(info_k) = target.info_key() {
        shell.show_settings_info(info_k, false, cx);
    }
    cx.notify();
}

pub(crate) fn tab_settings(
    shell: &mut Shell,
    back: bool,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if let Some(panel) = &mut shell.settings_panel
        && panel.open_select.take().is_some()
    {
        cx.notify();
    }
    let cur = current_focus_target(shell, window, cx);
    let next = {
        let Some(panel) = &shell.settings_panel else {
            return;
        };
        let st = panel.focus.borrow();
        let cur_ix = cur
            .as_ref()
            .and_then(|c| st.order.iter().position(|e| &e.target == c));
        step_index(st.order.len(), cur_ix, back)
            .map(|ix| (st.order[ix].target.clone(), st.order[ix].row_key))
    };
    if let Some((target, row_key)) = next {
        apply_focus_target(shell, target, row_key, window, cx);
    }
}

pub(crate) fn on_key_down(
    shell: &mut Shell,
    ev: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    let key = ev.keystroke.key.as_str();
    let mods = &ev.keystroke.modifiers;

    let open_select_handled = if let Some(panel) = &mut shell.settings_panel
        && let Some(sel) = &mut panel.open_select
    {
        let disabled: Vec<bool> = sel.options.iter().map(|o| o.disabled).collect();
        match key {
            "escape" => {
                panel.open_select = None;
                cx.notify();
                Some(None)
            }
            "up" | "down" => {
                if let Some(next_ix) =
                    step_select_option(&disabled, sel.highlighted_ix, key == "down")
                {
                    sel.highlighted_ix = next_ix;
                    sel.reveal_highlighted();
                    cx.notify();
                }
                Some(None)
            }
            "home" | "end" => {
                if let Some(next_ix) = edge_select_option(&disabled, key == "end") {
                    sel.highlighted_ix = next_ix;
                    sel.reveal_highlighted();
                    cx.notify();
                }
                Some(None)
            }
            "enter" | "space" => {
                let row_key = sel.row_key;
                let val = sel
                    .options
                    .get(sel.highlighted_ix)
                    .filter(|o| !o.disabled)
                    .map(|o| o.value.clone());
                Some(val.map(|v| (row_key, v)))
            }
            "tab" if !mods.control && !mods.platform && !mods.alt => {
                panel.open_select = None;
                cx.notify();
                tab_settings(shell, mods.shift, window, cx);
                Some(None)
            }
            _ => Some(None),
        }
    } else {
        None
    };

    if let Some(pick) = open_select_handled {
        if let Some((row_key, val)) = pick {
            shell.pick_settings_select(row_key, &val, window, cx);
        }
        return;
    }

    if key == "escape" {
        shell.on_settings_escape(window, cx);
        return;
    }
    if key == "tab" && !mods.control && !mods.platform && !mods.alt {
        tab_settings(shell, mods.shift, window, cx);
        return;
    }

    let cur = current_focus_target(shell, window, cx);

    if !mods.control && !mods.platform && !mods.alt && !mods.shift && matches!(key, "up" | "down") {
        let down = key == "down";
        match cur {
            Some(FocusTarget::Nav(page)) => {
                let pages = PageId::visible();
                if let Some(next) = step_nav_page(&pages, page, down) {
                    apply_focus_target(shell, FocusTarget::Nav(next), None, window, cx);
                }
                return;
            }
            Some(FocusTarget::Select(row_key)) => {
                shell.toggle_settings_select(row_key, cx);
                return;
            }
            _ => {}
        }
    }

    if !mods.control && !mods.platform && !mods.alt && !mods.shift && matches!(key, "space" | "enter") {
        if let Some(ref target) = cur {
            let act = shell.settings_panel.as_ref().and_then(|panel| {
                panel
                    .focus
                    .borrow()
                    .order
                    .iter()
                    .find(|e| &e.target == target)
                    .and_then(|e| e.activate.clone())
            });
            if let Some(f) = act {
                f(shell, window, cx);
                return;
            }
        }
    }

    if !mods.modified() && (key == "pagedown" || key == "pageup") {
        if let Some(panel) = &shell.settings_panel {
            let pane = &panel.pane_scroll;
            let step = pane.bounds().size.height * 0.9;
            let mut offset = pane.offset();
            offset.y += if key == "pagedown" { -step } else { step };
            offset.y = offset.y.max(-pane.max_offset().y).min(gpui::px(0.0));
            pane.set_offset(offset);
        }
        shell.hide_all_settings_info(cx);
        cx.notify();
        return;
    }

    if (mods.control || mods.platform)
        && !mods.alt
        && !mods.shift
        && (key == "pagedown" || key == "pageup")
    {
        let pages = PageId::visible();
        let cur_page = shell
            .settings_panel
            .as_ref()
            .map(|p| p.active_page)
            .unwrap_or(shell.settings_last_page);
        let in_nav = matches!(cur, Some(FocusTarget::Nav(_)));
        if let Some(next_page) = step_nav_page(&pages, cur_page, key == "pagedown") {
            shell.select_settings_page(next_page, window, cx);
            if in_nav {
                apply_focus_target(shell, FocusTarget::Nav(next_page), None, window, cx);
            } else {
                if let Some(panel) = &shell.settings_panel {
                    panel.set_pending_focus(PendingFocus::FirstPageControl);
                }
                let fh = shell.settings_focus_handle();
                window.focus(&fh, cx);
                cx.notify();
            }
        }
    }
}

#[cfg(feature = "shot")]
pub(crate) fn script_focus_state(shell: &Shell, window: &Window, cx: &App) -> String {
    let Some(panel) = &shell.settings_panel else {
        return "closed".to_string();
    };
    let target = current_focus_target(shell, window, cx)
        .map(|t| t.id_str())
        .unwrap_or_else(|| "none".to_string());
    match &panel.open_select {
        Some(sel) => format!("{target} select={}@{}", sel.row_key, sel.highlighted_ix),
        None => target,
    }
}

#[cfg(feature = "shot")]
pub(crate) fn script_focus_order(shell: &Shell) -> String {
    let Some(panel) = &shell.settings_panel else {
        return "closed".to_string();
    };
    panel
        .focus
        .borrow()
        .order
        .iter()
        .map(|e| e.target.id_str())
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_index_wraps_forward_and_backward() {
        assert_eq!(step_index(0, None, false), None);
        assert_eq!(step_index(3, None, false), Some(0));
        assert_eq!(step_index(3, None, true), Some(2));
        assert_eq!(step_index(3, Some(0), false), Some(1));
        assert_eq!(step_index(3, Some(2), false), Some(0));
        assert_eq!(step_index(3, Some(0), true), Some(2));
        assert_eq!(step_index(3, Some(1), true), Some(0));
    }

    #[test]
    fn step_nav_page_wraps_across_visible_pages() {
        let pages = PageId::ALL;
        assert_eq!(step_nav_page(&pages, PageId::Appearance, true), Some(PageId::Reading));
        assert_eq!(step_nav_page(&pages, PageId::Shortcuts, true), Some(PageId::Appearance));
        assert_eq!(step_nav_page(&pages, PageId::Appearance, false), Some(PageId::Shortcuts));
        assert_eq!(step_nav_page(&[], PageId::Appearance, true), None);
    }

    #[test]
    fn select_option_navigation_skips_disabled_items() {
        let disabled = [true, false, true, false];
        assert_eq!(step_select_option(&disabled, 1, true), Some(3));
        assert_eq!(step_select_option(&disabled, 3, true), Some(1));
        assert_eq!(step_select_option(&disabled, 1, false), Some(3));
        assert_eq!(edge_select_option(&disabled, false), Some(1));
        assert_eq!(edge_select_option(&disabled, true), Some(3));
        assert_eq!(step_select_option(&[true, true], 0, true), None);
    }

    #[test]
    fn collector_resolves_pending_row_and_falls_back_when_control_disabled() {
        let mut col = FocusCollector {
            active_enabled: true,
            entries: Vec::new(),
            active: None,
            pending: Some(PendingFocus::RowControl("literal-typing")),
            scroll_key: None,
        };
        assert!(!col.register(FocusTarget::Close, None, None));
        assert!(!col.register(FocusTarget::Info("literal-typing"), Some("literal-typing"), None));
        // Control disabled (not registered): fallback lands on Info("literal-typing").
        assert!(col.resolve_fallback(PageId::Editing));
        assert_eq!(col.active, Some(FocusTarget::Info("literal-typing")));
        assert_eq!(col.scroll_key, Some("literal-typing"));

        let mut col2 = FocusCollector {
            active_enabled: true,
            entries: Vec::new(),
            active: None,
            pending: Some(PendingFocus::RowControl("edit-split")),
            scroll_key: None,
        };
        assert!(!col2.register(FocusTarget::Info("edit-split"), Some("edit-split"), None));
        assert!(col2.register(FocusTarget::Switch("edit-split"), Some("edit-split"), None));
        assert!(!col2.resolve_fallback(PageId::Editing));
        assert_eq!(col2.active, Some(FocusTarget::Switch("edit-split")));

        let mut col3 = FocusCollector {
            active_enabled: true,
            entries: Vec::new(),
            active: None,
            pending: Some(PendingFocus::FirstPageControl),
            scroll_key: None,
        };
        assert!(!col3.register(FocusTarget::Nav(PageId::Reading), None, None));
        assert!(!col3.register(FocusTarget::Info("reading-style"), Some("reading-style"), None));
        assert!(col3.register(FocusTarget::Select("typeface"), Some("typeface"), None));
        assert_eq!(col3.active, Some(FocusTarget::Select("typeface")));
    }

    #[test]
    fn characterize_settings_focus_and_select_edge_cases() {
        // step_index: empty, single, absent selection, and wrap at both ends.
        assert_eq!(step_index(0, None, true), None);
        assert_eq!(step_index(0, Some(0), false), None);
        assert_eq!(step_index(1, None, false), Some(0));
        assert_eq!(step_index(1, None, true), Some(0));
        assert_eq!(step_index(1, Some(0), false), Some(0));
        assert_eq!(step_index(1, Some(0), true), Some(0));

        // step_nav_page: single page and missing current page.
        assert_eq!(step_nav_page(&[], PageId::Appearance, false), None);
        assert_eq!(
            step_nav_page(&[PageId::Reading], PageId::Reading, true),
            Some(PageId::Reading)
        );
        assert_eq!(
            step_nav_page(&[PageId::Reading], PageId::Reading, false),
            Some(PageId::Reading)
        );
        let subset = [PageId::Appearance, PageId::System];
        assert_eq!(
            step_nav_page(&subset, PageId::Reading, true),
            Some(PageId::Appearance)
        );
        assert_eq!(
            step_nav_page(&subset, PageId::Reading, false),
            Some(PageId::System)
        );

        // step_select_option & edge_select_option: empty, single enabled, and disabled current.
        assert_eq!(step_select_option(&[], 0, true), None);
        assert_eq!(step_select_option(&[], 0, false), None);
        assert_eq!(edge_select_option(&[], false), None);
        assert_eq!(edge_select_option(&[], true), None);
        assert_eq!(edge_select_option(&[true, true], false), None);
        assert_eq!(edge_select_option(&[true, true], true), None);

        let single = [true, false, true];
        assert_eq!(step_select_option(&single, 1, true), Some(1));
        assert_eq!(step_select_option(&single, 1, false), Some(1));
        assert_eq!(step_select_option(&single, 0, true), Some(1));
        assert_eq!(step_select_option(&single, 2, false), Some(1));
        assert_eq!(edge_select_option(&single, false), Some(1));
        assert_eq!(edge_select_option(&single, true), Some(1));

        let mixed = [true, false, true, false, true];
        assert_eq!(step_select_option(&mixed, 2, true), Some(3));
        assert_eq!(step_select_option(&mixed, 2, false), Some(1));
        assert_eq!(step_select_option(&mixed, 99, true), Some(1));
    }
}
