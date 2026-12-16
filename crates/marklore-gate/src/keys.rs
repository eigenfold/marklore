//! Single owner of keyboard binding registration, macOS `⌘` translation,
//! primary modifier checks, and shortcut display labels.

use std::borrow::Cow;

use gpui::{App, KeyBinding, Modifiers};
#[cfg(all(test, feature = "shot"))]
use gpui::OperatingSystem;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyOs {
    WindowsLinux,
    Mac,
}

impl KeyOs {
    pub(crate) const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::WindowsLinux
        }
    }

    #[cfg(all(test, feature = "shot"))]
    const fn gpui_os(self) -> OperatingSystem {
        match self {
            Self::Mac => OperatingSystem::Mac,
            Self::WindowsLinux => OperatingSystem::Windows,
        }
    }
}

#[cfg(test)]
struct KeyOsOverride(KeyOs);

#[cfg(test)]
impl gpui::Global for KeyOsOverride {}

pub(crate) fn active_os(cx: &App) -> KeyOs {
    #[cfg(test)]
    if let Some(ov) = cx.try_global::<KeyOsOverride>() {
        return ov.0;
    }
    KeyOs::current()
}

/// Returns `true` when the platform's primary shortcut modifier (`⌘` on macOS,
/// `Ctrl` elsewhere) is pressed without the other.
pub(crate) fn primary_modifier(m: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    }
}

/// Returns `true` when `Ctrl` (or `⌘` on macOS) is pressed for zoom / multi-open.
pub(crate) fn primary_or_ctrl(m: &Modifiers) -> bool {
    m.control || (cfg!(target_os = "macos") && m.platform)
}

fn format_keystroke_spec(mods: Modifiers, key: &str) -> String {
    let mut out = String::new();
    if mods.function {
        out.push_str("fn-");
    }
    if mods.control {
        out.push_str("ctrl-");
    }
    if mods.alt {
        out.push_str("alt-");
    }
    if mods.platform {
        out.push_str("cmd-");
    }
    if mods.shift {
        out.push_str("shift-");
    }
    out.push_str(key);
    out
}

