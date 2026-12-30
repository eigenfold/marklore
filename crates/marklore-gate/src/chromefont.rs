//! Chrome font guard: verifies that UI chrome never inherits the note's reading font.

#[cfg(any(feature = "shot", test))]
use std::collections::BTreeMap;

/// Recorded font family for one rendered chrome element.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(any(feature = "shot", test))]
pub struct Record {
    pub family: String,
    pub allow_mono: bool,
}

/// Validates every recorded chrome element against the expected UI, monospace,
/// and reading font families.
#[cfg(any(feature = "shot", test))]
pub fn check_records(
    records: &BTreeMap<String, Record>,
    ui_family: &str,
    mono_family: &str,
    reading_family: &str,
) -> Result<String, String> {
    if records.is_empty() {
        return Err("no chrome elements recorded".to_string());
    }
    let mut bad = Vec::new();
    for (name, rec) in records {
        let valid = if rec.allow_mono {
            rec.family == mono_family || rec.family == ui_family
        } else {
            rec.family == ui_family
        };
        let leaked_reading = reading_family != ui_family
            && !(rec.allow_mono && reading_family == mono_family)
            && rec.family == reading_family;
        if !valid || leaked_reading {
            bad.push(format!(
                "{name}={} (expected {})",
                rec.family,
                if rec.allow_mono { mono_family } else { ui_family }
            ));
        }
    }
    if bad.is_empty() {
        let names: Vec<&str> = records.keys().map(String::as_str).collect();
        Ok(format!(
            "ok {} chrome elements (ui={ui_family}, mono={mono_family}, reading={reading_family}): {}",
            records.len(),
            names.join(", ")
        ))
    } else {
        Err(format!(
            "chrome font violation (ui={ui_family}, mono={mono_family}, reading={reading_family}): {}",
            bad.join("; ")
        ))
    }
}

#[cfg(feature = "shot")]
mod live {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use gpui::prelude::*;
    use gpui::{AnyElement, canvas, div};

    use super::{Record, check_records};

    thread_local! {
        static RECORDS: RefCell<BTreeMap<String, Record>> = RefCell::new(BTreeMap::new());
    }

    pub fn clear() {
        RECORDS.with(|r| r.borrow_mut().clear());
    }

    pub fn record(name: &str, family: &str, allow_mono: bool) {
        RECORDS.with(|r| {
            r.borrow_mut().insert(
                name.to_string(),
                Record {
                    family: family.to_string(),
                    allow_mono,
                },
            );
        });
    }

    pub fn probe(name: &'static str) -> AnyElement {
        div()
            .absolute()
            .size_0()
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        record(name, window.text_style().font_family.as_ref(), false);
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    pub fn check(ui_family: &str, mono_family: &str, reading_family: &str) -> Result<String, String> {
        RECORDS.with(|r| check_records(&r.borrow(), ui_family, mono_family, reading_family))
    }
}

#[cfg(feature = "shot")]
pub use live::{check, clear, probe, record};

#[cfg(test)]
mod tests {
    use super::*;

    fn recs(items: &[(&str, &str, bool)]) -> BTreeMap<String, Record> {
        items
            .iter()
            .map(|(n, f, m)| (n.to_string(), Record { family: f.to_string(), allow_mono: *m }))
            .collect()
    }

    #[test]
    fn accepts_ui_and_allowed_mono_under_serif_and_yahei() {
        let map = recs(&[
            ("editor-root", "Segoe UI", false),
            ("find-bar", "Segoe UI", false),
            ("input:find-input-box", "Segoe UI", false),
            ("input:link-input-box", "Consolas", true),
            ("prop-card", "Segoe UI", false),
            ("code-toolbar", "Segoe UI", false),
        ]);
        assert!(check_records(&map, "Segoe UI", "Consolas", "Source Serif 4").is_ok());
        assert!(check_records(&map, "Segoe UI", "Consolas", "Microsoft YaHei").is_ok());
    }

    #[test]
    fn rejects_reading_font_leak_under_serif_and_yahei() {
        let serif_leak = recs(&[
            ("find-bar", "Segoe UI", false),
            ("input:find-input-box", "Source Serif 4", false),
        ]);
        let err = check_records(&serif_leak, "Segoe UI", "Consolas", "Source Serif 4").unwrap_err();
        assert!(err.contains("input:find-input-box=Source Serif 4"));

        let yahei_leak = recs(&[
            ("prop-card", "Microsoft YaHei", false),
        ]);
        let err2 = check_records(&yahei_leak, "Segoe UI", "Consolas", "Microsoft YaHei").unwrap_err();
        assert!(err2.contains("prop-card=Microsoft YaHei"));

        let empty = BTreeMap::new();
        assert!(check_records(&empty, "Segoe UI", "Consolas", "Source Serif 4").is_err());
    }

    #[test]
    fn editor_root_and_chrome_never_apply_reading_font() {
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let editor_src = std::fs::read_to_string(src_dir.join("editor/render.rs")).unwrap();
        let render_impl = editor_src.split("impl Render for Editor").nth(1).unwrap();
        assert!(
            !render_impl.contains(".font(self.style.font.clone())"),
            "Editor::render must not set reading font on its root"
        );
        for name in ["find.rs", "ctxprops.rs", "images.rs", "diagram_view/mod.rs", "diagram_view/zoom.rs", "diagram_view/viewer.rs", "colorpicker.rs", "bubble.rs", "ctxmenu.rs", "linkbox.rs", "linkpicker.rs"] {
            let content = std::fs::read_to_string(src_dir.join(name)).unwrap();
            assert!(
                !content.contains(".font(self.style.font") && !content.contains(".font(style.font"),
                "{name} must not apply reading font to chrome"
            );
        }
    }
}
