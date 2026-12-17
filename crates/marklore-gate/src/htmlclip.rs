//! Rendered clipboard copy (`Ctrl+Shift+C`): writes `CF_HTML` and clean
//! `CF_UNICODETEXT` to the Windows clipboard, matching Electron's
//! `src/copy-source.js::renderedCopy`.

use gpui::{App, ClipboardItem, Context, KeyBinding, actions};

use crate::editor::Editor;

actions!(htmlclip, [CopyRendered, PastePlain]);

pub fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-shift-c", CopyRendered, Some("Editor")),
        KeyBinding::new("ctrl-shift-v", PastePlain, Some("Editor")),
    ]);
}

/// Formats an HTML fragment into a Windows `CF_HTML` (Version:0.9) payload with
/// 10-digit UTF-8 byte offsets.
pub fn format_cf_html(fragment: &str) -> String {
    const PREFIX: &str = "<html><body>\r\n<!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment-->\r\n</body></html>";
    let stub = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        0, 0, 0, 0
    );
    let start_html = stub.len();
    let start_fragment = start_html + PREFIX.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + SUFFIX.len();
    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n"
    );
    debug_assert_eq!(header.len(), stub.len());
    let mut out = String::with_capacity(end_html);
    out.push_str(&header);
    out.push_str(PREFIX);
    out.push_str(fragment);
    out.push_str(SUFFIX);
    out
}

#[cfg(feature = "shot")]
thread_local! {
    static TEST_CLIPBOARD_HTML: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "shot")]
pub(crate) fn read_test_clipboard_html() -> Option<String> {
    TEST_CLIPBOARD_HTML.with(|c| c.borrow().clone())
}

#[cfg(feature = "shot")]
pub(crate) fn set_test_clipboard_html(html: Option<String>) {
    TEST_CLIPBOARD_HTML.with(|c| *c.borrow_mut() = html);
}

pub(crate) const MARKLORE_MD_MARKER: &str = r#"data-marklore-md="1""#;

/// Extracts the HTML fragment from a Windows `CF_HTML` payload (using
/// `StartFragment`/`EndFragment` byte offsets, or `<!--StartFragment-->` markers
/// when no fragment offset headers are present). Returns `None` if header offsets
/// are malformed, out of bounds, reversed, or not on UTF-8 char boundaries.
pub fn extract_cf_html_fragment(raw: &str) -> Option<&str> {
    extract_cf_html_fragment_inner(raw, false)
}

fn extract_cf_html_fragment_inner(raw: &str, require_headers: bool) -> Option<&str> {
    let parse_offset = |rest: &str| -> Result<usize, ()> {
        let trimmed = rest.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        trimmed.parse::<usize>().map_err(|_| ())
    };
    let mut start_fragment: Option<Result<usize, ()>> = None;
    let mut end_fragment: Option<Result<usize, ()>> = None;
    let mut end_html: Option<Result<usize, ()>> = None;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if line.is_empty() || trimmed.starts_with('<') {
            break;
        }
        if let Some(rest) = line.strip_prefix("StartFragment:") {
            start_fragment = Some(parse_offset(rest));
        } else if let Some(rest) = line.strip_prefix("EndFragment:") {
            end_fragment = Some(parse_offset(rest));
        } else if let Some(rest) = line.strip_prefix("EndHTML:") {
            end_html = Some(parse_offset(rest));
        }
    }
    if start_fragment.is_some() || end_fragment.is_some() || require_headers {
        let (Some(Ok(s)), Some(Ok(e))) = (start_fragment, end_fragment) else {
            return None;
        };
        if let Some(res) = end_html {
            let eh = res.ok()?;
            if eh > 0 && eh > raw.len() {
                return None;
            }
        }
        if s <= e && e <= raw.len() && raw.is_char_boundary(s) && raw.is_char_boundary(e) {
            return Some(&raw[s..e]);
        }
        return None;
    }
    const START: &str = "<!--StartFragment-->";
    const END: &str = "<!--EndFragment-->";
    if let Some(s) = raw.find(START) {
        let after = s + START.len();
        if let Some(e) = raw[after..].find(END) {
            return Some(&raw[after..after + e]);
        }
    }
    None
}