/// Translates a Windows/Linux single-keystroke binding into macOS equivalents.
/// Returns `None` when the original binding stays unchanged, `Some(vec![])` to
/// drop a Windows-only alias, or `Some(specs)` to replace it.
fn translate_mac_keystrokes(mods: Modifiers, key: &str, action_name: &str) -> Option<Vec<String>> {
    // Keep Control for tab switching (`⌃Tab` / `⌃⇧Tab`).
    if (mods == Modifiers::control() || mods == Modifiers::control_shift()) && key == "tab" {
        return None;
    }
    // Drop Windows CUA `Ctrl+Insert` copy alias.
    if mods == Modifiers::control() && key == "insert" {
        return Some(Vec::new());
    }
    // Full screen: `F11` -> `⌃⌘F`.
    if mods == Modifiers::none()
        && key == "f11"
        && action_name == "window_chrome::ToggleFullScreen"
    {
        return Some(vec!["ctrl-cmd-f".into()]);
    }
    // Avoid macOS Hide (`⌘H`): Replace moves from `Ctrl+H` to `⌥⌘F`.
    if mods == Modifiers::control() && key == "h" && action_name == "find_input::OpenReplace" {
        return Some(vec!["alt-cmd-f".into()]);
    }
    // Avoid clash with Replace (`⌥⌘F`): Insert Footnote moves to `⌥⇧⌘F`.
    if mods == (Modifiers::control() | Modifiers::alt())
        && key == "f"
        && action_name == "toolbar::InsertFootnote"
    {
        return Some(vec!["alt-cmd-shift-f".into()]);
    }
    // History back/forward moves to `⌘[` / `⌘]` so `⌥←/→` belongs to word movement.
    if mods == Modifiers::alt() && key == "left" && action_name == "nav_history::NavBack" {
        return Some(vec!["cmd-[".into()]);
    }
    if mods == Modifiers::alt() && key == "right" && action_name == "nav_history::NavForward" {
        return Some(vec!["cmd-]".into()]);
    }
    // Word movement (`⌥←/→`, `⇧⌥←/→`).
    if (mods == Modifiers::control() || mods == Modifiers::control_shift())
        && matches!(key, "left" | "right")
        && matches!(
            action_name,
            "gate::WordLeft"
                | "gate::WordRight"
                | "gate::SelectWordLeft"
                | "gate::SelectWordRight"
                | "find_input::WordLeft"
                | "find_input::WordRight"
                | "find_input::SelectWordLeft"
                | "find_input::SelectWordRight"
        )
    {
        let mut alt_mods = mods;
        alt_mods.control = false;
        alt_mods.alt = true;
        return Some(vec![format_keystroke_spec(alt_mods, key)]);
    }
    // Word delete (`⌥⌫`, `⌥⌦`).
    if mods == Modifiers::control() && matches!(key, "backspace" | "delete") {
        let mut alt_mods = mods;
        alt_mods.control = false;
        alt_mods.alt = true;
        return Some(vec![format_keystroke_spec(alt_mods, key)]);
    }
    // Line ends (`Home`/`End` also get `⌘←/→` and `⇧⌘←/→` in editors and inputs).
    if (mods == Modifiers::none() || mods == Modifiers::shift())
        && matches!(key, "home" | "end")
        && matches!(
            action_name,
            "gate::Home"
                | "gate::End"
                | "gate::SelectHome"
                | "gate::SelectEnd"
                | "find_input::Home"
                | "find_input::End"
                | "find_input::SelectHome"
                | "find_input::SelectEnd"
        )
    {
        let arrow = if key == "home" { "left" } else { "right" };
        let mut cmd_mods = mods;
        cmd_mods.platform = true;
        return Some(vec![
            format_keystroke_spec(mods, key),
            format_keystroke_spec(cmd_mods, arrow),
        ]);
    }
    // Document ends (`⌘↑/↓`, `⇧⌘↑/↓`).
    if (mods == Modifiers::control() || mods == Modifiers::control_shift())
        && matches!(key, "home" | "end")
    {
        let arrow = if key == "home" { "up" } else { "down" };
        let mut cmd_mods = mods;
        cmd_mods.control = false;
        cmd_mods.platform = true;
        return Some(vec![format_keystroke_spec(cmd_mods, arrow)]);
    }
    // Paragraph movement (`⌥↑/↓`, `⇧⌥↑/↓`).
    if (mods == Modifiers::control() || mods == Modifiers::control_shift())
        && matches!(key, "up" | "down")
        && matches!(
            action_name,
            "gate::ParaUp" | "gate::ParaDown" | "gate::SelectParaUp" | "gate::SelectParaDown"
        )
    {
        let mut alt_mods = mods;
        alt_mods.control = false;
        alt_mods.alt = true;
        return Some(vec![format_keystroke_spec(alt_mods, key)]);
    }
    // Find Next / Prev (`F3` / `Shift+F3` also get `⌘G` / `⇧⌘G`).
    if (mods == Modifiers::none() || mods == Modifiers::shift())
        && key == "f3"
        && matches!(
            action_name,
            "gate::FindNext" | "gate::FindPrev" | "find_input::FindNext" | "find_input::FindPrev"
        )
    {
        let mut cmd_mods = mods;
        cmd_mods.platform = true;
        return Some(vec![
            format_keystroke_spec(mods, key),
            format_keystroke_spec(cmd_mods, "g"),
        ]);
    }
    // Default `Ctrl` -> `Cmd` swap.
    if mods.control {
        let mut cmd_mods = mods;
        cmd_mods.control = false;
        cmd_mods.platform = true;
        return Some(vec![format_keystroke_spec(cmd_mods, key)]);
    }
    None
}

fn translate_mac_binding(binding: KeyBinding, cx: &App) -> Vec<KeyBinding> {
    let keystrokes = binding.keystrokes();
    if keystrokes.len() != 1 {
        return vec![binding];
    }
    let ks = &keystrokes[0];
    let action_name = binding.action().name();
    let Some(specs) = translate_mac_keystrokes(*ks.modifiers(), ks.key(), action_name) else {
        return vec![binding];
    };
    specs
        .into_iter()
        .map(|spec| {
            KeyBinding::load(
                &spec,
                binding.action().boxed_clone(),
                binding.predicate(),
                false,
                binding.action_input(),
                cx,
            )
            .unwrap_or_else(|e| {
                panic!("invalid translated macOS binding {spec:?} for {action_name}: {e}")
            })
        })
        .collect()
}

