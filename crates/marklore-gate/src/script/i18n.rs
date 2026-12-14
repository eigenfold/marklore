use std::cell::RefCell;
use std::collections::BTreeMap;

use gpui::App;

use super::ActiveWindow;

thread_local! {
    static CHROME_LABELS: RefCell<BTreeMap<String, String>> = RefCell::new(BTreeMap::new());
}

pub(crate) fn record_chrome(key: &str, value: &str) {
    CHROME_LABELS.with(|map| {
        map.borrow_mut().insert(key.to_string(), value.to_string());
    });
}

pub(super) fn try_step(
    _handle: &ActiveWindow,
    cmd: &str,
    _arg: &str,
    _cx: &mut App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "i18n-chrome-state" => {
            let lang = marklore_core::i18n::lang().as_str();
            let entries = CHROME_LABELS.with(|map| {
                map.borrow()
                    .iter()
                    .map(|(k, v)| format!("{k}={v:?}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            Ok(format!("lang={lang} {entries}"))
        },
    )
}