/// Parses a `CF_HTML` clipboard memory block bounded by `GlobalSize`, trimming at
/// the first NUL byte inside the block and tolerating non-UTF-8 slack bytes after
/// `</html>` when header offsets lie inside the valid UTF-8 prefix.
pub fn parse_cf_html_bytes(bytes: &[u8]) -> Option<String> {
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let slice = &bytes[..nul];
    let frag = match std::str::from_utf8(slice) {
        Ok(raw) => extract_cf_html_fragment(raw)?,
        Err(e) => {
            let valid = std::str::from_utf8(&slice[..e.valid_up_to()]).ok()?;
            extract_cf_html_fragment_inner(valid, true)?
        }
    };
    (!frag.trim().is_empty()).then(|| frag.to_string())
}

#[cfg(windows)]
fn write_windows_html_clipboard(html_fragment: &str, plain_text: &str) -> bool {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const GMEM_MOVEABLE: u32 = 0x0002;
    const CF_UNICODETEXT: u32 = 13;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn RegisterClipboardFormatW(lpsz_format: *const u16) -> u32;
        fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
        fn GlobalLock(h_mem: *mut c_void) -> *mut u8;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
        fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    unsafe fn alloc_bytes(bytes: &[u8]) -> *mut c_void {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if h.is_null() {
                return null_mut();
            }
            let ptr = GlobalLock(h);
            if ptr.is_null() {
                GlobalFree(h);
                return null_mut();
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(h);
            h
        }
    }

    let cf_html_payload = format_cf_html(html_fragment);
    let mut html_bytes = cf_html_payload.into_bytes();
    html_bytes.push(0);

    let normalized_text = plain_text.replace("\r\n", "\n").replace('\n', "\r\n");
    let mut wide: Vec<u16> = normalized_text.encode_utf16().collect();
    wide.push(0);
    let text_bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();

    let fmt_name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
    unsafe {
        let cf_html = RegisterClipboardFormatW(fmt_name.as_ptr());
        if cf_html == 0 || OpenClipboard(null_mut()) == 0 {
            return false;
        }
        let ok = if EmptyClipboard() != 0 {
            let h_html = alloc_bytes(&html_bytes);
            let h_text = alloc_bytes(&text_bytes);
            let html_ok = if !h_html.is_null() && !SetClipboardData(cf_html, h_html).is_null() {
                true
            } else {
                if !h_html.is_null() {
                    GlobalFree(h_html);
                }
                false
            };
            let text_ok = if !h_text.is_null() && !SetClipboardData(CF_UNICODETEXT, h_text).is_null() {
                true
            } else {
                if !h_text.is_null() {
                    GlobalFree(h_text);
                }
                false
            };
            html_ok && text_ok
        } else {
            false
        };
        CloseClipboard();
        ok
    }
}

#[cfg(not(windows))]
fn write_windows_html_clipboard(_html_fragment: &str, _plain_text: &str) -> bool {
    false
}