/// Registers key bindings through the single OS-aware mapping point.
/// Windows and Linux bindings pass through unchanged; macOS translates to `⌘`
/// and Mac text-navigation conventions.
pub(crate) fn bind_keys(cx: &mut App, bindings: impl IntoIterator<Item = KeyBinding>) {
    if active_os(cx) == KeyOs::WindowsLinux {
        cx.bind_keys(bindings);
        return;
    }
    let mut out = Vec::new();
    for binding in bindings {
        out.extend(translate_mac_binding(binding, cx));
    }
    cx.bind_keys(out);
}

/// Registers every key binding in the application.
pub(crate) fn bind_all(cx: &mut App) {
    crate::editor::bind_keys(cx);
    crate::shell::bind_keys(cx);
    crate::appshell::bind_keys(cx);
    crate::history::bind_keys(cx);
    crate::treedialogs::bind_keys(cx);
    crate::find::bind_keys(cx);
    crate::libsearch::bind_keys(cx);
    crate::ctxmenu::bind_keys(cx);
    crate::tablepicker::bind_keys(cx);
    crate::export_ui::bind_keys(cx);
    crate::diagram_view::bind_keys(cx);
    crate::modes::bind_keys(cx);
    crate::tabbar_ext::bind_keys(cx);
    crate::htmlclip::bind_keys(cx);
    crate::winchrome::bind_keys(cx);
    crate::indexview::bind_keys(cx);
    crate::breadcrumb::bind_keys(cx);
    crate::settings_ui::bind_keys(cx);
    crate::colorpicker::ensure_keys_bound(cx);
    crate::linkbox::ensure_keys_bound(cx);
    crate::toolbar_form::ensure_keys_bound(cx);
    crate::imgedit::ensure_keys_bound(cx);
    crate::outline::bind_keys(cx);
    crate::rawdraw::codetoolbar::ensure_zoom_keys_bound(cx);
    crate::menu_bar::bind_keys(cx);
}

pub(crate) fn shortcut_label_for(win_label: &str, os: KeyOs) -> Cow<'_, str> {
    if os == KeyOs::WindowsLinux || win_label.is_empty() {
        return Cow::Borrowed(win_label);
    }
    match win_label {
        "Ctrl+H" => Cow::Borrowed("⌥⌘F"),
        "Ctrl+Alt+F" => Cow::Borrowed("⌥⇧⌘F"),
        "F11" => Cow::Borrowed("⌃⌘F"),
        "Alt+←" => Cow::Borrowed("⌘["),
        "Alt+→" => Cow::Borrowed("⌘]"),
        _ => adapt_shortcuts_in_text_for(win_label, os),
    }
}

pub(crate) fn shortcut_label(win_label: &str) -> Cow<'_, str> {
    shortcut_label_for(win_label, KeyOs::current())
}

pub(crate) fn adapt_shortcuts_in_text_for(text: &str, os: KeyOs) -> Cow<'_, str> {
    if os == KeyOs::WindowsLinux || text.is_empty() {
        return Cow::Borrowed(text);
    }
    if !(text.contains("Ctrl+")
        || text.contains("Alt+")
        || text.contains("Shift+")
        || text.contains("F11"))
    {
        return Cow::Borrowed(text);
    }
    let mut s = text.to_owned();
    for (from, to) in [
        ("Ctrl+Alt+Enter", "⌥⌘↵"),
        ("Ctrl+Alt+F", "⌥⇧⌘F"),
        ("Ctrl+Alt+M", "⌥⌘M"),
        ("Ctrl+Shift+", "⇧⌘"),
        ("Ctrl+Enter", "⌘↵"),
        ("Ctrl+Home", "⌘↑"),
        ("Ctrl+End", "⌘↓"),
        ("Ctrl+H", "⌥⌘F"),
        ("Ctrl+点击", "⌘点击"), // i18n-ignore
        ("Ctrl+单击", "⌘单击"), // i18n-ignore
        ("Ctrl+click", "⌘+click"),
        ("Ctrl+", "⌘"),
        ("Alt+Shift+[", "⌥⇧["),
        ("Alt+Shift+]", "⌥⇧]"),
        ("Alt+双击", "⌥双击"), // i18n-ignore
        ("Alt+double-click", "⌥+double-click"),
        ("Alt+←", "⌥←"),
        ("Alt+→", "⌥→"),
        ("Shift+Enter", "⇧↵"),
        ("F11", "⌃⌘F"),
    ] {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    Cow::Owned(s)
}

