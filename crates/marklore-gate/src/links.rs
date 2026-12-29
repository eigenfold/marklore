//! Editor link resolution, Ctrl+click opening, same-note heading scroll, and
//! delayed hover tooltips matching the Marklore Electron editor.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, MouseMoveEvent, Pixels, Point,
    Subscription, Task, Window, px,
};
use marklore_core::edit::{Step, TextPath, block_at};
use marklore_core::i18n::{t, tf};
use marklore_core::linktarget::{LinkTarget, Place};
use marklore_core::model::plain;
use marklore_core::slug::{
    LegacyHeadingMatch, find_legacy_heading, for_each_heading, heading_anchors, heading_text,
    legacy_raw_heading_anchors, walk_blocks,
};
use marklore_core::treeops::is_markdown_path;
use marklore_core::{Block, Document, Inline, RawKind};

use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget};
use crate::tooltip::{self, CTRL_DELAY, DEFAULT_DELAY, REST_SLOP};

#[cfg(feature = "shot")]
static SCRIPT_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "shot")]
pub fn enable_script_mode() {
    SCRIPT_MODE.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_script_mode() -> bool {
    #[cfg(feature = "shot")]
    {
        SCRIPT_MODE.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(feature = "shot"))]
    {
        false
    }
}

/// Who asked to bring something into view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RevealAsker {
    Caret,
    Find { scan_gen: u64, match_index: usize },
    AiMark { id: String },
    FootnoteLink { num: usize },
    HeadingLink,
}

/// What should be brought into view.
#[derive(Clone, Debug)]
pub(crate) enum RevealTarget {
    Caret { smooth_near: bool },
    TextRange {
        path: TextPath,
        spans: Vec<crate::find::HitSpan>,
        index_slot: Option<usize>,
        block_fallback: bool,
        align_top: bool,
    },
    FootnoteDef { num: usize, align_top: bool },
    PendingAnchor(String),
}

/// One unified request to bring the caret, a find match, an AI mark, a
/// footnote, or a heading link into view once the list paints the live
/// document revision and layout.
#[derive(Clone, Debug)]
pub(crate) struct RevealRequest {
    pub(crate) asker: RevealAsker,
    pub(crate) doc_rev: u64,
    pub(crate) target: RevealTarget,
    pub(crate) tries: u8,
    pub(crate) max_tries: u8,
}

impl RevealRequest {
    pub(crate) fn pinned_path(&self) -> Option<&TextPath> {
        match &self.target {
            RevealTarget::TextRange { path, .. } => Some(path),
            _ => None,
        }
    }
}

/// Opens an external HTTP(S) URL, or logs `opened web <url>` in script mode
/// so automated tests never launch a browser.
pub fn open_web_url(url: &str, cx: &mut App) {
    if is_script_mode() {
        crate::log(&format!("opened web {url}"));
        return;
    }
    cx.open_url(url);
}

/// Electron's executable/script/shortcut block list (`desktop/links.mjs`) plus
/// runnable macOS bundles, scripts, packages, disk images, and internet shortcuts.
pub fn is_blocked_executable(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "exe"
                | "com"
                | "bat"
                | "cmd"
                | "ps1"
                | "psm1"
                | "psd1"
                | "vbs"
                | "vbe"
                | "js"
                | "jse"
                | "wsf"
                | "wsh"
                | "msi"
                | "msp"
                | "scr"
                | "cpl"
                | "reg"
                | "lnk"
                | "url"
                | "appref-ms"
                | "application"
                | "scf"
                | "hta"
                | "dll"
                | "pif"
                | "app"
                | "command"
                | "terminal"
                | "tool"
                | "workflow"
                | "scpt"
                | "scptd"
                | "applescript"
                | "osax"
                | "pkg"
                | "mpkg"
                | "dmg"
                | "action"
                | "inetloc"
                | "webloc"
                | "sh"
                | "zsh"
                | "bash"
                | "jar"
        )
    })
}

/// Electron's allowed attachment/media extensions (`desktop/links.mjs`).
pub fn is_allowed_local_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "pdf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "odt"
                | "ods"
                | "odp"
                | "rtf"
                | "csv"
                | "tsv"
                | "tex"
                | "bib"
                | "json"
                | "yml"
                | "yaml"
                | "xml"
                | "log"
                | "ipynb"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "avif"
                | "svg"
                | "tif"
                | "tiff"
                | "ico"
                | "mp3"
                | "mp4"
                | "m4a"
                | "m4v"
                | "wav"
                | "flac"
                | "ogg"
                | "aac"
                | "opus"
                | "webm"
                | "mov"
                | "avi"
                | "mkv"
                | "zip"
                | "7z"
                | "rar"
                | "htm"
                | "html"
        )
    })
}

/// Opens a local attachment in the system default app (`ShellExecuteW`),
/// rechecking guards immediately before launch (`desktop/links.mjs`).
/// In script mode, logs `opened local <path>` without launching an app.
pub fn open_local_file(path: &Path) -> Result<(), String> {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let clean = crate::appshell::plain_path(&real);
    let s = clean.to_string_lossy();
    if s.starts_with(r"\\") || s.starts_with("//") {
        return Err(t("不支持打开网络路径").into());
    }
    if is_blocked_executable(&clean) {
        return Err(t("不从笔记启动程序、脚本或快捷方式；请在文件夹中自行打开。").into());
    }
    if !is_allowed_local_file(&clean) {
        return Err(t("此文件类型暂不直接启动，请在文件夹中打开。").into());
    }
    if !clean.is_file() {
        return Err(t("链接目标不是普通文件").into());
    }
    if is_script_mode() {
        crate::log(&format!("opened local {}", clean.display()));
        return Ok(());
    }
    shell_execute_open(&clean)
}

#[cfg(windows)]
fn shell_execute_open(path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> *mut c_void;
    }

    let op: Vec<u16> = "open\0".encode_utf16().collect();
    let mut file: Vec<u16> = path.as_os_str().encode_wide().collect();
    file.push(0);
    let rc = unsafe { ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL) } as usize;
    if rc > 32 {
        Ok(())
    } else {
        Err(tf!("ShellExecuteW 错误码 {rc}", rc => rc))
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn safe_open_arg(path: &Path) -> std::ffi::OsString {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        let mut prefixed = std::ffi::OsString::from("./");
        prefixed.push(path.as_os_str());
        prefixed
    } else {
        path.as_os_str().to_os_string()
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn open_via_command(open_bin: &Path, path: &Path) -> Result<(), String> {
    let out = std::process::Command::new(open_bin)
        .arg(safe_open_arg(path))
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !stderr.is_empty() {
            Err(stderr)
        } else {
            Err(format!("open exited with {}", out.status))
        }
    }
}

#[cfg(target_os = "macos")]
fn shell_execute_open(path: &Path) -> Result<(), String> {
    open_via_command(Path::new("/usr/bin/open"), path)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn shell_execute_open(_path: &Path) -> Result<(), String> {
    Err(t("当前平台暂不支持打开本地附件").into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedLink {
    Web(String),
    Heading {
        anchor: String,
    },
    Note {
        path: PathBuf,
        display: String,
        anchor: Option<String>,
    },
    MissingNote {
        path: PathBuf,
        display: String,
        anchor: Option<String>,
    },
    Folder {
        path: PathBuf,
        display: String,
    },
    LocalFile {
        path: PathBuf,
        display: String,
    },
    MissingLocalFile {
        path: PathBuf,
        display: String,
    },
    BlockedExecutable {
        path: PathBuf,
        display: String,
    },
    Unsupported(String),
}

pub(crate) fn unsupported_link_message(target: &str) -> &'static str {
    match LinkTarget::read(target).place {
        Place::Own => t("无效链接"),
        Place::Share => t("暂不支持网络共享路径，请使用本机磁盘文件"),
        Place::NoFile => t("不支持此链接协议"),
        Place::Relative | Place::Absolute => t("此文件类型暂不直接启动，请在文件夹中打开。"),
    }
}

/// The note (and optional `#anchor`) `href` in `base_file` names, without
/// touching the disk. Returns `None` for web URLs, unsupported schemes,
/// non-note files, and what `LinkTarget::file` has no file for.
pub(crate) fn resolve_note_target_lexical(base_file: &Path, href: &str) -> Option<(PathBuf, Option<String>)> {
    let link = LinkTarget::read(href);
    let path = link.file(base_file)?;
    is_markdown_path(&path).then_some((path, link.anchor))
}

pub fn resolve_link(base_file: &Path, href: &str) -> ResolvedLink {
    resolve_target(base_file, LinkTarget::read(href))
}

/// `resolve_link` for a link that is read already.
pub(crate) fn resolve_target(base_file: &Path, link: LinkTarget) -> ResolvedLink {
    if matches!(link.scheme.as_deref(), Some("http" | "https")) {
        return ResolvedLink::Web(link.address);
    }
    let file = link.file(base_file);
    let LinkTarget { address, place, path: target, anchor, .. } = link;
    let display = match (place, &anchor) {
        (Place::Own, Some(anchor)) => return ResolvedLink::Heading { anchor: anchor.clone() },
        (Place::Own, None) => base_file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        (_, Some(a)) => format!("{target}#{a}"),
        (_, None) => target.clone(),
    };
    let Some(path) = file else {
        return match place {
            // The note has no folder yet for the link to start from.
            Place::Relative if is_markdown_path(&target) => {
                ResolvedLink::MissingNote { path: PathBuf::from(target), display, anchor }
            }
            Place::Relative => ResolvedLink::MissingLocalFile { path: PathBuf::from(target), display },
            _ => ResolvedLink::Unsupported(address),
        };
    };
    if !is_markdown_path(&path) {
        if is_blocked_executable(&path) {
            return ResolvedLink::BlockedExecutable { path, display };
        }
        if path.is_dir() {
            return ResolvedLink::Folder { path, display };
        }
        if is_allowed_local_file(&path) {
            return if path.is_file() {
                ResolvedLink::LocalFile { path, display }
            } else {
                ResolvedLink::MissingLocalFile { path, display }
            };
        }
        return ResolvedLink::Unsupported(display);
    }
    if path.is_file() {
        ResolvedLink::Note {
            path,
            display,
            anchor,
        }
    } else {
        ResolvedLink::MissingNote {
            path,
            display,
            anchor,
        }
    }
}

fn inlines_have_explicit_anchor(inlines: &[Inline], anchor: &str) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Raw { source } => marklore_core::rawview::html_has_explicit_anchor(source, anchor),
        Inline::Link { children, .. } | Inline::Html { children, .. } => {
            inlines_have_explicit_anchor(children, anchor)
        }
        _ => false,
    })
}

/// A heading's label in link tooltips and backlink groups: its text with
/// whitespace collapsed, or its plain text when that is empty.
fn heading_label(content: &[Inline], text: &str) -> String {
    let label = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.is_empty() { plain(content) } else { label }
}

/// The first heading (by its slug) or explicit `<a id>` named `anchor` in
/// document order, else the first heading whose slug matches it ignoring
/// ASCII case.
fn walk_anchor_exact(doc: &Document, anchor: &str) -> Option<(TextPath, String)> {
    let mut heads = heading_anchors(doc).into_iter();
    let mut ci_match = None;
    let exact = walk_blocks(doc, |path, block, _| match block {
        Block::Heading { content, .. } => {
            let text = heading_text(content);
            let slug = heads.next().map(|h| h.id).unwrap_or_default();
            if slug == anchor {
                return Some((path.clone(), heading_label(content, &text)));
            }
            if ci_match.is_none() && slug.eq_ignore_ascii_case(anchor) {
                ci_match = Some((path.clone(), heading_label(content, &text)));
            }
            None
        }
        Block::Paragraph(inlines) => {
            inlines_have_explicit_anchor(inlines, anchor).then(|| (path.clone(), format!("#{anchor}")))
        }
        Block::Raw { kind: RawKind::Html | RawKind::Other, source, .. } => {
            marklore_core::rawview::html_has_explicit_anchor(source, anchor)
                .then(|| (path.clone(), format!("#{anchor}")))
        }
        _ => None,
    });
    exact.or(ci_match)
}