#[cfg(windows)]
fn read_windows_html_clipboard() -> Option<String> {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn RegisterClipboardFormatW(lpsz_format: *const u16) -> u32;
        fn GetClipboardData(u_format: u32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalSize(h_mem: *mut c_void) -> usize;
        fn GlobalLock(h_mem: *mut c_void) -> *mut u8;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
    }

    let fmt_name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
    unsafe {
        let cf_html = RegisterClipboardFormatW(fmt_name.as_ptr());
        if cf_html == 0 || OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(cf_html);
        let out = if !h.is_null() {
            let size = GlobalSize(h);
            if size > 0 {
                let ptr = GlobalLock(h);
                if !ptr.is_null() {
                    let bytes = std::slice::from_raw_parts(ptr, size);
                    let parsed = parse_cf_html_bytes(bytes);
                    GlobalUnlock(h);
                    parsed
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        out
    }
}

#[cfg(not(windows))]
fn read_windows_html_clipboard() -> Option<String> {
    None
}

pub(crate) fn read_clipboard_html() -> Option<String> {
    #[cfg(feature = "shot")]
    if crate::editor::test_clipboard_active() {
        return read_test_clipboard_html();
    }
    read_windows_html_clipboard()
}

pub(crate) fn write_rich_clipboard(html_fragment: &str, plain_text: &str, cx: &mut Context<Editor>) {
    #[cfg(feature = "shot")]
    if crate::editor::write_test_clipboard_item(ClipboardItem::new_string(plain_text.to_string())) {
        set_test_clipboard_html(Some(html_fragment.to_string()));
        return;
    }
    if !write_windows_html_clipboard(html_fragment, plain_text) {
        cx.write_to_clipboard(ClipboardItem::new_string(plain_text.to_string()));
    }
}

impl Editor {
    fn rendered_selection(&self) -> Option<marklore_core::clipboard::RenderedCopy> {
        if let Some(cells) = &self.cells.sel {
            self.rendered_cells(cells)
        } else if let Some(p) = self.node_selection() {
            if p.is_none() && !self.editable {
                Some(self.doc.copy_read_all_rendered(
                    self.prop_card.unfolded,
                    self.prop_card.more_open,
                    &|path| self.sorted_order(path),
                ))
            } else {
                Some(self.doc.copy_node_rendered(p, &|path| self.sorted_order(path)))
            }
        } else {
            self.selection_range().map(|r| {
                self.doc.copy_rendered_range_with_fm(
                    &r,
                    self.prop_card.unfolded,
                    self.prop_card.more_open,
                    &|p| self.sorted_order(p),
                )
            })
        }
    }

    /// Copies the current selection as Markdown plain text plus a rendered
    /// HTML flavour (`Ctrl+C`, `Ctrl+X`).
    pub(crate) fn copy_with_html(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.copied() else { return false };
        let plain_only = self.modes.is_source()
            || (self.node_selection().is_none()
                && self.cells.sel.is_none()
                && self.selection_range().is_some_and(|r| {
                    !r.start_before
                        && !r.end_after
                        && r.task == marklore_core::select::TaskSel::None
                        && r.start.path == r.end.path
                        && (self.doc.is_code(&r.start.path)
                            || self.doc.is_frontmatter(&r.start.path)
                            || self.doc.is_local_raw_block(&r.start.path)
                            || self.doc.is_math_display(&r.start.path))
                }));
        if !plain_only
            && let Some(rc) = self.rendered_selection()
            && !(rc.html.is_empty() && rc.text.is_empty())
        {
            let wrapped = format!("<div {MARKLORE_MD_MARKER}>{}</div>", rc.html);
            write_rich_clipboard(&wrapped, &text, cx);
            return true;
        }
        Self::write_clipboard_text(text, cx);
        true
    }

    /// Copies the current selection as rendered HTML + clean plain text (`Ctrl+Shift+C`).
    pub(crate) fn copy_rendered(&mut self, cx: &mut Context<Self>) {
        if self.modes.is_source() {
            return;
        }
        let Some(rc) = self.rendered_selection() else {
            return;
        };
        if rc.html.is_empty() && rc.text.is_empty() {
            return;
        }
        write_rich_clipboard(&rc.html, &rc.text, cx);
        self.show_toast(marklore_core::i18n::t("已复制"), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_offset(payload: &str, key: &str) -> usize {
        let needle = format!("{key}:");
        let start = payload.find(&needle).unwrap() + needle.len();
        payload[start..start + 10].parse().unwrap()
    }

    #[test]
    fn format_cf_html_computes_exact_utf8_byte_offsets() {
        for frag in [
            "<p>Hello <strong>world</strong></p>",
            "<p>中文和公式 <span class=\"formula\">x^2</span> 🚀</p>",
        ] {
            let payload = format_cf_html(frag);
            let s_html = parse_offset(&payload, "StartHTML");
            let e_html = parse_offset(&payload, "EndHTML");
            let s_frag = parse_offset(&payload, "StartFragment");
            let e_frag = parse_offset(&payload, "EndFragment");

            assert_eq!(e_html, payload.len());
            assert_eq!(&payload[s_frag..e_frag], frag);
            assert!(&payload[s_html..e_html].starts_with("<html><body>\r\n<!--StartFragment-->"));
            assert!(&payload[s_html..e_html].ends_with("<!--EndFragment-->\r\n</body></html>"));
            assert_eq!(extract_cf_html_fragment(&payload), Some(frag));
        }
    }

    #[test]
    fn parse_cf_html_bytes_bounds_without_nul_and_trims_at_first_nul() {
        let frag = "<p>Hello <b>world</b></p>";
        let payload = format_cf_html(frag);

        // No trailing NUL in the clipboard block: still parses cleanly within block size.
        assert_eq!(parse_cf_html_bytes(payload.as_bytes()).as_deref(), Some(frag));

        // Trailing NUL followed by uninitialized/invalid bytes: stops at first NUL.
        let mut with_tail = payload.as_bytes().to_vec();
        with_tail.push(0);
        with_tail.extend_from_slice(&[0xff, 0xfe, b'X']);
        assert_eq!(parse_cf_html_bytes(&with_tail).as_deref(), Some(frag));

        // NUL truncating before EndFragment rejects out-of-bounds offset.
        let truncated_at_nul = {
            let mut b = payload.as_bytes().to_vec();
            let mid = b.len() - 40;
            b[mid] = 0;
            b
        };
        assert_eq!(parse_cf_html_bytes(&truncated_at_nul), None);

        // Empty block, leading NUL, or invalid UTF-8 before NUL returns None.
        assert_eq!(parse_cf_html_bytes(&[]), None);
        assert_eq!(parse_cf_html_bytes(b"\0ignored"), None);
        assert_eq!(parse_cf_html_bytes(&[0xff, 0xfe, 0]), None);
    }

    #[test]
    fn parse_cf_html_bytes_rejects_bad_header_offsets() {
        let frag = "<p>中文</p>";
        let payload = format_cf_html(frag);
        let s_pos = payload.find("StartFragment:").unwrap() + "StartFragment:".len();
        let e_pos = payload.find("EndFragment:").unwrap() + "EndFragment:".len();
        let s_val: usize = payload[s_pos..s_pos + 10].parse().unwrap();
        let e_val: usize = payload[e_pos..e_pos + 10].parse().unwrap();

        let with_offsets = |s: &str, e: &str| {
            format!(
                "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:{s}\r\nEndFragment:{e}\r\n<html><body>\r\n<!--StartFragment-->{frag}<!--EndFragment-->\r\n</body></html>"
            )
        };

        // EndFragment beyond block (even with valid <!--StartFragment--> markers present).
        let beyond = with_offsets(&format!("{s_val:010}"), &format!("{:010}", payload.len() + 5));
        assert_eq!(parse_cf_html_bytes(beyond.as_bytes()), None);

        // StartFragment beyond block.
        let start_beyond = with_offsets(&format!("{:010}", payload.len() + 1), &format!("{:010}", payload.len() + 2));
        assert_eq!(parse_cf_html_bytes(start_beyond.as_bytes()), None);

        // Reversed StartFragment > EndFragment.
        let reversed = with_offsets(&format!("{e_val:010}"), &format!("{s_val:010}"));
        assert_eq!(parse_cf_html_bytes(reversed.as_bytes()), None);

        // Offsets splitting multi-byte UTF-8 character '中' (at s_val + 3..s_val + 6).
        let bad_start = with_offsets(&format!("{:010}", s_val + 4), &format!("{e_val:010}"));
        assert_eq!(parse_cf_html_bytes(bad_start.as_bytes()), None);
        let bad_end = with_offsets(&format!("{s_val:010}"), &format!("{:010}", s_val + 4));
        assert_eq!(parse_cf_html_bytes(bad_end.as_bytes()), None);

        // Malformed / negative / non-numeric / half-present header offsets.
        let negative = with_offsets("-000000001", &format!("{e_val:010}"));
        assert_eq!(parse_cf_html_bytes(negative.as_bytes()), None);
        let alpha = with_offsets("0000000abc", &format!("{e_val:010}"));
        assert_eq!(parse_cf_html_bytes(alpha.as_bytes()), None);
        let half = format!(
            "Version:0.9\r\nStartFragment:{s_val:010}\r\n<!--StartFragment-->{frag}<!--EndFragment-->"
        );
        assert_eq!(parse_cf_html_bytes(half.as_bytes()), None);

        // Whitespace-only fragment returns None.
        let blank = format_cf_html("   \r\n  ");
        assert_eq!(parse_cf_html_bytes(blank.as_bytes()), None);

        // Marker-only HTML (no StartFragment/EndFragment headers) extracts marker span.
        let markers_only = b"<html><body><!--StartFragment--><em>ok</em><!--EndFragment--></body></html>";
        assert_eq!(parse_cf_html_bytes(markers_only).as_deref(), Some("<em>ok</em>"));

        // Plain non-HTML text with no headers or markers returns None.
        assert_eq!(parse_cf_html_bytes(b"Version:0.9\r\nplain text"), None);
    }

    #[test]
    fn parse_cf_html_bytes_handles_non_utf8_slack_after_end_html() {
        let frag = "<p>中文 <b>ok</b></p>";
        let payload = format_cf_html(frag);

        // No trailing NUL, uninitialized non-UTF-8 slack bytes after </html>.
        let mut with_slack = payload.as_bytes().to_vec();
        with_slack.extend_from_slice(&[0xff, 0xfe, 0x80]);
        assert_eq!(parse_cf_html_bytes(&with_slack).as_deref(), Some(frag));

        // EndHTML:0000000000 header with valid fragment offsets and trailing non-UTF-8 slack.
        let s_frag = parse_offset(&payload, "StartFragment");
        let e_frag = parse_offset(&payload, "EndFragment");
        let zero_end_html = format!(
            "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:{s_frag:010}\r\nEndFragment:{e_frag:010}\r\n<html><body>\r\n<!--StartFragment-->{frag}<!--EndFragment-->\r\n</body></html>"
        );
        let mut zero_slack = zero_end_html.into_bytes();
        zero_slack.push(0xff);
        assert_eq!(parse_cf_html_bytes(&zero_slack).as_deref(), Some(frag));

        // Non-UTF-8 byte before EndHTML (inside </body></html>) must be rejected.
        let mut bad_before_end_html = payload.as_bytes().to_vec();
        let end_idx = bad_before_end_html.len() - 2;
        bad_before_end_html[end_idx] = 0xff;
        assert_eq!(parse_cf_html_bytes(&bad_before_end_html), None);

        // Non-UTF-8 byte inside fragment must be rejected.
        let mut bad_in_frag = payload.as_bytes().to_vec();
        bad_in_frag[s_frag + 4] = 0xff;
        assert_eq!(parse_cf_html_bytes(&bad_in_frag), None);

        // Marker-only HTML (no header offsets) with trailing non-UTF-8 byte must be rejected.
        let mut markers_slack = b"<html><body><!--StartFragment--><em>ok</em><!--EndFragment--></body></html>".to_vec();
        markers_slack.push(0xff);
        assert_eq!(parse_cf_html_bytes(&markers_slack), None);
    }
}