pub(crate) fn adapt_shortcuts_in_text(text: &str) -> Cow<'_, str> {
    adapt_shortcuts_in_text_for(text, KeyOs::current())
}

pub(crate) fn adapt_nav_shortcuts_in_text_for(text: &str, os: KeyOs) -> Cow<'_, str> {
    if os == KeyOs::WindowsLinux || text.is_empty() {
        return Cow::Borrowed(text);
    }
    if !text.contains("Alt+") {
        return Cow::Borrowed(text);
    }
    let mut s = text.to_owned();
    for (from, to) in [
        ("Alt+← / →", "⌘[ / ⌘]"),
        ("Alt+←", "⌘["),
        ("Alt+→", "⌘]"),
    ] {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    Cow::Owned(s)
}

pub(crate) fn adapt_nav_shortcuts_in_text(text: &str) -> Cow<'_, str> {
    adapt_nav_shortcuts_in_text_for(text, KeyOs::current())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translate_one(spec: &'static str, action_name: &str) -> Vec<String> {
        let ks = gpui::Keystroke::parse(spec).unwrap();
        match translate_mac_keystrokes(ks.modifiers, &ks.key, action_name) {
            Some(v) => v,
            None => vec![spec.to_string()],
        }
    }

    #[test]
    fn translate_mac_keystrokes_rules() {
        assert_eq!(translate_one("ctrl-b", "gate::ToggleBold"), vec!["cmd-b"]);
        assert_eq!(translate_one("ctrl-shift-z", "gate::Redo"), vec!["cmd-shift-z"]);
        assert_eq!(translate_one("ctrl-tab", "library_shell::NextTab"), vec!["ctrl-tab"]);
        assert_eq!(translate_one("ctrl-shift-tab", "library_shell::PreviousTab"), vec!["ctrl-shift-tab"]);
        assert_eq!(translate_one("ctrl-left", "gate::WordLeft"), vec!["alt-left"]);
        assert_eq!(translate_one("ctrl-shift-right", "find_input::SelectWordRight"), vec!["alt-shift-right"]);
        assert_eq!(translate_one("ctrl-backspace", "gate::DeleteWordLeft"), vec!["alt-backspace"]);
        assert_eq!(translate_one("ctrl-delete", "find_input::DeleteWordRight"), vec!["alt-delete"]);
        assert_eq!(translate_one("home", "gate::Home"), vec!["home", "cmd-left"]);
        assert_eq!(translate_one("shift-end", "find_input::SelectEnd"), vec!["shift-end", "cmd-shift-right"]);
        assert_eq!(translate_one("ctrl-home", "gate::DocStart"), vec!["cmd-up"]);
        assert_eq!(translate_one("ctrl-shift-end", "gate::SelectDocEnd"), vec!["cmd-shift-down"]);
        assert_eq!(translate_one("ctrl-up", "gate::ParaUp"), vec!["alt-up"]);
        assert_eq!(translate_one("f11", "window_chrome::ToggleFullScreen"), vec!["ctrl-cmd-f"]);
        assert_eq!(translate_one("ctrl-h", "find_input::OpenReplace"), vec!["alt-cmd-f"]);
        assert_eq!(translate_one("ctrl-alt-f", "toolbar::InsertFootnote"), vec!["alt-cmd-shift-f"]);
        assert_eq!(translate_one("alt-left", "nav_history::NavBack"), vec!["cmd-["]);
        assert_eq!(translate_one("alt-right", "nav_history::NavForward"), vec!["cmd-]"]);
        assert_eq!(translate_one("f3", "gate::FindNext"), vec!["f3", "cmd-g"]);
        assert_eq!(translate_one("shift-f3", "find_input::FindPrev"), vec!["shift-f3", "cmd-shift-g"]);
        assert!(translate_one("ctrl-insert", "gate::Copy").is_empty());
    }

    #[test]
    fn shortcut_labels_match_mac_and_windows_conventions() {
        assert_eq!(shortcut_label_for("Ctrl+B", KeyOs::WindowsLinux), "Ctrl+B");
        assert_eq!(shortcut_label_for("Ctrl+B", KeyOs::Mac), "⌘B");
        assert_eq!(shortcut_label_for("Ctrl+Shift+Z", KeyOs::Mac), "⇧⌘Z");
        assert_eq!(shortcut_label_for("Ctrl+Alt+F", KeyOs::Mac), "⌥⇧⌘F");
        assert_eq!(shortcut_label_for("Ctrl+Alt+M", KeyOs::Mac), "⌥⌘M");
        assert_eq!(shortcut_label_for("Ctrl+H", KeyOs::Mac), "⌥⌘F");
        assert_eq!(shortcut_label_for("Ctrl+↵", KeyOs::Mac), "⌘↵");
        assert_eq!(shortcut_label_for("F11", KeyOs::Mac), "⌃⌘F");
        assert_eq!(
            adapt_shortcuts_in_text_for("保存 Ctrl+S", KeyOs::Mac),
            "保存 ⌘S"
        );
        assert_eq!(
            adapt_shortcuts_in_text_for("全部替换（Ctrl+Alt+Enter）", KeyOs::Mac),
            "全部替换（⌥⌘↵）"
        );
        assert_eq!(
            adapt_shortcuts_in_text_for("隐藏后仍可用 Ctrl+3 切换到源码模式", KeyOs::Mac),
            "隐藏后仍可用 ⌘3 切换到源码模式"
        );
        assert_eq!(
            adapt_nav_shortcuts_in_text_for("后退 · Alt+←", KeyOs::Mac),
            "后退 · ⌘["
        );
        assert_eq!(
            adapt_nav_shortcuts_in_text_for("隐藏后仍可用鼠标侧键或 Alt+← / →", KeyOs::Mac),
            "隐藏后仍可用鼠标侧键或 ⌘[ / ⌘]"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn macos_bindings_have_no_collisions_and_match_conventions() {
        use std::collections::BTreeMap;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::Mac));
            bind_all(cx);
        });

        let keymap = cx.update(|cx| cx.key_bindings());
        let guard = keymap.borrow();
        let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut all = Vec::new();
        for binding in guard.bindings() {
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|k| k.unparse(KeyOs::Mac.gpui_os()))
                .collect::<Vec<_>>()
                .join(" ");
            let pred = binding
                .predicate()
                .map_or_else(|| "<global>".to_string(), |p| p.to_string());
            let action = binding.action().name().to_string();
            all.push((stroke.clone(), pred.clone(), action.clone()));
            if let Some(prev) = seen.insert((stroke.clone(), pred.clone()), action.clone()) {
                panic!(
                    "duplicate macOS binding for ({stroke:?}, {pred:?}): {prev} vs {action}"
                );
            }
        }
        assert!(all.len() > 300, "expected full keymap, got {}", all.len());

        // Check system clashes: no Cmd+Tab, no Cmd+Space; Cmd+H/M/Q only on app menu actions.
        for (stroke, _pred, action) in &all {
            assert_ne!(stroke, "cmd-tab", "Cmd+Tab clash on {action}");
            assert_ne!(stroke, "cmd-space", "Cmd+Space clash on {action}");
            if stroke == "cmd-h" {
                assert_eq!(action, "app_menu::HideApp");
            }
            if stroke == "cmd-m" {
                assert_eq!(action, "app_menu::MinimizeWindow");
            }
            if stroke == "cmd-q" {
                assert_eq!(action, "app_menu::QuitApp");
            }
        }

        let has = |stroke: &str, pred: &str, action: &str| {
            all.iter()
                .any(|(s, p, a)| s == stroke && p == pred && a == action)
        };
        assert!(has("cmd-b", "Editor", "gate::ToggleBold"));
        assert!(has("ctrl-tab", "Library", "library_shell::NextTab"));
        assert!(has("ctrl-shift-tab", "Library", "library_shell::PreviousTab"));
        assert!(has("alt-left", "Editor", "gate::WordLeft"));
        assert!(has("cmd-left", "Editor", "gate::Home"));
        assert!(has("cmd-up", "Editor", "gate::DocStart"));
        assert!(has("alt-up", "Editor", "gate::ParaUp"));
        assert!(has("alt-backspace", "Editor", "gate::DeleteWordLeft"));
        assert!(has("ctrl-cmd-f", "<global>", "window_chrome::ToggleFullScreen"));
        assert!(has("alt-cmd-f", "Editor", "find_input::OpenReplace"));
        assert!(has("alt-cmd-shift-f", "Editor", "toolbar::InsertFootnote"));
        assert!(has("cmd-[", "Library", "nav_history::NavBack"));
        assert!(has("cmd-]", "Library", "nav_history::NavForward"));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn windows_linux_bindings_are_unchanged_byte_for_byte() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::WindowsLinux));
            bind_all(cx);
        });
        let keymap = cx.update(|cx| cx.key_bindings());
        let guard = keymap.borrow();
        let mut pairs: Vec<(String, String, String)> = Vec::new();
        for binding in guard.bindings() {
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|k| k.unparse(KeyOs::WindowsLinux.gpui_os()))
                .collect::<Vec<_>>()
                .join(" ");
            let pred = binding
                .predicate()
                .map_or_else(|| "<global>".to_string(), |p| p.to_string());
            let action = binding.action().name().to_string();
            assert!(
                !binding.keystrokes().iter().any(|k| k.modifiers().platform),
                "unexpected platform modifier on Windows/Linux: {stroke:?} -> {action}"
            );
            pairs.push((stroke, pred, action));
        }
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-b" && p == "Editor" && a == "gate::ToggleBold"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-h" && p == "Editor" && a == "find_input::OpenReplace"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-left" && p == "Editor" && a == "gate::WordLeft"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-home" && p == "Editor" && a == "gate::DocStart"));
        assert!(pairs.iter().any(|(s, p, a)| s == "f11" && p == "<global>" && a == "window_chrome::ToggleFullScreen"));
        assert!(!pairs.iter().any(|(_, _, a)| a.starts_with("app_menu::")));

        // Verify `bind_keys` on WindowsLinux passes raw KeyBinding::new specs untouched.
        let sample = [
            KeyBinding::new("ctrl-b", crate::editor::ToggleBold, Some("Editor")),
            KeyBinding::new("ctrl-tab", crate::shell::NextTab, Some("Library")),
            KeyBinding::new("f11", crate::winchrome::ToggleFullScreen, None),
        ];
        let mut ref_cx = gpui::TestAppContext::single();
        ref_cx.update(|cx| cx.bind_keys(sample.clone()));
        let mut via_keys_cx = gpui::TestAppContext::single();
        via_keys_cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::WindowsLinux));
            bind_keys(cx, sample);
        });
        let raw_km = ref_cx.update(|cx| cx.key_bindings());
        let routed_km = via_keys_cx.update(|cx| cx.key_bindings());
        let dump = |km: &std::rc::Rc<std::cell::RefCell<gpui::Keymap>>| -> Vec<(String, String, String)> {
            km.borrow()
                .bindings()
                .map(|b| {
                    (
                        b.keystrokes()
                            .iter()
                            .map(|k| k.unparse(OperatingSystem::Windows))
                            .collect::<Vec<_>>()
                            .join(" "),
                        b.predicate().map_or_else(String::new, |p| p.to_string()),
                        b.action().name().to_string(),
                    )
                })
                .collect()
        };
        assert_eq!(dump(&routed_km), dump(&raw_km));
    }
}