/// A heading named `anchor` in a form earlier versions wrote, for a fragment
/// no heading or anchor has now: Electron's link picker took its slug from
/// the heading's Markdown line ([`raw_line_heading`]), Marklore's own copies
/// before they followed Electron's pattern from Rust's character classes
/// ([`legacy_heading_slug`]). When the two compatibility forms name different
/// headings in the same note, treat the anchor as ambiguous (`None`).
fn older_heading_form(doc: &Document, raw: &RawHeadings, anchor: &str) -> Option<(TextPath, String)> {
    let raw = raw_line_heading(doc, raw, anchor);
    let legacy = match find_legacy_heading(doc, anchor) {
        LegacyHeadingMatch::Ambiguous => return None,
        LegacyHeadingMatch::One(path) => {
            let Block::Heading { content, .. } = block_at(&doc.blocks[path.block].block, &path.steps)? else {
                return None;
            };
            Some((path, heading_label(content, &heading_text(content))))
        }
        LegacyHeadingMatch::None => None,
    };
    match (raw, legacy) {
        (Some(r), Some(l)) if r.0 != l.0 => None,
        (Some(r), _) => Some(r),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread read a whole note's heading lines, and reparsed
    /// one list for its headings (tests only).
    pub(crate) static HEADING_READS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// What [`raw_line_heading`] needs from the whole note, whichever anchor it
/// looks for: the note's text and the headings the link index reads in it.
struct RawHeadings {
    text: String,
    /// Each top-level block's bytes in `text`.
    ranges: Vec<Range<usize>>,
    /// Line and slug of each heading the index reads.
    heads: Vec<(u32, String)>,
    /// Where each line starts in `text`; lines count from after a byte order mark.
    starts: Vec<usize>,
    /// Heading spans of the lists reparsed so far, by block.
    reparsed: RefCell<HashMap<usize, Vec<Option<Range<usize>>>>>,
}

impl RawHeadings {
    fn new(doc: &Document) -> Self {
        #[cfg(test)]
        HEADING_READS.with(|n| n.set((n.get().0 + 1, n.get().1)));
        let (text, ranges) = doc.save_with_ranges();
        let bom = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
        let body = &text[bom..];
        let heads = legacy_raw_heading_anchors(body);
        let starts = marklore_core::properties::line_ranges(body)
            .map(|(line, _)| bom + line.start)
            .collect();
        Self { text, ranges, heads, starts, reparsed: RefCell::default() }
    }
}

/// The heading Electron's link picker would have named `anchor`. The picker
/// takes its anchors from the link index, which slugs each heading's
/// Markdown line (inline HTML tags left out) and numbers repeats over the
/// lines it reads as headings: not those after `>` or a list marker. So `See
/// [A](a.md)` gives `see-aamd` and `A**Σ**` gives `aσ` there.
fn raw_line_heading(doc: &Document, raw: &RawHeadings, anchor: &str) -> Option<(TextPath, String)> {
    let RawHeadings { text, ranges, heads, starts, reparsed } = raw;
    let hit = heads.iter().position(|(_, id)| id == anchor)?;
    let line_start = |line: u32| starts.get((line as usize).checked_sub(1)?).copied();
    let block_of = |line| {
        let at = line_start(line)?;
        ranges.iter().position(|r| r.start <= at && at < r.end)
    };
    let block = block_of(heads[hit].0)?;
    let mut paths = Vec::new();
    for_each_heading(doc, |path, _, _, _| {
        if path.block == block {
            paths.push(path.clone());
        }
        (path.block > block).then_some(())
    });
    if paths.is_empty() {
        return None;
    }
    let mut reparsed = reparsed.borrow_mut();
    let path = if matches!(doc.blocks[block].block, Block::Heading { .. }) {
        paths.into_iter().next()?
    } else {
        let block_range = &ranges[block];
        let block_text = &text[block_range.clone()];
        let spans = if let Some(cached) = doc.slot_heading_spans_matching(block, block_text) {
            Some(cached)
        } else if paths.len() > 1
            && paths.iter().any(|p| p.steps.iter().any(|s| matches!(s, Step::List(..))))
        {
            let spans = reparsed.entry(block).or_insert_with(|| {
                #[cfg(test)]
                HEADING_READS.with(|n| n.set((n.get().0, n.get().1 + 1)));
                doc.block_heading_spans(block, block_text).into_owned()
            });
            Some(spans.as_slice())
        } else {
            None
        };
        if let Some(spans) = spans
            && spans.len() == paths.len()
            && spans.iter().any(Option::is_some)
        {
            // Reuse the document parse's heading byte spans to match the exact
            // indexed line without reparsing the container or snapping nearby.
            let start = line_start(heads[hit].0)?;
            let end = text[start..block_range.end]
                .find(['\r', '\n'])
                .map_or(block_range.end, |nl| start + nl);
            let rel_start = start.saturating_sub(block_range.start);
            let rel_end = end.saturating_sub(block_range.start);
            paths
                .into_iter()
                .zip(spans.iter())
                .find_map(|(p, span)| {
                    let s = span.as_ref()?;
                    (s.start < rel_end && s.end > rel_start).then_some(p)
                })?
        } else {
            let nth = heads[..hit].iter().filter(|(line, _)| block_of(*line) == Some(block)).count();
            paths
                .into_iter()
                .filter(|p| {
                    // The index skips headings after a quote or list marker and
                    // headings indented at least four spaces in a nested list.
                    let lists: Vec<&Step> = p.steps.iter().filter(|s| matches!(s, Step::List(..))).collect();
                    !p.steps.iter().any(|s| matches!(s, Step::Quote(_)))
                        && match lists[..] {
                            [] => true,
                            [Step::List(_, c)] => *c > 0,
                            _ => false,
                        }
                })
                .nth(nth)?
        }
    };
    let Block::Heading { content, .. } = block_at(&doc.blocks[block].block, &path.steps)? else {
        return None;
    };
    Some((path, heading_label(content, &heading_text(content))))
}

fn find_block_id_suffix_path(block: &Block, path: &TextPath, id: &str) -> Option<TextPath> {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            let text = plain(inlines);
            let trimmed = text.trim_end();
            let suffix = format!("^{id}");
            let matched = trimmed == suffix
                || trimmed
                    .strip_suffix(&suffix)
                    .is_some_and(|prefix| prefix.ends_with(char::is_whitespace));
            matched.then(|| path.clone())
        }
        Block::List { items, .. } => items.iter().enumerate().find_map(|(ii, item)| {
            item.blocks.iter().enumerate().find_map(|(ci, child)| {
                let mut cp = path.clone();
                cp.steps.push(Step::List(ii, ci));
                find_block_id_suffix_path(child, &cp, id)
            })
        }),
        Block::Quote(children) => children.iter().enumerate().find_map(|(ci, child)| {
            let mut cp = path.clone();
            cp.steps.push(Step::Quote(ci));
            find_block_id_suffix_path(child, &cp, id)
        }),
        Block::Details { children, .. } => children.iter().enumerate().find_map(|(ci, child)| {
            let mut cp = path.clone();
            cp.steps.push(Step::Details(ci));
            find_block_id_suffix_path(child, &cp, id)
        }),
        Block::Columns(cols) => cols.iter().enumerate().find_map(|(ci, col)| {
            col.blocks.iter().enumerate().find_map(|(bi, child)| {
                let mut cp = path.clone();
                cp.steps.push(Step::Column(ci, bi));
                find_block_id_suffix_path(child, &cp, id)
            })
        }),
        _ => None,
    }
}

/// Exact anchor lookup (rendered heading slugs, explicit `<a id="...">`,
/// and `^block-id` suffixes), without compatibility fallbacks.
pub(crate) fn find_anchor_path_exact(doc: &Document, anchor: &str) -> Option<(TextPath, String)> {
    if let Some(found) = walk_anchor_exact(doc, anchor) {
        return Some(found);
    }
    if let Some(id) = anchor.strip_prefix('^').filter(|s| !s.is_empty()) {
        for (ix, entry) in doc.blocks.iter().enumerate() {
            if let Some(p) = find_block_id_suffix_path(&entry.block, &TextPath::top(ix), id) {
                return Some((p, format!("#{anchor}")));
            }
        }
        return walk_anchor_exact(doc, id);
    }
    None
}

/// Looks up any number of anchors in one document. The older heading forms
/// need the whole note's text: it is written and read once, for the first
/// anchor that has no exact match, and kept for the others. The document
/// stays borrowed, so a lookup never outlives an edit.
pub(crate) struct AnchorLookup<'a> {
    doc: &'a Document,
    raw: OnceCell<RawHeadings>,
}

impl<'a> AnchorLookup<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        Self { doc, raw: OnceCell::new() }
    }

    pub(crate) fn doc(&self) -> &'a Document {
        self.doc
    }

    /// [`find_anchor_path`] in this document.
    pub(crate) fn path(&self, anchor: &str) -> Option<(TextPath, String)> {
        find_anchor_path_exact(self.doc, anchor).or_else(|| {
            let raw = self.raw.get_or_init(|| RawHeadings::new(self.doc));
            older_heading_form(self.doc, raw, anchor)
        })
    }

    /// [`find_heading_block`] in this document.
    pub(crate) fn block(&self, anchor: &str) -> Option<(usize, String)> {
        self.path(anchor).map(|(p, label)| (p.block, label))
    }
}

/// Finds the nested block path and display label matching `anchor`
/// (heading slug with Electron's deduplication, explicit `<a id="...">`,
/// or `^block-id` suffix across top-level blocks, lists, quotes, and details;
/// failing those, a heading named in a form earlier versions wrote).
/// For several anchors of one document, use one [`AnchorLookup`].
pub fn find_anchor_path(doc: &Document, anchor: &str) -> Option<(TextPath, String)> {
    AnchorLookup::new(doc).path(anchor)
}

/// Returns the paths of all enclosing `<details>` blocks whose body contains `path`.
pub fn enclosing_details_paths(path: &TextPath) -> Vec<TextPath> {
    let mut out = Vec::new();
    for k in 0..path.steps.len() {
        if let Step::Details(i) = path.steps[k] {
            let direct_summary = i == 0 && k + 1 == path.steps.len();
            if !direct_summary {
                out.push(TextPath {
                    block: path.block,
                    steps: path.steps[..k].to_vec(),
                    cell: None,
                });
            }
        }
    }
    out
}

/// Finds the top-level block index and display label matching `anchor`
/// (heading slug with Electron's deduplication, or an explicit `<a id="...">`).
pub fn find_heading_block(doc: &Document, anchor: &str) -> Option<(usize, String)> {
    AnchorLookup::new(doc).block(anchor)
}

