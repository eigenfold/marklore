//! Copy and paste through an in-memory clipboard when a script asks for it
//! (shot builds), so scripted runs never touch the system clipboard.

use gpui::{App, ClipboardItem};

#[cfg(feature = "shot")]
thread_local! {
    static TEST_CLIPBOARD: std::cell::RefCell<Option<Option<ClipboardItem>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "shot")]
pub(crate) fn enable_test_clipboard() {
    TEST_CLIPBOARD.with(|c| *c.borrow_mut() = Some(None));
}

#[cfg(feature = "shot")]
pub(super) fn write_test_clipboard(text: &str) -> bool {
    write_test_clipboard_item(ClipboardItem::new_string(text.to_string()))
}

#[cfg(feature = "shot")]
pub(crate) fn test_clipboard_active() -> bool {
    TEST_CLIPBOARD.with(|c| c.borrow().is_some())
}

#[cfg(feature = "shot")]
pub(crate) fn write_test_clipboard_item(item: ClipboardItem) -> bool {
    let wrote = TEST_CLIPBOARD.with(|c| {
        let mut slot = c.borrow_mut();
        if let Some(buf) = slot.as_mut() {
            *buf = Some(item);
            true
        } else {
            false
        }
    });
    if wrote {
        crate::htmlclip::set_test_clipboard_html(None);
    }
    wrote
}

#[cfg(feature = "shot")]
pub(super) fn read_test_clipboard_item() -> Option<Option<ClipboardItem>> {
    TEST_CLIPBOARD.with(|c| c.borrow().as_ref().cloned())
}

pub(crate) fn copy_text_or_test(text: &str, cx: &mut App) {
    #[cfg(feature = "shot")]
    if write_test_clipboard(text) {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
}

#[cfg(feature = "shot")]
pub(crate) fn read_test_clipboard_text() -> Option<String> {
    read_test_clipboard_item().flatten().and_then(|item| item.text())
}