fn read_note_title(path: &Path) -> Option<String> {
    let text = marklore_core::library::read_text_head(path, 16 * 1024).ok()?;
    let doc = Document::open(&text);
    for entry in &doc.blocks {
        match &entry.block {
            Block::Raw {
                kind: RawKind::FrontMatter,
                ..
            } => continue,
            Block::Heading {
                level: 1,
                content,
            } => {
                let label = heading_text(content).split_whitespace().collect::<Vec<_>>().join(" ");
                if !label.is_empty() {
                    return Some(label);
                }
                break;
            }
            _ => break,
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
}

#[derive(Clone, PartialEq)]
pub(crate) struct HoveredLink {
    pub path: TextPath,
    pub range: Range<usize>,
    pub dest: String,
    pub title: String,
    pub anchor_bounds: Bounds<Pixels>,
}

#[derive(Clone)]
struct TipData {
    title: Option<String>,
    target: String,
    hint: String,
    danger: bool,
}

#[derive(Default)]
pub(crate) struct LinkHoverState {
    hovered: Option<HoveredLink>,
    visible: bool,
    rest_from: Option<Point<Pixels>>,
    dismissed_key: Option<(TextPath, Range<usize>)>,
    pending: Option<Task<()>>,
    tip: Option<TipData>,
    last_origin: Rc<Cell<Option<Point<Pixels>>>>,
    _keystroke_sub: Option<Subscription>,
}

impl LinkHoverState {
    pub(crate) fn is_pointer_active(&self) -> bool {
        self.hovered.is_some() || self.visible || self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_visible(&self) -> bool {
        self.visible
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn new(cx: &mut Context<Editor>) -> Self {
        let sub = cx.observe_keystrokes(|e, _, _, cx| {
            e.dismiss_link_tooltip(true, cx);
        });
        Self {
            _keystroke_sub: Some(sub),
            ..Default::default()
        }
    }
}

pub(crate) fn dispatch_editor_pointer_move(
    ed: &gpui::Entity<Editor>,
    ev: &MouseMoveEvent,
    over: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let needs_update = {
        let e = ed.read(cx);
        let in_preview_card = e.preview_bounds(cx).is_some_and(|b| b.contains(&ev.position));
        if in_preview_card {
            e.dragging
                || e.math_edit.pressed.is_some()
                || e.backlinks.has_close_timer()
                || e.has_peek_wait()
                || e.note_peek().is_some_and(|pk| pk.read(cx).has_leave_timer())
        } else {
            e.dragging
                || e.math_edit.pressed.is_some()
                || e.link_hover.is_pointer_active()
                || e.is_preview_visible(cx)
                || e.prose_peek.hovered.is_some()
                || e.backlinks.is_pointer_active()
                || (over
                    && ev.pressed_button.is_none()
                    && (e.link_at_point(ev.position).is_some()
                        || e.backlinks
                            .badge_hits
                            .borrow()
                            .values()
                            .any(|b| b.contains(&ev.position))))
        }
    };
    if needs_update {
        let allowed = crate::linkpreview::page_allows_peek(window, ev.position, cx);
        ed.update(cx, |e, cx| {
            e.drag_move(ev, window, cx);
            e.on_link_pointer_move(ev, over && allowed, window, cx);
            e.on_backlinks_pointer_move(
                ev.position,
                allowed && crate::keys::primary_or_ctrl(&ev.modifiers),
                ev.pressed_button.is_some(),
                window,
                cx,
            );
        });
    }
}

impl Editor {
    pub(crate) fn needs_post_paint(&self, window: &Window) -> bool {
        !self.paint_shows_doc()
            || (!self.bubble.is_shown() && self.bubble.focus.is_focused(window))
            || (!self.dragging && self.sel().is_some())
            || self.bubble.anchor.is_some()
            || self.bubble.is_shown()
            || self.outline_target.is_some()
            || self.spy_needs_update()
            || self.has_pending_reveal()
            || self.zoom_pin.is_some()
            || self.reveal > 0
    }

    /// The link under the pointer (its tooltip, the link preview).
    pub(crate) fn link_at_point(&self, pos: Point<Pixels>) -> Option<HoveredLink> {
        for (path, (bounds, lay)) in self.painted_for(pos).filter(|(_, (b, _))| b.contains(&pos)) {
            if let Some((range, meta, local_rect)) = lay.link_at(pos - bounds.origin) {
                return Some(HoveredLink {
                    path: path.clone(),
                    range,
                    dest: meta.dest.clone(),
                    title: meta.title.clone(),
                    anchor_bounds: Bounds::new(bounds.origin + local_rect.origin, local_rect.size),
                });
            }
        }
        None
    }

    fn build_tip_data(&self, hit: &HoveredLink) -> TipData {
        match resolve_link(&self.file, &hit.dest) {
            ResolvedLink::Web(url) => TipData {
                title: (!hit.title.is_empty()).then(|| hit.title.clone()),
                target: url,
                hint: t("Ctrl+点击 在浏览器中打开").to_string(),
                danger: false,
            },
            ResolvedLink::Heading { anchor } => {
                if let Some(entry) = self.footnotes.entry_by_anchor(&anchor) {
                    TipData {
                        title: Some(tf!("脚注 [{}]", entry.num)),
                        target: format!("[^{}]", entry.label),
                        hint: t("点击跳转到脚注").to_string(),
                        danger: false,
                    }
                } else {
                    match find_heading_block(&self.doc, &anchor) {
                        Some((_, heading)) => TipData {
                            title: Some(heading),
                            target: format!("#{anchor}"),
                            hint: t("Ctrl+点击 跳转到标题").to_string(),
                            danger: false,
                        },
                        None => TipData {
                            title: Some(t("没有找到锚点").to_string()),
                            target: format!("#{anchor}"),
                            hint: t("当前笔记中无此标题").to_string(),
                            danger: true,
                        },
                    }
                }
            }
            ResolvedLink::Note {
                path,
                display,
                anchor,
            } => {
                let base_title = read_note_title(&path)
                    .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let title = match &anchor {
                    Some(a) => format!("{base_title} › #{a}"),
                    None => base_title,
                };
                TipData {
                    title: Some(title),
                    target: display,
                    hint: t("Ctrl+点击 在新标签页打开").to_string(),
                    danger: false,
                }
            }
            ResolvedLink::MissingNote { display, .. } => TipData {
                title: Some(t("链接的笔记不存在").to_string()),
                target: display,
                hint: t("目标文件不存在").to_string(),
                danger: true,
            },
            ResolvedLink::Folder { path, display } => TipData {
                title: path.file_name().map(|n| n.to_string_lossy().into_owned()),
                target: display,
                hint: t("Ctrl+点击 打开目录页").to_string(),
                danger: false,
            },
            ResolvedLink::LocalFile { path, display } => TipData {
                title: (!hit.title.is_empty())
                    .then(|| hit.title.clone())
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned())),
                target: display,
                hint: t("Ctrl+点击 用系统默认程序打开").to_string(),
                danger: false,
            },
            ResolvedLink::MissingLocalFile { display, .. } => TipData {
                title: Some(t("链接的文件不存在").to_string()),
                target: display,
                hint: t("目标文件不存在").to_string(),
                danger: true,
            },
            ResolvedLink::BlockedExecutable { display, .. } => TipData {
                title: Some(t("已阻止启动此文件").to_string()),
                target: display,
                hint: t("不从笔记启动程序、脚本或快捷方式；请在文件夹中自行打开。").to_string(),
                danger: true,
            },
            ResolvedLink::Unsupported(target) => TipData {
                title: (!hit.title.is_empty()).then(|| hit.title.clone()),
                target: if target.is_empty() { hit.dest.clone() } else { target },
                hint: t("此文件类型暂不直接启动，请在文件夹中打开。").to_string(),
                danger: true,
            },
        }
    }

    fn arm_link_tooltip(&mut self, hit: HoveredLink, pos: Point<Pixels>, ctrl: bool, cx: &mut Context<Self>) {
        let delay = if ctrl { CTRL_DELAY } else { DEFAULT_DELAY };
        self.link_hover.hovered = Some(hit.clone());
        self.link_hover.rest_from = Some(pos);
        self.link_hover.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |ed, cx| {
                if ed.blocks_hover_peek() {
                    ed.link_hover.pending = None;
                    return;
                }
                let Some(cur) = ed.link_hover.hovered.as_ref() else {
                    return;
                };
                if cur.path != hit.path || cur.range != hit.range {
                    return;
                }
                ed.link_hover.pending = None;
                ed.link_hover.tip = Some(ed.build_tip_data(cur));
                ed.link_hover.visible = true;
                cx.notify();
            });
        }));
    }

    fn hide_link_tooltip_keep_hover(&mut self, cx: &mut Context<Self>) {
        self.link_hover.pending = None;
        if self.link_hover.visible {
            self.link_hover.visible = false;
            self.link_hover.tip = None;
            self.link_hover.last_origin.set(None);
            cx.notify();
        }
    }

    pub(crate) fn on_link_pointer_move(
        &mut self,
        ev: &MouseMoveEvent,
        over_editor: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.on_preview_pointer_move(ev, over_editor, window, cx) {
            if self.link_hover.is_pointer_active() {
                self.dismiss_link_tooltip(false, cx);
            }
            return;
        }
        if !over_editor {
            self.dismiss_link_tooltip(false, cx);
            return;
        }
        let preview_mode = crate::settings::current().link_preview;
        if matches!(preview_mode, crate::settings::LinkPreviewMode::Off)
            || self.dragging
            || ev.pressed_button.is_some()
            || self.ctx_menu.is_some()
            || self.modal_dialog.is_some()
            || self.link_box.is_some()
            || self.find_bar_bounds().is_some_and(|b| b.contains(&ev.position))
            || !self.list.viewport_bounds().contains(&ev.position)
        {
            self.link_hover.dismissed_key = None;
            self.dismiss_link_tooltip(false, cx);
            return;
        }

        let Some(hit) = self.link_at_point(ev.position) else {
            self.link_hover.dismissed_key = None;
            self.dismiss_link_tooltip(false, cx);
            return;
        };

        let ctrl = crate::keys::primary_or_ctrl(&ev.modifiers);
        if matches!(preview_mode, crate::settings::LinkPreviewMode::Ctrl) && !ctrl {
            self.link_hover.dismissed_key = None;
            self.hide_link_tooltip_keep_hover(cx);
            self.link_hover.hovered = Some(hit);
            self.link_hover.rest_from = Some(ev.position);
            return;
        }

        let key = (hit.path.clone(), hit.range.clone());
        if self.link_hover.dismissed_key.as_ref() == Some(&key) {
            return;
        }

        let same_link = self
            .link_hover
            .hovered
            .as_ref()
            .is_some_and(|h| h.path == hit.path && h.range == hit.range);
        if same_link {
            if self.link_hover.visible {
                return;
            }
            if self.link_hover.pending.is_some()
                && self.link_hover.rest_from.is_some_and(|from| {
                    let dx = f32::from(ev.position.x - from.x);
                    let dy = f32::from(ev.position.y - from.y);
                    dx.hypot(dy) <= REST_SLOP
                })
            {
                return;
            }
        } else if self.link_hover.visible {
            self.link_hover.visible = false;
            self.link_hover.tip = None;
            self.link_hover.last_origin.set(None);
            cx.notify();
        }

        self.arm_link_tooltip(hit, ev.position, ctrl, cx);
    }

    /// Ctrl went down or up with the pointer resting at `pointer` (`None`:
    /// outside the window).
    pub(crate) fn on_link_modifiers_changed(
        &mut self,
        ctrl: bool,
        pointer: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.on_preview_modifiers_changed(ctrl, pointer, window, cx);
        self.on_backlinks_ctrl_changed(ctrl, pointer, window, cx);
        let preview_mode = crate::settings::current().link_preview;
        if matches!(preview_mode, crate::settings::LinkPreviewMode::Off) {
            return;
        }
        if ctrl && pointer.is_none() {
            self.link_hover.pending = None;
            return;
        }
        if !ctrl {
            if matches!(preview_mode, crate::settings::LinkPreviewMode::Ctrl) {
                self.hide_link_tooltip_keep_hover(cx);
            }
            return;
        }
        if matches!(preview_mode, crate::settings::LinkPreviewMode::Ctrl) {
            if self.link_hover.visible || self.link_hover.pending.is_some() {
                return;
            }
            if let (Some(pos), Some(rested)) = (pointer, self.link_hover.hovered.as_ref())
                && let Some(hit) = self.preview_link_at(pos, cx)
                && hit.path == rested.path
                && hit.range == rested.range
                && !crate::linkpreview::is_preview_eligible(&hit.dest)
            {
                self.link_hover.dismissed_key = None;
                self.arm_link_tooltip(hit, pos, true, cx);
            }
            return;
        }
        if self.link_hover.visible || self.link_hover.pending.is_none() {
            return;
        }
        if let (Some(hit), Some(pos)) = (self.link_hover.hovered.clone(), self.link_hover.rest_from) {
            self.arm_link_tooltip(hit, pos, true, cx);
        }
    }

    pub(crate) fn blocks_hover_peek(&self) -> bool {
        self.dragging || self.has_l3_modal() || self.ctx_menu.is_some() || self.link_box.is_some()
            || self.breadcrumb.has_open_menu()
            || self.index_view.as_ref().is_some_and(|ix| ix.drag.is_some() || ix.relocate.is_some())
    }

    pub(crate) fn preview_link_at(&self, pos: Point<Pixels>, cx: &App) -> Option<HoveredLink> {
        if self.blocks_hover_peek() || !self.list.viewport_bounds().contains(&pos)
            || self.preview_overlay_contains(pos, cx)
        {
            return None;
        }
        self.link_at_point(pos)
    }

    /// Whether a link or a row of the backlinks card waits for its preview.
    pub(crate) fn has_peek_wait(&self) -> bool {
        self.prose_peek.has_pending()
            || self.link_hover.pending.is_some()
            || self.backlinks.card.as_ref().is_some_and(|open| open.peek.is_waiting())
    }

    /// A shortcut with Ctrl or a press: Ctrl was not held to see a preview.
    pub(crate) fn stop_peek_waits(&mut self, cx: &mut Context<Self>) {
        self.stop_backlinks_wait();
        self.stop_hover_link_wait(cx);
        self.link_hover.pending = None;
    }

    pub(crate) fn close_contents_peek(&self, surface: crate::linkpreview::ContentsSurface, cx: &mut Context<Self>) {
        if let Some(pk) = self.note_peek().cloned() {
            pk.update(cx, |p, cx| p.close_contents_surface(surface, cx));
        }
    }

    pub(crate) fn library_root_for_path(&self, path: &Path, cx: &App) -> Option<PathBuf> {
        self.library_index
            .as_ref()
            .and_then(|lib| {
                lib.read(cx)
                    .roots
                    .iter()
                    .filter(|r| path.starts_with(r))
                    .max_by_key(|r| r.components().count())
                    .cloned()
            })
            .or_else(|| self.library_root.clone())
    }

    pub(crate) fn dismiss_link_tooltip(&mut self, remember_dismissed: bool, cx: &mut Context<Self>) {
        if remember_dismissed {
            if let Some(hit) = &self.link_hover.hovered {
                self.link_hover.dismissed_key = Some((hit.path.clone(), hit.range.clone()));
            }
        }
        self.link_hover.pending = None;
        if !remember_dismissed {
            self.link_hover.hovered = None;
            self.link_hover.rest_from = None;
        }
        if self.link_hover.visible {
            self.link_hover.visible = false;
            self.link_hover.tip = None;
            self.link_hover.last_origin.set(None);
            cx.notify();
        }
    }

    pub(crate) fn render_link_tooltip(
        &self,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.link_hover.visible {
            return None;
        }
        let hit = self.link_hover.hovered.as_ref()?;
        let tip = self.link_hover.tip.as_ref()?;
        let tip_size = tooltip::estimate_tip_size(
            tip.title.as_deref(),
            &tip.target,
            &tip.hint,
            window,
            cx,
        );
        let origin = tooltip::place_tooltip(hit.anchor_bounds, tip_size, window.viewport_size());
        self.link_hover.last_origin.set(Some(origin));
        let content = tooltip::link_tip_content(
            tip.title.as_deref(),
            &tip.target,
            &tip.hint,
            tip.danger,
            cx,
        );
        Some(tooltip::render_floating(origin, content, cx))
    }

    pub(crate) fn open_link(&mut self, dest: &str, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        self.open_link_target(LinkTarget::read(dest), disposition, window, cx);
    }

    /// `open_link` for a link that is read already.
    pub(crate) fn open_link_target(&mut self, link: LinkTarget, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(true, cx);
        self.stop_link_preview_wait(cx);
        let resolved = resolve_target(&self.file, link);
        self.open_resolved_link(resolved, disposition, window, cx);
    }

    pub(crate) fn open_resolved_link(&mut self, resolved: ResolvedLink, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        match resolved {
            ResolvedLink::Web(url) => self.confirm_external_link(url, window, cx),
            ResolvedLink::Heading { anchor } => self.scroll_to_heading(&anchor, window, cx),
            ResolvedLink::Note {
                path,
                display,
                anchor,
            } => {
                if is_script_mode() {
                    crate::log(&format!("opened note {display}"));
                }
                self.emit_event(EditorEvent::Open { target: OpenTarget::Note { path, anchor }, disposition }, cx);
            }
            ResolvedLink::MissingNote { display, .. } => {
                if is_script_mode() {
                    crate::log(&format!("opened missing-note {display}"));
                }
                let msg = tf!("链接的笔记不存在：{display}", display => display);
                self.status = msg.clone();
                self.show_toast(msg, cx);
                cx.notify();
            }
            ResolvedLink::Folder { path, display } => {
                if is_script_mode() {
                    crate::log(&format!("opened folder {display}"));
                }
                self.emit_event(EditorEvent::Open { target: OpenTarget::Folder(path), disposition }, cx);
            }
            ResolvedLink::LocalFile { path, display } => {
                if let Err(err) = open_local_file(&path) {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or(display);
                    let msg = tf!("无法打开 {name}：{err}", name => name, err => err);
                    self.status = msg.clone();
                    self.show_toast(msg, cx);
                }
                cx.notify();
            }
            ResolvedLink::MissingLocalFile { display, .. } => {
                if is_script_mode() {
                    crate::log(&format!("opened missing-local {display}"));
                }
                let msg = tf!("链接的文件不存在：{display}", display => display);
                self.status = msg.clone();
                self.show_toast(msg, cx);
                cx.notify();
            }
            ResolvedLink::BlockedExecutable { display, .. } => {
                if is_script_mode() {
                    crate::log(&format!("blocked executable {display}"));
                }
                let msg = t("不从笔记启动程序、脚本或快捷方式；请在文件夹中自行打开。");
                self.status = msg.to_string();
                self.show_toast(msg, cx);
                cx.notify();
            }
            ResolvedLink::Unsupported(target) => {
                if is_script_mode() {
                    crate::log(&format!("opened unsupported {target}"));
                }
                let msg = unsupported_link_message(&target);
                self.status = msg.to_string();
                self.show_toast(msg, cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn confirm_external_link(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_link_box(false, window, cx);
        self.close_ctx_menu(false, window, cx);
        let dlg = external_link_dialog(url, cx.weak_entity());
        self.open_dialog(dlg, window, cx);
    }

    pub(crate) fn scroll_to_heading(
        &mut self,
        anchor: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_to_heading_internal(anchor, true, window, cx);
    }

    pub(crate) fn scroll_to_heading_internal(
        &mut self,
        anchor: &str,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = record_history.then(|| self.nav_anchor(None));
        if let Some(ref_path) = self.footnotes.ref_target_by_anchor(anchor).cloned() {
            if is_script_mode() {
                crate::log(&format!("opened footnote-backref #{anchor} block={}", ref_path.block));
            }
            self.scroll_to_outline_path(&ref_path, window, cx);
            return;
        }
        if let Some(entry) = self.footnotes.entry_by_anchor(anchor).cloned() {
            if is_script_mode() {
                crate::log(&format!("opened footnote #{anchor} num={}", entry.num));
            }
            if !self.modes.is_read() {
                self.scroll_to_outline_path(&marklore_core::edit::TextPath::top(entry.def_block), window, cx);
                return;
            }
            if self.list.viewport_bounds().size.height <= px(0.0) {
                self.queue_pending_anchor(anchor.to_string());
                self.smooth_scroll.request_reveal_frame(window);
                return;
            }
            self.queue_reveal(
                RevealRequest {
                    asker: RevealAsker::FootnoteLink { num: entry.num },
                    doc_rev: self.doc_rev(),
                    target: RevealTarget::FootnoteDef { num: entry.num, align_top: true },
                    tries: 0,
                    max_tries: crate::find::MAX_REVEAL_TRIES,
                },
                window,
                Some(cx),
            );
            return;
        }
        if self.modes.is_source() {
            if let Some((line, col)) = marklore_core::backlinks::parse_line_col_anchor(anchor) {
                if self.jump_source_to_line_col(line, col, window, cx) {
                    if is_script_mode() {
                        crate::log(&format!("opened heading #{anchor} source"));
                    }
                    if let Some(orig) = origin {
                        let dest = self.nav_anchor(Some(anchor.to_string()));
                        self.emit_event(crate::editor::EditorEvent::HeadingJump { origin: orig, dest }, cx);
                    }
                }
                return;
            }
            if self.modes.source_pending() {
                self.commit_pending_source(cx);
            }
            if let Some((path, _)) = find_anchor_path(&self.doc, anchor)
                && self.jump_in_diff_source(path.block, window, cx)
            {
                if is_script_mode() {
                    crate::log(&format!("opened heading #{anchor} block={} source", path.block));
                }
                if let Some(orig) = origin {
                    let dest = self.nav_anchor(Some(anchor.to_string()));
                    self.emit_event(crate::editor::EditorEvent::HeadingJump { origin: orig, dest }, cx);
                }
                return;
            }
        }
        let mut unfolded = false;
        let mut target_path: Option<TextPath> = None;
        let target_ix = if let Some((line, col)) = marklore_core::backlinks::parse_line_col_anchor(anchor) {
            let src = self.doc.save();
            let hit = marklore_core::backlinks::line_col_target(&self.doc, &src, line, col);
            if let Some((ix, ordinal)) = hit {
                self.put_caret_on_link(ix, ordinal);
                let path = if self.caret.path.block == ix {
                    self.caret.path.clone()
                } else {
                    TextPath::top(ix)
                };
                unfolded = self.reveal_path_for_navigation(&path);
                if !path.steps.is_empty() || path.cell.is_some() {
                    target_path = Some(path);
                }
            }
            hit.map(|(block_ix, _)| (block_ix, self.block_to_list_item(block_ix).unwrap_or(block_ix)))
        } else if self.is_index_view() {
            if let Some((path, _)) = find_anchor_path(&self.doc, anchor) {
                let block_ix = path.block;
                unfolded = self.reveal_path_for_navigation(&path);
                if !path.steps.is_empty() || path.cell.is_some() {
                    target_path = Some(path);
                }
                self.block_to_list_item(block_ix).map(|item_ix| (block_ix, item_ix))
            } else {
                None
            }
        } else if let Some((path, _)) = find_anchor_path(&self.doc, anchor) {
            let ix = path.block;
            unfolded = self.reveal_path_for_navigation(&path);
            if !path.steps.is_empty() || path.cell.is_some() {
                target_path = Some(path);
            }
            Some((ix, ix))
        } else {
            None
        };
        let Some((block_ix, item_ix)) = target_ix else {
            if is_script_mode() {
                crate::log(&format!("opened missing-heading #{anchor}"));
            }
            let msg = tf!("没有找到锚点：{anchor}", anchor => anchor);
            self.status = msg.clone();
            self.show_toast(msg, cx);
            cx.notify();
            return;
        };
        if is_script_mode() {
            crate::log(&format!("opened heading #{anchor} block={item_ix}"));
        }
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            self.queue_pending_anchor(anchor.to_string());
            if let Some(orig) = origin {
                let dest = crate::history::NavAnchor {
                    block: item_ix,
                    in_source: false,
                    offset_y: 0.0,
                    caret_path: Some(self.caret.path.clone()),
                    caret_at: self.caret.at,
                    target_id: Some(anchor.to_string()),
                };
                self.emit_event(crate::editor::EditorEvent::HeadingJump { origin: orig, dest }, cx);
            }
            self.smooth_scroll.request_reveal_frame(window);
            return;
        }
        let refine_path = target_path.clone().unwrap_or_else(|| TextPath::top(block_ix));
        if unfolded || (target_path.is_some() && self.painted.get(&refine_path).is_none()) {
            self.smooth_scroll.cancel();
            self.settle_at_heading(refine_path, 4);
            if self.list.bounds_for_item(item_ix).is_none() {
                self.list.scroll_to(gpui::ListOffset {
                    item_ix,
                    offset_in_item: px(0.0),
                });
            }
            cx.notify();
            self.smooth_scroll.request_reveal_frame(window);
        } else {
            let inset = self.block_jump_inset();
            let item_inset = if item_ix == 0 { self.note_top_inset } else { px(0.0) };
            let delta = if let Some(tp) = target_path.as_ref()
                && let Some((pb, _)) = self.painted.get(tp)
            {
                let delta = f32::from(pb.top() - view.top() - inset);
                self.clear_pending_reveal();
                delta
            } else if let Some(b) = self.list.bounds_for_item(item_ix) {
                self.clear_pending_reveal();
                f32::from(b.top() + item_inset - view.top() - inset)
            } else {
                let (est_offset, est_content, _) = crate::scrollbar::estimated_metrics(&self.list);
                let n = if self.is_index_view() {
                    self.index_view
                        .as_ref()
                        .map_or(1, |iv| iv.slots.len())
                        .max(1)
                } else {
                    self.doc.blocks.len().max(1)
                } as f32;
                let est_y = f32::from(est_content) * (item_ix as f32 / n);
                self.settle_at_heading(refine_path, 3);
                est_y - f32::from(est_offset + inset)
            };
            if delta.abs() > 1.0 {
                self.smooth_scroll.clone().scroll_by(delta, window, cx);
            }
        }
        if let Some(orig) = origin {
            let dest = crate::history::NavAnchor {
                block: item_ix,
                in_source: false,
                offset_y: 0.0,
                caret_path: Some(self.caret.path.clone()),
                caret_at: self.caret.at,
                target_id: Some(anchor.to_string()),
            };
            self.emit_event(crate::editor::EditorEvent::HeadingJump { origin: orig, dest }, cx);
        }
    }

    pub(crate) fn has_pending_reveal(&self) -> bool {
        self.drag_state().pending_reveal.is_some()
    }

    pub(crate) fn clear_pending_reveal(&mut self) {
        self.drag_state_mut().pending_reveal = None;
    }

    pub(crate) fn set_pending_reveal(&mut self, req: RevealRequest) {
        self.reveal = 0;
        self.drag_state_mut().pending_reveal = Some(req);
    }

    pub(crate) fn cancel_pending_reveal_for_find(&mut self) {
        if matches!(
            self.drag_state().pending_reveal.as_ref(),
            Some(RevealRequest { asker: RevealAsker::Find { .. }, .. })
        ) {
            self.clear_pending_reveal();
        }
    }

    fn has_ai_mark(&self, id: &str) -> bool {
        self.ai_marks
            .spans
            .values()
            .any(|spans| spans.iter().any(|s| s.id == id))
            || self
                .ai_marks
                .raw
                .values()
                .any(|slots| slots.values().any(|spans| spans.iter().any(|s| s.id == id)))
    }

    pub(crate) fn prune_stale_ai_mark_reveal(&mut self) {
        let stale = matches!(
            self.drag_state().pending_reveal.as_ref(),
            Some(RevealRequest { asker: RevealAsker::AiMark { id }, .. }) if !self.has_ai_mark(id)
        );
        if stale {
            self.clear_pending_reveal();
        }
    }

    /// Keeps `path` at the top of the view for at most `tries` frames, until it is painted.
    pub(crate) fn settle_at_heading(&mut self, path: TextPath, tries: u8) {
        self.set_pending_reveal(RevealRequest {
            asker: RevealAsker::HeadingLink,
            doc_rev: self.doc_rev(),
            target: RevealTarget::TextRange {
                block_fallback: path.steps.is_empty() && path.cell.is_none(),
                path,
                spans: Vec::new(),
                index_slot: None,
                align_top: true,
            },
            tries: 0,
            max_tries: tries,
        });
    }

    pub(crate) fn is_settling_at_heading(&self) -> bool {
        self.drag_state().pending_reveal.as_ref().is_some_and(|req| req.asker == RevealAsker::HeadingLink)
    }

    pub(crate) fn queue_pending_anchor(&mut self, anchor: String) {
        self.set_pending_reveal(RevealRequest {
            asker: RevealAsker::HeadingLink,
            doc_rev: self.doc_rev(),
            target: RevealTarget::PendingAnchor(anchor),
            tries: 0,
            max_tries: crate::find::MAX_REVEAL_TRIES,
        });
    }

    /// A move of the caret since the last frame asks to bring it into view.
    pub(crate) fn queue_caret_reveal(&mut self) {
        if self.reveal > 0 {
            let smooth_near = self.reveal >= 2;
            self.reveal = 0;
            if !self.dragging && self.zoom_pin.is_none() && !self.has_pending_pin() {
                self.set_pending_reveal(RevealRequest {
                    asker: RevealAsker::Caret,
                    doc_rev: self.doc_rev(),
                    target: RevealTarget::Caret { smooth_near },
                    tries: 0,
                    max_tries: 6,
                });
            }
        }
    }

    pub(crate) fn reveal_ai_mark_by_id(
        &mut self,
        id: String,
        path: TextPath,
        range: Range<usize>,
        selectable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selectable {
            self.reveal_path_for_navigation(&path);
            self.move_to(marklore_core::edit::Caret { path: path.clone(), at: range.start }, false, cx);
            self.reveal = 0;
        }
        self.queue_reveal(
            RevealRequest {
                asker: RevealAsker::AiMark { id },
                doc_rev: self.doc_rev(),
                target: RevealTarget::TextRange {
                    path,
                    spans: vec![crate::find::HitSpan::Flat(range)],
                    index_slot: None,
                    block_fallback: false,
                    align_top: false,
                },
                tries: 0,
                max_tries: crate::find::MAX_REVEAL_TRIES,
            },
            window,
            Some(cx),
        );
        cx.notify();
    }

    fn is_reveal_request_live(&self, req: &RevealRequest) -> bool {
        // A heading by its name is looked up when the list is laid out, whatever the revision is by then.
        let by_name = matches!(req.target, RevealTarget::PendingAnchor(_));
        if !by_name && (self.modes.is_source() || req.doc_rev != self.doc_rev()) {
            return false;
        }
        let target_ok = match &req.target {
            RevealTarget::Caret { .. } => self.caret.path.block < self.doc.blocks.len(),
            RevealTarget::TextRange { path, .. } => path.block < self.doc.blocks.len(),
            RevealTarget::FootnoteDef { num, .. } => {
                self.modes.is_read()
                    && self.footnotes.entry_by_num(*num).is_some()
                    && self.footnote_host_list_item().is_some()
            }
            RevealTarget::PendingAnchor(_) => true,
        };
        if !target_ok {
            return false;
        }
        match &req.asker {
            RevealAsker::Caret => {
                !self.dragging && self.zoom_pin.is_none() && !self.has_pending_pin()
            }
            RevealAsker::Find { scan_gen, match_index } => self.find.as_ref().is_some_and(|f| {
                f.source.is_none()
                    && !f.invalid_regex
                    && f.scan_gen == *scan_gen
                    && f.current == Some(*match_index)
                    && f.matches.get(*match_index).is_some()
            }),
            RevealAsker::AiMark { id } => self.has_ai_mark(id),
            RevealAsker::FootnoteLink { num } => {
                self.modes.is_read()
                    && self.footnotes.entry_by_num(*num).is_some()
                    && self.footnote_host_list_item().is_some()
            }
            RevealAsker::HeadingLink => true,
        }
    }

    /// The highest a match or mark may stand in the view, and where one is brought.
    pub(crate) fn match_reveal_y(&self, window: &Window) -> (Pixels, Pixels) {
        let view = self.list.viewport_bounds();
        let cover = if self.modes.is_read() { px(0.0) } else { px(self.toolbar_note_top(window)) };
        let clearance = (cover + px(crate::shell_style::space::S4)).max(px(56.0));
        let min_y = (view.top() + clearance).min(view.bottom());
        (min_y, (view.top() + cover + (view.size.height - cover) * 0.33).max(min_y))
    }

    fn scroll_toward_unpainted_target(
        &mut self,
        path: &TextPath,
        index_slot: Option<usize>,
        tries: u8,
        only_if_missing: bool,
        window: &Window,
    ) {
        let mut jumped_to_table_row = false;
        if self.drawn_layout_valid()
            && let Some(cell) = self.cell_path_cached(path)
            && let Some((r, _)) = cell.cell
            && self.list.viewport_bounds().size.height > px(0.0)
            && let Some(rb) = self.table_hits.row_bounds(&TextPath { cell: None, ..cell }, r)
        {
            self.list.scroll_by(rb.top() - self.match_reveal_y(window).1);
            self.forget_paint();
            jumped_to_table_row = true;
        }
        if jumped_to_table_row {
            return;
        }
        let item_ix = self.find_match_list_item(path.block, index_slot).unwrap_or(path.block);
        if only_if_missing && self.list.bounds_for_item(item_ix).is_some() {
            return;
        }
        let target_ix = if tries == 0 {
            item_ix.saturating_sub(2)
        } else if tries == 1 {
            item_ix
        } else {
            item_ix.saturating_sub(1)
        };
        self.list.scroll_to(gpui::ListOffset {
            item_ix: target_ix,
            offset_in_item: px(0.0),
        });
        self.forget_paint();
    }

    pub(crate) fn queue_reveal(
        &mut self,
        req: RevealRequest,
        window: &mut Window,
        cx: Option<&mut Context<Self>>,
    ) {
        if !self.is_reveal_request_live(&req) {
            self.clear_pending_reveal();
            return;
        }
        self.reveal = 0;
        let unfolded = match &req.target {
            RevealTarget::TextRange { path, index_slot, .. } => {
                self.reveal_path_for_navigation(path)
                    | index_slot.is_some_and(|slot| self.unfold_index_entry_for_find(path.block, slot))
            }
            _ => false,
        };
        if unfolded {
            self.forget_paint();
        }
        if !matches!(req.asker, RevealAsker::Caret) || !self.smooth_scroll.following_caret() {
            self.smooth_scroll.cancel();
        }
        if !unfolded && self.drawn_layout_valid() && self.try_reveal_drawn(&req, window, cx) {
            self.clear_pending_reveal();
            return;
        }
        match &req.target {
            RevealTarget::TextRange { path, index_slot, .. } => {
                let (path, index_slot) = (path.clone(), *index_slot);
                self.scroll_toward_unpainted_target(&path, index_slot, 0, true, window);
            }
            RevealTarget::FootnoteDef { .. } => {
                if let Some(host_item) = self.footnote_host_list_item()
                    && self.list.bounds_for_item(host_item).is_none()
                {
                    self.stop_scrolling();
                    self.list.scroll_to_reveal_item(host_item);
                    self.forget_paint();
                }
            }
            RevealTarget::Caret { .. } | RevealTarget::PendingAnchor(_) => {}
        }
        self.set_pending_reveal(req);
        self.smooth_scroll.request_reveal_frame(window);
    }

    /// Where what `req` asks for stands in the drawn view; `None` when it is not drawn.
    pub(crate) fn drawn_rects(&self, req: &RevealRequest) -> Option<Vec<Bounds<Pixels>>> {
        if !self.drawn_layout_valid() {
            return None;
        }
        match &req.target {
            RevealTarget::TextRange { path, spans, index_slot, block_fallback, .. } => {
                if *block_fallback {
                    let item_ix = self.find_match_list_item(path.block, *index_slot)?;
                    let b = self.list.bounds_for_item(item_ix)?;
                    let inset = if item_ix == 0 { self.note_top_inset } else { px(0.0) };
                    return Some(vec![Bounds::from_corners(gpui::point(b.left(), b.top() + inset), b.bottom_right())]);
                }
                let shown = self.drawn_text(path)?;
                let rects: Vec<Bounds<Pixels>> = if spans.is_empty() {
                    vec![shown.bounds]
                } else {
                    spans.iter().flat_map(|span| shown.rects(span)).collect()
                };
                (!rects.is_empty()).then_some(rects)
            }
            RevealTarget::FootnoteDef { num, .. } => {
                self.footnote_bounds.borrow().get(num).copied().map(|b| vec![b])
            }
            RevealTarget::Caret { .. } | RevealTarget::PendingAnchor(_) => None,
        }
    }

    fn try_reveal_drawn(
        &mut self,
        req: &RevealRequest,
        window: &mut Window,
        cx: Option<&mut Context<Self>>,
    ) -> bool {
        let Some(rects) = self.drawn_rects(req) else {
            return false;
        };
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            return false;
        }
        let align_top = match &req.target {
            RevealTarget::TextRange { align_top, .. } | RevealTarget::FootnoteDef { align_top, .. } => *align_top,
            _ => false,
        };
        if align_top {
            let mut moved = false;
            if let RevealTarget::TextRange { path, block_fallback: false, .. } = &req.target
                && crate::rawdraw::hscroll::reveal_match_rects(self, path, &rects)
            {
                moved = true;
            }
            let inset = match &req.target {
                RevealTarget::FootnoteDef { .. } => px(32.0),
                _ => self.block_jump_inset(),
            };
            let delta = f32::from(rects[0].top() - view.top() - inset);
            if delta.abs() > 1.0 {
                if let Some(cx) = cx {
                    self.smooth_scroll.clone().scroll_by(delta, window, cx);
                } else {
                    self.list.scroll_by(px(delta));
                    moved = true;
                }
            }
            if moved {
                self.forget_paint();
                self.smooth_scroll.request_reveal_frame(window);
            }
            return true;
        }
        let (min_y, target_y) = self.match_reveal_y(window);
        let max_y = (view.bottom() - px(40.0)).max(min_y);
        let first = rects[0];
        let all = rects.iter().copied().reduce(|acc, at| acc.union(&at)).unwrap_or(first);
        let (top, bottom, want_top) = if all.size.height <= max_y - min_y {
            let want = target_y.min(max_y - all.size.height).max(min_y);
            (all.top(), all.bottom(), want)
        } else {
            (first.top(), first.bottom(), target_y)
        };
        let mut moved = false;
        if top < min_y || bottom > max_y {
            self.list.scroll_by(top - want_top);
            moved = true;
        }
        if let RevealTarget::TextRange { path, block_fallback: false, .. } = &req.target
            && crate::rawdraw::hscroll::reveal_match_rects(self, path, &rects)
        {
            moved = true;
        }
        if moved {
            self.forget_paint();
            self.smooth_scroll.request_reveal_frame(window);
        }
        true
    }

    /// Completes a queued reveal request after the list paints the current
    /// revision and layout.
    pub(crate) fn step_pending_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue_caret_reveal();
        let Some(mut req) = self.drag_state_mut().pending_reveal.take() else {
            return;
        };
        if !self.is_reveal_request_live(&req) {
            return;
        }
        let view = self.list.viewport_bounds();
        match &req.target {
            RevealTarget::PendingAnchor(anchor) => {
                let anchor = anchor.clone();
                if view.size.height <= px(0.0) {
                    self.drag_state_mut().pending_reveal = Some(req);
                    return;
                }
                self.scroll_to_heading_internal(&anchor, false, window, cx);
            }
            RevealTarget::Caret { smooth_near } => {
                let smooth_near = *smooth_near;
                if self.drawn_layout_valid()
                    && let Some((bounds, layout)) = self.painted.get(&self.caret.path).cloned()
                {
                    let c = layout.caret_rect(self.caret.at, self.upstream);
                    let mut moved = false;
                    if view.size.height > px(0.0) {
                        let margin = px(f32::from(self.style.size) * 0.75);
                        let shift = crate::smooth_scroll::bring_into_view_shift(
                            bounds.origin.y + c.origin.y,
                            bounds.origin.y + c.origin.y + c.size.height,
                            (view.top() + self.toolbar_cover()).min(view.bottom()),
                            view.bottom(),
                            margin,
                        );
                        if shift != px(0.0) {
                            crate::trace::count_scroll_adjust();
                            let jump = f32::from(shift);
                            if cx.reduce_motion() {
                                self.list.scroll_by(shift);
                                moved = true;
                            } else if jump.abs() > f32::from(view.size.height) * 0.75 {
                                self.smooth_scroll.clone().scroll_by_reveal(jump, window, cx);
                            } else {
                                self.smooth_scroll.clone().scroll_by_caret(jump, window, cx);
                            }
                        }
                    }
                    let selected = self.selected_in(&self.caret.path);
                    if crate::rawdraw::hscroll::reveal_caret(
                        self,
                        &self.caret.path,
                        bounds.origin.x,
                        &c,
                        selected.as_ref(),
                        &layout,
                    ) {
                        moved = true;
                    }
                    if moved {
                        self.forget_paint();
                        self.smooth_scroll.request_reveal_frame(window);
                    }
                    return;
                }
                if self.doc.flat(&self.caret.path).is_none()
                    && let Some(b) = self
                        .block_to_list_item(self.caret.path.block)
                        .and_then(|ix| self.list.bounds_for_item(ix))
                    && view.size.height > px(0.0)
                    && b.bottom() > (view.top() + self.toolbar_cover()).min(view.bottom())
                    && b.top() < view.bottom()
                {
                    return;
                }
                if req.tries == 0
                    && smooth_near
                    && !cx.reduce_motion()
                    && let Some(shift) = self.near_reveal_shift()
                {
                    self.smooth_scroll.clone().scroll_by_caret(f32::from(shift), window, cx);
                    return;
                }
                if req.tries < req.max_tries {
                    let path = self.caret.path.clone();
                    if self.drawn_layout_valid()
                        && let Some(cell) = self.cell_path_cached(&path)
                        && let Some((r, _)) = cell.cell
                        && view.size.height > px(0.0)
                        && let Some(rb) = self.table_hits.row_bounds(&TextPath { cell: None, ..cell }, r)
                    {
                        self.list.scroll_by(rb.top() - self.match_reveal_y(window).1);
                    } else {
                        self.scroll_block_to_reveal(path.block);
                    }
                    self.forget_paint();
                    req.tries += 1;
                    self.drag_state_mut().pending_reveal = Some(req);
                    crate::trace::count_reveal_anim();
                    self.smooth_scroll.request_reveal_frame(window);
                }
            }
            RevealTarget::TextRange { path, index_slot, block_fallback, .. } => {
                let (path, index_slot, block_fallback) = (path.clone(), *index_slot, *block_fallback);
                if req.asker == RevealAsker::HeadingLink && self.smooth_scroll.is_animating() {
                    self.drag_state_mut().pending_reveal = Some(req);
                    return;
                }
                if self.try_reveal_drawn(&req, window, Some(cx)) {
                    return;
                }
                if req.asker == RevealAsker::HeadingLink
                    && (block_fallback || self.doc.flat(&path).is_none() || req.tries + 1 >= req.max_tries)
                    && view.size.height > px(0.0)
                    && let Some(item_ix) = self.block_to_list_item(path.block)
                    && let Some(b) = self.list.bounds_for_item(item_ix)
                {
                    let item_inset = if item_ix == 0 && path.steps.is_empty() {
                        self.note_top_inset
                    } else {
                        px(0.0)
                    };
                    let delta = f32::from(b.top() + item_inset - view.top() - self.block_jump_inset());
                    if delta.abs() > 4.0 {
                        self.smooth_scroll.clone().scroll_by(delta, window, cx);
                    }
                    return;
                }
                if req.tries < req.max_tries {
                    self.scroll_toward_unpainted_target(&path, index_slot, req.tries, false, window);
                    req.tries += 1;
                    self.drag_state_mut().pending_reveal = Some(req);
                    self.smooth_scroll.request_reveal_frame(window);
                }
            }
            RevealTarget::FootnoteDef { .. } => {
                if self.try_reveal_drawn(&req, window, Some(cx)) {
                    return;
                }
                let Some(host_item) = self.footnote_host_list_item() else {
                    return;
                };
                if req.tries > 0
                    && self.drawn_layout_valid()
                    && self.list.bounds_for_item(host_item).is_some()
                {
                    return;
                }
                if req.tries < req.max_tries {
                    self.stop_scrolling();
                    self.list.scroll_to_reveal_item(host_item);
                    self.forget_paint();
                    req.tries += 1;
                    self.drag_state_mut().pending_reveal = Some(req);
                    self.smooth_scroll.request_reveal_frame(window);
                }
            }
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn tooltip_debug_state(&self) -> String {
        if !self.link_hover.visible {
            return "hidden".to_string();
        }
        let target = self
            .link_hover
            .tip
            .as_ref()
            .map(|t| t.target.as_str())
            .unwrap_or("");
        let title = self
            .link_hover
            .tip
            .as_ref()
            .and_then(|t| t.title.as_deref())
            .unwrap_or("");
        let origin = self
            .link_hover
            .last_origin
            .get()
            .map(|p| format!("{:.0},{:.0}", f32::from(p.x), f32::from(p.y)))
            .unwrap_or_else(|| "none".into());
        format!("visible origin={origin} title={title:?} target={target:?}")
    }
}

/// External link confirmation spec matching Electron's `desktop/links.mjs`:
/// message `"在系统浏览器打开外部链接？"`, detail `url`, buttons `["取消", "打开"]`,
/// defaultId `0` (`取消`), cancelId `0` (`取消`).
pub fn external_link_dialog_spec(url: &str) -> (&'static str, String, [&'static str; 2], usize, usize) {
    (t("在系统浏览器打开外部链接？"), url.to_string(), [t("取消"), t("打开")], 0, 0)
}

pub fn external_link_dialog(
    url: String,
    editor: gpui::WeakEntity<Editor>,
) -> crate::dialog::ModalDialog {
    let (title, message, labels, default_ix, cancel_ix) = external_link_dialog_spec(&url);
    let cancel_ed = editor.clone();
    let open_ed = editor;
    let open_url = url;
    crate::dialog::ModalDialog {
        title: title.into(),
        message: message.into(),
        buttons: vec![
            crate::dialog::DialogButton {
                id: "dialog-cancel".into(),
                label: labels[0].into(),
                tone: crate::dialog::ButtonTone::Secondary,
                on_press: Rc::new(move |window, cx| {
                    if let Some(ed) = cancel_ed.upgrade() {
                        ed.update(cx, |e, cx| e.close_dialog(window, cx));
                    }
                }),
            },
            crate::dialog::DialogButton {
                id: "dialog-open".into(),
                label: labels[1].into(),
                tone: crate::dialog::ButtonTone::Primary,
                on_press: Rc::new(move |window, cx| {
                    if let Some(ed) = open_ed.upgrade() {
                        ed.update(cx, |e, cx| e.close_dialog(window, cx));
                    }
                    open_web_url(&open_url, cx);
                }),
            },
        ],
        default_ix,
        cancel_ix,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of `marklore-core`'s table of notes, clicked.
    #[test]
    fn note_names() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/note-names.tsv");
        let dir = std::env::temp_dir().join(format!("marklore-link-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            std::fs::write(dir.join(row[0]), "x\n").unwrap();
            let opened = resolve_link(&dir.join("main.md"), row[0]);
            assert_eq!(matches!(opened, ResolvedLink::Note { .. }), row[1] == "yes", "{}: {opened:?}", row[0]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `marklore-core`'s table of note bytes, as the title of a linked note is read.
    #[test]
    fn note_bytes() {
        let dir = std::env::temp_dir().join(format!("marklore-title-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let samples = include!("../../marklore-core/tests/fixtures/rules/note-bytes.rs");
        for (name, bytes, expected) in samples {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            let title = expected.map(|(_, _, text)| {
                if text.starts_with("# Plan") { "Plan" } else { name.trim_end_matches(".md") }
            });
            assert_eq!(read_note_title(&path).as_deref(), title, "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `marklore-core`'s table of link targets, as a click opens them.
    #[test]
    fn link_targets() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/link-targets.tsv");
        let note = Path::new("/lib/notes/main.md");
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            let (href, anchor) = (row[0], (!row[1].is_empty()).then(|| row[1].to_string()));
            let file = if cfg!(windows) { row.get(3) } else { None }.unwrap_or(&row[2]);
            let lexical = (*file != "none").then(|| (PathBuf::from(file), anchor.clone()));
            assert_eq!(resolve_note_target_lexical(note, href), lexical, "{href}");
            let opened = match resolve_link(note, href) {
                ResolvedLink::Heading { anchor } => Some((note.to_path_buf(), Some(anchor))),
                ResolvedLink::MissingNote { path, anchor, .. } => Some((path, anchor)),
                ResolvedLink::Web(_) | ResolvedLink::Unsupported(_) => None,
                other => panic!("{href}: {other:?}"),
            };
            assert_eq!(opened, lexical, "{href}");
        }
    }

    /// A click opens the note the index and the rewriter mean: only spaces and
    /// control characters of ASCII around a target are none of its name.
    #[test]
    fn a_click_keeps_an_ideographic_space_at_the_start_of_a_name() {
        let dir = std::env::temp_dir().join(format!("marklore-wide-space-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.md", "　a.md"] {
            std::fs::write(dir.join(name), "x\n").unwrap();
        }
        for (href, name) in [("a.md", "a.md"), ("　a.md", "　a.md"), (" <　a.md>\t", "　a.md")] {
            let note = ResolvedLink::Note { path: dir.join(name), display: name.into(), anchor: None };
            assert_eq!(resolve_link(&dir.join("main.md"), href), note, "{href:?}");
        }
        assert_eq!(resolve_link(&dir.join("main.md"), " <https://a.org> "), ResolvedLink::Web("https://a.org".into()));
        // Nor does it lose a blank that angle brackets keep, once it is read.
        let blank = resolve_target(&dir.join("main.md"), LinkTarget::written("< a.pdf>"));
        assert_eq!(blank, ResolvedLink::MissingLocalFile { path: dir.join(" a.pdf"), display: " a.pdf".into() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link without a path leads to the note it stands in, once that has a
    /// file; a note without one has no folder for a relative link.
    #[test]
    fn a_link_without_a_path_opens_its_own_note() {
        let dir = std::env::temp_dir().join(format!("marklore-own-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("main.md");
        std::fs::write(&note, "# Main\n").unwrap();
        for href in ["", "#", "?v=1"] {
            let own = ResolvedLink::Note { path: note.clone(), display: "main.md".into(), anchor: None };
            assert_eq!(resolve_link(&note, href), own, "{href}");
            assert_eq!(resolve_link(Path::new(""), href), ResolvedLink::Unsupported(href.into()), "{href}");
        }
        assert_eq!(
            resolve_link(Path::new(""), "a.md#x"),
            ResolvedLink::MissingNote { path: "a.md".into(), display: "a.md#x".into(), anchor: Some("x".into()) }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_web_heading_and_unsupported_links() {
        let base = Path::new("/tmp/notes/main.md");
        assert_eq!(
            resolve_link(base, "https://example.com/docs"),
            ResolvedLink::Web("https://example.com/docs".into())
        );
        assert_eq!(
            resolve_link(base, "HTTP://example.com"),
            ResolvedLink::Web("HTTP://example.com".into())
        );
        assert_eq!(
            resolve_link(base, "#my-heading"),
            ResolvedLink::Heading {
                anchor: "my-heading".into()
            }
        );
        assert_eq!(
            resolve_link(base, "#%E4%B8%AD%E6%96%87%20%E6%A0%87%E9%A2%98"),
            ResolvedLink::Heading {
                anchor: "中文 标题".into()
            }
        );
        assert!(matches!(
            resolve_link(base, "mailto:user@example.com"),
            ResolvedLink::Unsupported(_)
        ));
        assert!(matches!(
            resolve_link(base, "javascript:alert(1)"),
            ResolvedLink::Unsupported(_)
        ));
        assert!(matches!(
            resolve_link(base, "\\\\server\\share\\note.md"),
            ResolvedLink::Unsupported(_)
        ));
    }

    #[test]
    fn resolves_relative_encoded_and_missing_notes() {
        let dir = std::env::temp_dir().join(format!("marklore-links-test-{}", std::process::id()));
        let sub = dir.join("sub dir");
        std::fs::create_dir_all(&sub).unwrap();
        let main_note = dir.join("main.md");
        let target_note = sub.join("other note.md");
        std::fs::write(&main_note, "# Main\n").unwrap();
        std::fs::write(&target_note, "# Other\n").unwrap();

        match resolve_link(&main_note, "sub%20dir/other%20note.md#deep%20sec") {
            ResolvedLink::Note {
                path,
                display,
                anchor,
            } => {
                assert_eq!(path, target_note);
                assert_eq!(display, "sub dir/other note.md#deep sec");
                assert_eq!(anchor.as_deref(), Some("deep sec"));
            }
            other => panic!("expected Note, got {other:?}"),
        }

        match resolve_link(&target_note, "../main.md") {
            ResolvedLink::Note { path, anchor, .. } => {
                assert_eq!(path, main_note);
                assert_eq!(anchor, None);
            }
            other => panic!("expected parent Note, got {other:?}"),
        }

        match resolve_link(&main_note, "missing%20note.md#sec") {
            ResolvedLink::MissingNote {
                path,
                display,
                anchor,
            } => {
                assert_eq!(path, dir.join("missing note.md"));
                assert_eq!(display, "missing note.md#sec");
                assert_eq!(anchor.as_deref(), Some("sec"));
            }
            other => panic!("expected MissingNote, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heading_slugs_match_electron_deduplication_and_anchors() {
        let src = "# A\n\n## A-1\n\n### A\n\n<a id=\"custom-id\"></a>\n\n## 中文 标题!\n";
        let doc = Document::open(src);
        assert_eq!(find_heading_block(&doc, "a"), Some((0, "A".into())));
        assert_eq!(find_heading_block(&doc, "a-1"), Some((1, "A-1".into())));
        assert_eq!(find_heading_block(&doc, "a-2"), Some((2, "A".into())));
        assert_eq!(find_heading_block(&doc, "custom-id"), Some((3, "#custom-id".into())));
        assert_eq!(find_heading_block(&doc, "中文-标题"), Some((4, "中文 标题!".into())));
        assert_eq!(find_heading_block(&doc, "absent"), None);
    }

    /// Following `note.md#slug` lands on the heading the outline, link picker
    /// and export gave that slug (`marklore_core::slug::SLUG_CASES`).
    #[test]
    fn links_resolve_the_shared_heading_slugs() {
        use marklore_core::slug::SLUG_CASES;
        let src: String = SLUG_CASES.iter().map(|(h, _)| format!("## {h}\n\n")).collect();
        let doc = Document::open(&src);
        let heads: Vec<usize> = (0..doc.blocks.len())
            .filter(|&ix| matches!(doc.blocks[ix].block, Block::Heading { .. }))
            .collect();
        for (k, (_, slug)) in SLUG_CASES.iter().enumerate() {
            let (p, _) = find_anchor_path(&doc, slug).unwrap_or_else(|| panic!("{slug}"));
            assert_eq!(p.block, heads[k], "{slug}");
        }
    }

    /// Electron's link picker named a heading by the slug of its Markdown
    /// line: those links still land, on the heading the picker meant.
    #[test]
    fn links_from_the_markdown_line_of_a_heading_resolve() {
        let src = "## A**Σ**\n\n## Tom &amp; Jerry\n\n## snake __bold__\n\n## See [Foo](bar.md)\n\n## Claim[^1]\n\n[^1]: x\n";
        let doc = Document::open(src);
        for (anchor, block) in
            [("aσ", 0), ("tom-amp-jerry", 1), ("snake-__bold__", 2), ("see-foobarmd", 3), ("claim1", 4)]
        {
            let (p, _) = find_anchor_path(&doc, anchor).unwrap_or_else(|| panic!("{anchor}"));
            assert_eq!(TextPath::top(block), p, "{anchor}");
        }
        // The picker numbered repeats over the lines it read as headings: not
        // those in list items or quotes, but those in folds.
        let src = "## [A](x.md)\n\n- ## [A](x.md)\n\n## [A](x.md)\n\n<details>\n<summary>S</summary>\n\n## [A](x.md)\n\n</details>\n\n\
                   - item\n\n  ## [A](x.md)\n\n> ## [A](x.md)\n\n## [A](x.md)\n";
        let doc = Document::open(src);
        let at = |block, steps| TextPath { block, steps, cell: None };
        for (anchor, want) in [
            ("axmd", at(0, vec![])),
            ("axmd-1", at(2, vec![])),
            ("axmd-2", at(3, vec![Step::Details(1)])),
            ("axmd-3", at(4, vec![Step::List(0, 1)])),
            ("axmd-4", at(6, vec![])),
            // The rendered form still comes first.
            ("a-1", at(1, vec![Step::List(0, 0)])),
        ] {
            let (p, _) = find_anchor_path(&doc, anchor).unwrap_or_else(|| panic!("{anchor}"));
            assert_eq!(want, p, "{anchor}");
        }
        assert!(find_anchor_path(&doc, "axmd-5").is_none());
        // Rendered slug precedence over raw-line compatibility: `[A](x-1)` has raw slug `ax-1`,
        // while the second `## AX` has rendered slug `ax-1`.
        let prec = Document::open("## [A](x-1)\n\n## AX\n\n## AX\n");
        let (p, label) = find_anchor_path(&prec, "ax-1").unwrap();
        assert_eq!(p, TextPath::top(2));
        assert_eq!(label, "AX");
    }

    #[test]
    fn conflicting_compatibility_heading_forms_are_ambiguous() {
        // Legacy Rust slugger gives `## ΟΔΟΣ` -> `οδοσ`, while raw-line slugger gives `## ΟΔΟ**Σ**` -> `οδοσ`.
        let doc = Document::open("## ΟΔΟΣ\n\n## ΟΔΟ**Σ**\n");
        assert_eq!(find_anchor_path(&doc, "οδοσ"), None);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn standalone_link_check_handles_incomplete_angle_destination() {
        use marklore_core::backlinks::LinkStatus;

        gpui::TestAppContext::single().update(|cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::new(),
                "[jump](#missing)\n\n[x](<)\n",
                cx,
            );
            ed.update(cx, |e, cx| {
                e.sync_backlinks_if_needed(cx);
                assert_eq!(
                    e.backlinks.broken_links.get("#missing"),
                    Some(&LinkStatus::MissingAnchor),
                );
            });
        });
    }

    #[test]
    fn indexed_list_heading_uses_its_source_line() {
        let doc = Document::open("- item\n\n    ## Other\n\n  ## [Target](x.md)\n");
        let (text, ranges) = doc.save_with_ranges();
        // The opening parse's heading spans are reused without reparsing the list.
        assert!(matches!(
            doc.block_heading_spans(0, &text[ranges[0].clone()]),
            std::borrow::Cow::Borrowed(_)
        ));
        let (path, label) = find_anchor_path(&doc, "targetxmd").unwrap();
        assert_eq!(path, TextPath { block: 0, steps: vec![Step::List(0, 2)], cell: None });
        assert_eq!(label, "Target");

        // After editing the list in place, the fallback still locates the heading accurately.
        let mut edited = doc.clone();
        let item_path = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
        let mut flat = edited.flat(&item_path).unwrap();
        flat.insert(flat.text.len(), " edited");
        edited.set_flat(&item_path, &flat);
        assert!(edited.slot_heading_spans(0).is_none());
        let (path, label) = find_anchor_path(&edited, "targetxmd").unwrap();
        assert_eq!(path, TextPath { block: 0, steps: vec![Step::List(0, 2)], cell: None });
        assert_eq!(label, "Target");

        // An empty indexed list heading must not snap to `First`.
        let empty = Document::open("- ## First\n\n  ##\n");
        let got = raw_line_heading(&empty, &RawHeadings::new(&empty), "section");
        assert_ne!(
            got.as_ref().map(|(p, _)| p),
            Some(&TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }),
            "empty list heading snapped to First"
        );
        assert_eq!(
            got,
            Some((TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None }, String::new())),
        );

        // An unrendered heading inside raw HTML in a list must not snap to `First`.
        let ghost = Document::open("- ## First\n\n  <div>\n  ## Ghost\n  </div>\n");
        assert_eq!(raw_line_heading(&ghost, &RawHeadings::new(&ghost), "ghost"), None);
    }

    /// One lookup shared by many anchors answers as a lookup of its own for each,
    /// and reads the note, and an edited list in it, once.
    #[test]
    fn a_shared_anchor_lookup_reads_the_note_once() {
        let src = "\u{feff}# Note\n\n## See [Foo](bar.md)\n\nBody <a id=\"spot\"></a> ^mark\n\n\
                   - item\n\n  ## [Target](x.md)\n\n  ## [Other](y.md)\n\n## A**Σ**\n";
        let mut doc = Document::open(src);
        let item = TextPath { block: 3, steps: vec![Step::List(0, 0)], cell: None };
        let mut flat = doc.flat(&item).unwrap();
        flat.insert(flat.text.len(), " edited");
        doc.set_flat(&item, &flat);
        let reads = |from: (usize, usize)| {
            let now = HEADING_READS.get();
            (now.0 - from.0, now.1 - from.1)
        };

        let shared = AnchorLookup::new(&doc);
        let before = HEADING_READS.get();
        for exact in ["note", "NOTE", "spot", "^mark"] {
            assert!(shared.path(exact).is_some(), "{exact}");
        }
        assert_eq!(reads(before), (0, 0), "an exact match needs no whole-note read");
        let list = |child| TextPath { block: 3, steps: vec![Step::List(0, child)], cell: None };
        let older = [
            ("see-foobarmd", Some(TextPath::top(1))),
            ("targetxmd", Some(list(1))),
            ("otherymd", Some(list(2))),
            ("aσ", Some(TextPath::top(4))),
            ("gone", None),
            ("^gone", None),
        ];
        let got: Vec<_> = older.iter().map(|(anchor, _)| shared.path(anchor)).collect();
        assert_eq!(reads(before), (1, 1));
        for ((anchor, want), got) in older.iter().zip(got) {
            assert_eq!(got, find_anchor_path(&doc, anchor), "{anchor}");
            assert_eq!(got.map(|(path, _)| path), *want, "{anchor}");
        }
    }

    #[test]
    fn explicit_html_anchor_with_quoted_gt_resolves() {
        let doc = Document::open("# Note\n\n<div title=\"a > b\" id=\"spot\">body</div>\n");
        let (path, label) = find_anchor_path(&doc, "spot").expect("anchor after quoted > should resolve");
        assert_eq!(path, TextPath::top(1));
        assert_eq!(label, "#spot");
    }

    #[test]
    fn unquoted_html_anchor_keeps_its_trailing_slash() {
        let doc = Document::open("Body <a id=spot/></a>");
        let target = TextPath::top(0);
        assert_eq!(find_anchor_path(&doc, "spot/"), Some((target.clone(), "#spot/".into())));
        assert!(find_anchor_path(&doc, "spot").is_none());
        assert_eq!(marklore_core::ctxanchor::anchor_at_block(&doc, &target).unwrap().id, "spot/");
    }

    /// Links copied before Marklore's slugs followed Electron's still land.
    #[test]
    fn links_with_the_older_rust_slug_resolve() {
        let src = "## Intro\n\n## 项目\u{feff}概要\n\n## हिंदी\n"; // i18n-ignore: test data
        let doc = Document::open(src);
        for (anchor, block) in [("项目概要", 1), ("项目-概要", 1), ("हिंदी", 2)] { // i18n-ignore: test data
            let (p, _) = find_anchor_path(&doc, anchor).unwrap_or_else(|| panic!("{anchor}"));
            assert_eq!(TextPath::top(block), p, "{anchor}");
        }
    }

    #[test]
    fn anchor_opening_a_list_item_before_a_formula_resolves() {
        let src = "- <a id=\"ref-opt\"></a>**Rule.** text\n- <a id=\"ref-sub\"></a>Def iff\n  $$\n  x\n  $$\n  see [it](#ref-opt).\n";
        let doc = Document::open(src);
        let (p, _) = find_anchor_path(&doc, "ref-opt").unwrap();
        assert_eq!((p.block, p.steps), (0, vec![Step::List(0, 0)]));
        let (p, _) = find_anchor_path(&doc, "ref-sub").unwrap();
        assert_eq!((p.block, p.steps), (0, vec![Step::List(1, 0)]));
    }

    #[test]
    fn nested_anchors_in_details_lists_and_quotes_resolve_with_fold_paths() {
        let src = concat!(
            "<details>\n<summary>Folded</summary>\n\n",
            "<a id=\"^inside\"></a>\n\n",
            "Inside details body.\n\n",
            "- List item text ^inlist\n\n",
            "> Quoted line ^inquote\n",
            "</details>\n",
        );
        let doc = Document::open(src);

        let (inside_path, _) = find_anchor_path(&doc, "^inside").unwrap();
        assert_eq!(inside_path.block, 0);
        assert_eq!(inside_path.steps, vec![Step::Details(1)]);
        assert_eq!(enclosing_details_paths(&inside_path), vec![TextPath::top(0)]);

        let (list_path, _) = find_anchor_path(&doc, "^inlist").unwrap();
        assert_eq!(list_path.block, 0);
        assert_eq!(list_path.steps, vec![Step::Details(3), Step::List(0, 0)]);
        assert_eq!(enclosing_details_paths(&list_path), vec![TextPath::top(0)]);

        let (quote_path, _) = find_anchor_path(&doc, "^inquote").unwrap();
        assert_eq!(quote_path.block, 0);
        assert_eq!(quote_path.steps, vec![Step::Details(4), Step::Quote(0)]);
        assert_eq!(enclosing_details_paths(&quote_path), vec![TextPath::top(0)]);

        // Direct summary does not open its own fold.
        assert!(enclosing_details_paths(&TextPath {
            block: 0,
            steps: vec![Step::Details(0)],
            cell: None,
        })
        .is_empty());
    }

    #[test]
    fn external_link_dialog_matches_electron_texts_and_defaults() {
        let (title, detail, buttons, default_ix, cancel_ix) =
            external_link_dialog_spec("https://example.com/a?b=1");
        assert_eq!(title, "在系统浏览器打开外部链接？");
        assert_eq!(detail, "https://example.com/a?b=1");
        assert_eq!(buttons, ["取消", "打开"]);
        assert_eq!(default_ix, 0);
        assert_eq!(cancel_ix, 0);
    }

    #[test]
    fn resolves_local_attachments_and_blocks_executables() {
        for ext in [
            "exe", "EXE", "com", "bat", "cmd", "ps1", "psm1", "psd1", "vbs", "vbe", "js", "jse",
            "wsf", "wsh", "msi", "msp", "scr", "cpl", "reg", "lnk", "url", "appref-ms",
            "application", "scf", "hta", "dll", "pif",
            "app", "APP", "command", "terminal", "tool", "workflow", "scpt", "scptd",
            "applescript", "osax", "pkg", "mpkg", "dmg", "action", "inetloc", "webloc",
            "sh", "zsh", "bash", "jar",
        ] {
            assert!(is_blocked_executable(Path::new(&format!("a.{ext}"))), "{ext}");
        }
        assert!(!is_blocked_executable(Path::new("doc.pdf")));
        for ext in [
            "pdf", "PDF", "docx", "xlsx", "pptx", "png", "jpg", "svg", "mp3", "mp4", "webm",
            "zip", "json", "html",
        ] {
            assert!(is_allowed_local_file(Path::new(&format!("f.{ext}"))), "{ext}");
        }
        assert!(!is_allowed_local_file(Path::new("file.xyz")));

        let dir = std::env::temp_dir().join(format!("marklore-local-links-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main_note = dir.join("main.md");
        let pdf = dir.join("report.pdf");
        let exe = dir.join("run.exe");
        std::fs::write(&main_note, "# Main\n").unwrap();
        std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
        std::fs::write(&exe, b"MZ").unwrap();

        assert_eq!(
            resolve_link(&main_note, "report.pdf"),
            ResolvedLink::LocalFile {
                path: pdf.clone(),
                display: "report.pdf".into(),
            }
        );
        assert_eq!(
            resolve_link(&main_note, "absent.png"),
            ResolvedLink::MissingLocalFile {
                path: dir.join("absent.png"),
                display: "absent.png".into(),
            }
        );
        assert_eq!(
            resolve_link(&main_note, "run.exe"),
            ResolvedLink::BlockedExecutable {
                path: exe.clone(),
                display: "run.exe".into(),
            }
        );
        let sub = dir.join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        let app_bundle = dir.join("Evil.app");
        std::fs::create_dir_all(&app_bundle).unwrap();
        assert_eq!(
            resolve_link(&main_note, "Evil.app"),
            ResolvedLink::BlockedExecutable {
                path: app_bundle.clone(),
                display: "Evil.app".into(),
            }
        );
        assert!(open_local_file(&app_bundle).is_err());
        assert_eq!(
            resolve_link(&main_note, "Sub/"),
            ResolvedLink::Folder {
                path: sub.clone(),
                display: "Sub/".into(),
            }
        );
        assert_eq!(
            resolve_link(&main_note, "Sub"),
            ResolvedLink::Folder {
                path: sub,
                display: "Sub".into(),
            }
        );
        assert!(matches!(
            resolve_link(&main_note, "other.xyz"),
            ResolvedLink::Unsupported(_)
        ));
        assert!(open_local_file(&exe).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_note_target_lexical_handles_notes_anchors_uris_and_non_notes() {
        let base = Path::new("/lib/sub/hub.md");
        assert_eq!(
            resolve_note_target_lexical(base, "alpha.md"),
            Some((PathBuf::from("/lib/sub/alpha.md"), None))
        );
        assert_eq!(
            resolve_note_target_lexical(base, "../top.md#sec"),
            Some((PathBuf::from("/lib/top.md"), Some("sec".into())))
        );
        assert_eq!(
            resolve_note_target_lexical(base, "#here"),
            Some((base.to_path_buf(), Some("here".into())))
        );
        assert_eq!(resolve_note_target_lexical(Path::new(""), "#here"), None);
        assert_eq!(resolve_note_target_lexical(base, "https://example.com/a.md"), None);
        assert_eq!(resolve_note_target_lexical(base, "mailto:a@example.com"), None);
        assert_eq!(resolve_note_target_lexical(base, "image.png"), None);
        assert_eq!(resolve_note_target_lexical(base, ""), Some((base.to_path_buf(), None)));
        assert_eq!(
            resolve_note_target_lexical(base, "sub/note%201.md#h"),
            Some((PathBuf::from("/lib/sub/sub/note 1.md"), Some("h".into())))
        );
        #[cfg(windows)]
        assert_eq!(
            resolve_note_target_lexical(base, "file:///E:/Other%20Drive/note%201.md#h"),
            Some((PathBuf::from("E:/Other Drive/note 1.md"), Some("h".into())))
        );
    }

    #[test]
    fn unsupported_link_messages_match_electron() {
        assert_eq!(unsupported_link_message(""), "无效链接");
        assert_eq!(unsupported_link_message("#"), "无效链接");
        assert_eq!(
            unsupported_link_message(r"\\server\share\note.md"),
            "暂不支持网络共享路径，请使用本机磁盘文件"
        );
        assert_eq!(
            unsupported_link_message("//server/share/note.md"),
            "暂不支持网络共享路径，请使用本机磁盘文件"
        );
        assert_eq!(unsupported_link_message("mailto:user@example.com"), "不支持此链接协议");
        assert_eq!(unsupported_link_message("javascript:alert(1)"), "不支持此链接协议");
        assert_eq!(
            unsupported_link_message("archive.xyz"),
            "此文件类型暂不直接启动，请在文件夹中打开。"
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_via_command_passes_dash_safe_arg_and_surfaces_failure() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("marklore-open-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("args.txt");
        let open_ok = dir.join("open-ok");
        std::fs::write(
            &open_ok,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&open_ok, std::fs::Permissions::from_mode(0o755)).unwrap();

        open_via_command(&open_ok, Path::new("-report.pdf")).unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "./-report.pdf");

        open_via_command(&open_ok, Path::new("/tmp/-report.pdf")).unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "/tmp/-report.pdf");

        let open_fail = dir.join("open-fail");
        std::fs::write(&open_fail, "#!/bin/sh\necho 'no default app' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&open_fail, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            open_via_command(&open_fail, Path::new("/tmp/report.pdf")).unwrap_err(),
            "no default app"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_mode_web_link_tooltip_opens_when_ctrl_pressed_at_rest() {
        use gpui::{Modifiers, point, size};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        crate::settings::set(crate::settings::Settings {
            link_preview: crate::settings::LinkPreviewMode::Ctrl,
            ..crate::settings::current()
        });
        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-ctrl-web-tip-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("web.md");
        std::fs::write(&path, "# Here\n\nSee [Example](https://example.com).\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(path), Default::default(), style, "test-web-tip", 18, settings, w, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();

        let pos = vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let (bounds, layout) = &ed.read(cx).painted[&TextPath::top(1)];
            bounds.origin + layout.rects(layout.links[0].0.clone())[0].center()
        });
        let ctrl = Modifiers { control: true, ..Default::default() };

        // Resting without Ctrl shows nothing.
        vcx.simulate_mouse_move(pos, None, Modifiers::default());
        vcx.executor().advance_clock(DEFAULT_DELAY * 2);
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let lh = &ed.read(cx).link_hover;
            assert!(!lh.visible);
            assert!(lh.pending.is_none());
        });

        // Ctrl pressed at rest arms the tooltip; another modifier does not restart the wait.
        vcx.simulate_modifiers_change(ctrl);
        vcx.update(|_, cx| assert!(ed.read(cx).link_hover.pending.is_some()));
        vcx.simulate_modifiers_change(Modifiers { control: true, shift: true, ..Default::default() });
        vcx.executor().advance_clock(CTRL_DELAY);
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let lh = &ed.read(cx).link_hover;
            assert!(lh.visible);
            assert_eq!(lh.tip.as_ref().map(|t| t.target.as_str()), Some("https://example.com"));
        });

        // Releasing Ctrl hides it, and pressing Ctrl again at rest opens it again.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.update(|_, cx| assert!(!ed.read(cx).link_hover.visible));
        vcx.simulate_modifiers_change(ctrl);
        vcx.executor().advance_clock(CTRL_DELAY);
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(ed.read(cx).link_hover.visible));

        // A context menu blocks opening on Ctrl.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_ctx_menu(point(px(40.0), px(500.0)), w, cx)));
        vcx.simulate_modifiers_change(ctrl);
        vcx.update(|_, cx| assert!(ed.read(cx).link_hover.pending.is_none()));
        vcx.executor().advance_clock(CTRL_DELAY);
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(!ed.read(cx).link_hover.visible));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_ctx_menu(false, w, cx)));

        // Moving away clears the hovered link so Ctrl opens nothing.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_modifiers_change(ctrl);
        vcx.executor().advance_clock(CTRL_DELAY);
        vcx.run_until_parked();
        vcx.update(|_, cx| assert!(!ed.read(cx).link_hover.visible));
    }
}
