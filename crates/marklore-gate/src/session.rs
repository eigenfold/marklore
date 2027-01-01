//! Session restore, as Electron's `session.json` (`flushSession` in
//! `src/app.js`, its boot in `desktop/main.mjs`): the library folder, the
//! open notes in their order, the active one, and each note's mode, reading
//! position, caret, folded sections, and unsaved drafts. They are written to
//! `marklore-gate.session` in the active desktop data folder after a 700 ms
//! debounce (and at most every 5 s while changing) and when the window closes,
//! and reopened at the next start.
//!
//! Dirty tabs of existing files keep their draft text and base (`tab_draft`);
//! on restore, if the file on disk changed since the draft was taken, the
//! conflict bar is shown instead of overwriting the file.
//!
//! A scripted run neither reads nor writes the session unless a step asks
//! (`session-start`, `session-save`, `session-restore`), so every suite starts
//! as before.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui::{App, Context, Entity, EntityId, Window};
use marklore_core::backlinks::same_path;
use marklore_core::edit::{Step, TextPath};
use marklore_core::i18n::{t, tf};

use crate::dialog::{ButtonTone, DialogButton, ModalDialog};
use crate::editor::Editor;
use crate::modes::Mode;
use crate::shell::Shell;
use crate::tabgroups::{GroupColor, MAX_GROUPS, TabGroup, normalize_name};

const HEADER: &str = "marklore-gate session 1";
/// Electron debounces session writes by 700 ms (`src/app.js:3160`).
pub(crate) const DEBOUNCE_MS: u64 = 700;
/// Electron writes at most every 5 s while typing; so does the gate.
const AUTOSAVE_MS: u64 = 5000;
/// Electron's session persistence cap (`desktop/main.mjs:588`: 64 MB).
pub const MAX_SESSION_BYTES: usize = 64 * 1024 * 1024;
/// Electron restores at most 100 tabs.
pub(crate) const MAX_TABS: usize = 100;
const MAX_DIAGRAM_SIZES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QuitPrompt {
    Dirty,
    WriteError { error: String, dirty: bool },
    /// What the owner chose to open to AI is not in force yet.
    AccessNotInForce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitChoice {
    Cancel,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuitPromptSpec {
    pub(crate) title: &'static str,
    pub(crate) message: String,
    pub(crate) cancel_label: &'static str,
    pub(crate) confirm_label: &'static str,
    pub(crate) danger: bool,
}

pub(crate) fn truncate_error(error: &str, max_chars: usize) -> String {
    error.chars().take(max_chars).collect()
}

pub(crate) fn quit_prompt_spec(prompt: &QuitPrompt) -> QuitPromptSpec {
    match prompt {
        QuitPrompt::Dirty => QuitPromptSpec {
            title: t("有未保存的笔记"),
            message: t("恢复草稿已写入本机，下次启动时恢复；原文件不会自动覆盖。").into(),
            cancel_label: t("取消"),
            confirm_label: t("退出并保留恢复草稿"),
            danger: false,
        },
        QuitPrompt::WriteError { error, dirty } => {
            let detail = if *dirty {
                t("未保存的草稿不会在下次启动时恢复。建议取消，先保存笔记。")
            } else {
                t("下次启动时可能无法恢复标签页和阅读位置。")
            };
            QuitPromptSpec {
                title: t("恢复数据未能写入"),
                message: format!("{error}\n\n{detail}"),
                cancel_label: t("取消"),
                confirm_label: t("仍然退出"),
                danger: true,
            }
        }
        QuitPrompt::AccessNotInForce => QuitPromptSpec {
            title: t("新的 AI 读取范围还没有生效"),
            message: t("现在退出，AI 仍可能按之前的选择读取笔记，直到下次启动 Marklore。建议取消，稍后再退出。").into(),
            cancel_label: t("取消"),
            confirm_label: t("仍然退出"),
            danger: true,
        },
    }
}

pub fn session_path() -> PathBuf {
    crate::desktop::data_path(marklore_core::data_dir::SESSION_FILE)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub root: Option<PathBuf>,
    pub active: Option<PathBuf>,
    pub active_ix: Option<usize>,
    pub groups: Vec<TabGroup>,
    pub tabs: Vec<TabState>,
    pub unlisted_open: Vec<PathBuf>,
    pub focus_folder: Option<PathBuf>,
    pub diagram_sizes: Vec<(u64, usize, f32, f32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DraftState {
    pub title: String,
    pub text: String,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileDraftState {
    pub text: String,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabState {
    pub path: PathBuf,
    pub mode: Mode,
    /// The top-level block at the top of the view, and how far it is scrolled.
    pub block: usize,
    pub offset_y: f32,
    pub caret: Option<(TextPath, usize)>,
    /// Source mode: the text offset of the first line shown.
    pub source_top: Option<usize>,
    /// The folded sections of Read mode, by their headings' anchors (`marklore_core::slug`,
    /// as the outline numbers repeats), or folder-view folds.
    pub folds: Vec<String>,
    /// Pre-order 0-based indices of open `<details>` blocks (`None` if none).
    pub details: Option<Vec<usize>>,
    /// Generated read-only folder index tab (`FolderView`).
    pub generated: bool,
    /// Optional tab group id (`tab-groups.js`).
    pub group_id: Option<String>,
    /// Unsaved untitled draft payload (`draft` record).
    pub draft: Option<DraftState>,
    /// Unsaved edits to an existing file (`tab_draft` record).
    pub file_draft: Option<FileDraftState>,
}

impl TabState {
    pub(crate) fn has_unsaved_draft(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| d.text != d.base)
            || self.file_draft.as_ref().is_some_and(|fd| fd.text != fd.base)
    }
}

/// Fields are tab separated, one record a line: `%`, tabs, line breaks and
/// the folds' separator are written as `%XX` (Windows paths stay readable).
fn escaped_len(s: &str) -> usize {
    let mut len = s.len();
    for c in s.chars() {
        if matches!(c, '%' | '\t' | '\n' | '\r' | '\u{1f}') {
            // 1 byte -> "%XX" (3 bytes)
            len += 2;
        }
    }
    len
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '\t' | '\n' | '\r' | '\u{1f}' => out.push_str(&format!("%{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        match rest.get(i + 1..i + 3).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32) {
            Some(c) => {
                out.push(c);
                rest = &rest[i + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `3/L1,0/Q2/D0@1,2#17`: block, steps, cell and offset.
pub fn encode_caret(path: &TextPath, at: usize) -> String {
    let mut s = path.block.to_string();
    for step in &path.steps {
        match step {
            Step::List(i, c) => s.push_str(&format!("/L{i},{c}")),
            Step::Quote(i) => s.push_str(&format!("/Q{i}")),
            Step::Details(i) => s.push_str(&format!("/D{i}")),
            Step::Column(c, b) => s.push_str(&format!("/C{c},{b}")),
        }
    }
    if let Some((r, c)) = path.cell {
        s.push_str(&format!("@{r},{c}"));
    }
    format!("{s}#{at}")
}

pub fn decode_caret(s: &str) -> Option<(TextPath, usize)> {
    let (path, at) = s.split_once('#')?;
    let (path, cell) = match path.split_once('@') {
        Some((p, c)) => {
            let (r, c) = c.split_once(',')?;
            (p, Some((r.parse().ok()?, c.parse().ok()?)))
        }
        None => (path, None),
    };
    let mut parts = path.split('/');
    let block = parts.next()?.parse().ok()?;
    let mut steps = Vec::new();
    for p in parts {
        let (kind, rest) = p.split_at(p.char_indices().nth(1)?.0);
        steps.push(match kind {
            "L" => {
                let (i, c) = rest.split_once(',')?;
                Step::List(i.parse().ok()?, c.parse().ok()?)
            }
            "Q" => Step::Quote(rest.parse().ok()?),
            "D" => Step::Details(rest.parse().ok()?),
            "C" => {
                let (c, b) = rest.split_once(',')?;
                Step::Column(c.parse().ok()?, b.parse().ok()?)
            }
            _ => return None,
        });
    }
    Some((TextPath { block, steps, cell }, at.parse().ok()?))
}

fn parse_tab_fields(
    mode: &str,
    block: &str,
    offset: &str,
    caret: &str,
    source: &str,
    folds: &str,
) -> Option<(Mode, usize, f32, Option<(TextPath, usize)>, Option<usize>, Vec<String>)> {
    let (mode, block, offset_y) = (Mode::parse(mode)?, block.parse().ok()?, offset.parse::<f32>().ok()?);
    Some((
        mode,
        block,
        if offset_y.is_finite() { offset_y } else { 0.0 },
        decode_caret(caret),
        source.parse().ok(),
        folds.split('\u{1f}').filter(|f| !f.is_empty()).map(unescape).collect(),
    ))
}

impl Session {
    pub fn encode(&self) -> String {
        let mut out = format!("{HEADER}\n");
        if let Some(r) = &self.root {
            out.push_str(&format!("root\t{}\n", escape(&r.to_string_lossy())));
        }
        if let Some(a) = &self.active {
            out.push_str(&format!("active\t{}\n", escape(&a.to_string_lossy())));
        }
        if let Some(ix) = self.active_ix {
            out.push_str(&format!("active_ix\t{ix}\n"));
        }
        for g in self.groups.iter().take(MAX_GROUPS) {
            out.push_str(&format!(
                "group\t{}\t{}\t{}\t{}\n",
                escape(&g.id),
                escape(&g.name),
                g.color.as_str(),
                if g.collapsed { 1 } else { 0 }
            ));
        }
        if let Some(f) = &self.focus_folder {
            out.push_str(&format!("focus_folder\t{}\n", escape(&f.to_string_lossy())));
        }
        for p in &self.unlisted_open {
            out.push_str(&format!("unlisted\t{}\n", escape(&p.to_string_lossy())));
        }
        for t in &self.tabs {
            let caret = t.caret.as_ref().map(|(p, at)| encode_caret(p, *at)).unwrap_or_else(|| "-".into());
            let source = t.source_top.map(|o| o.to_string()).unwrap_or_else(|| "-".into());
            let folds: Vec<String> = t.folds.iter().map(|f| escape(f)).collect();
            if t.generated {
                let gid_suffix = match &t.group_id {
                    Some(gid) => format!("\t{}", escape(gid)),
                    None => String::new(),
                };
                out.push_str(&format!(
                    "generated\t{}\t{}{gid_suffix}\n",
                    escape(&t.path.to_string_lossy()),
                    folds.join("\u{1f}"),
                ));
                if t.block > 0 || (t.offset_y.is_finite() && t.offset_y > 0.0) {
                    out.push_str(&format!("generated_scroll\t{}\t{:.1}\n", t.block, t.offset_y));
                }
                continue;
            }
            if let Some(draft) = &t.draft {
                let gid = t.group_id.as_deref().map(escape).unwrap_or_default();
                out.push_str(&format!(
                    "draft\t{}\t{}\t{}\t{:.1}\t{caret}\t{source}\t{}\t{gid}\t{}\t{}\n",
                    escape(&draft.title),
                    t.mode.name(),
                    t.block,
                    t.offset_y,
                    folds.join("\u{1f}"),
                    escape(&draft.text),
                    escape(&draft.base),
                ));
            } else {
                let gid_suffix = match &t.group_id {
                    Some(gid) => format!("\t{}", escape(gid)),
                    None => String::new(),
                };
                out.push_str(&format!(
                    "tab\t{}\t{}\t{}\t{:.1}\t{caret}\t{source}\t{}{gid_suffix}\n",
                    escape(&t.path.to_string_lossy()),
                    t.mode.name(),
                    t.block,
                    t.offset_y,
                    folds.join("\u{1f}")
                ));
                if let Some(fd) = &t.file_draft {
                    out.push_str(&format!(
                        "tab_draft\t{}\t{}\n",
                        escape(&fd.text),
                        escape(&fd.base),
                    ));
                }
            }
            if let Some(details) = &t.details {
                let spec = if details.is_empty() {
                    "-".to_string()
                } else {
                    details.iter().map(usize::to_string).collect::<Vec<_>>().join(",")
                };
                out.push_str(&format!("tab_details\t{spec}\n"));
            }
        }
        let mut sizes: Vec<_> = self
            .diagram_sizes
            .iter()
            .copied()
            .filter(|&(_, _, w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
            .collect();
        sizes.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        for (source, len, w, h) in sizes.into_iter().take(MAX_DIAGRAM_SIZES) {
            out.push_str(&format!("diagram\t{source:016x}\t{len}\t{w}\t{h}\n"));
        }
        out
    }

    /// What a session file holds; a damaged line is left out (Electron
    /// starts empty from a damaged file; one bad tab loses only itself).
    pub fn decode(text: &str) -> Option<Session> {
        let mut lines = text.lines();
        if lines.next()?.trim_start_matches('\u{feff}') != HEADER {
            return None;
        }
        let mut s = Session::default();
        for line in lines {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["root", p] => s.root = Some(PathBuf::from(unescape(p))),
                ["active", p] => s.active = Some(PathBuf::from(unescape(p))),
                ["active_ix", ix] => s.active_ix = ix.parse().ok(),
                ["focus_folder", p] => s.focus_folder = Some(PathBuf::from(unescape(p))),
                ["unlisted", p] => s.unlisted_open.push(PathBuf::from(unescape(p))),
                ["group", id, name, color, collapsed] => {
                    let id = unescape(id);
                    if id.is_empty() || s.groups.len() >= MAX_GROUPS || s.groups.iter().any(|g| g.id == id) {
                        continue;
                    }
                    let collapsed = match *collapsed {
                        "1" | "true" => true,
                        "0" | "false" => false,
                        _ => continue,
                    };
                    s.groups.push(TabGroup {
                        id,
                        name: normalize_name(&unescape(name)),
                        color: GroupColor::parse(color),
                        collapsed,
                    });
                }
                ["tab", path, mode, block, offset, caret, source, folds] => {
                    let Some((mode, block, offset_y, caret, source_top, folds)) =
                        parse_tab_fields(mode, block, offset, caret, source, folds)
                    else {
                        continue;
                    };
                    s.tabs.push(TabState {
                        path: PathBuf::from(unescape(path)),
                        mode,
                        block,
                        offset_y,
                        caret,
                        source_top,
                        folds,
                        details: None,
                        generated: false,
                        group_id: None,
                        draft: None,
                        file_draft: None,
                    });
                }
                ["tab", path, mode, block, offset, caret, source, folds, gid] => {
                    let Some((mode, block, offset_y, caret, source_top, folds)) =
                        parse_tab_fields(mode, block, offset, caret, source, folds)
                    else {
                        continue;
                    };
                    let gid = unescape(gid);
                    s.tabs.push(TabState {
                        path: PathBuf::from(unescape(path)),
                        mode,
                        block,
                        offset_y,
                        caret,
                        source_top,
                        folds,
                        details: None,
                        generated: false,
                        group_id: (!gid.is_empty()).then_some(gid),
                        draft: None,
                        file_draft: None,
                    });
                }
                ["tab_draft", text, base] => {
                    if let Some(last) = s.tabs.last_mut() && last.draft.is_none() && !last.generated {
                        last.file_draft = Some(FileDraftState {
                            text: unescape(text),
                            base: unescape(base),
                        });
                    }
                }
                ["tab_details", spec] => {
                    if let Some(last) = s.tabs.last_mut() && !last.generated {
                        if *spec == "-" {
                            last.details = Some(Vec::new());
                        } else if let Some(indices) = spec
                            .split(',')
                            .map(|n| n.parse::<usize>().ok())
                            .collect::<Option<Vec<usize>>>()
                        {
                            last.details = Some(indices);
                        }
                    }
                }
                ["generated", path, folds] | ["generated", path, folds, _] => {
                    let gid = f.get(3).map(|g| unescape(g)).filter(|g| !g.is_empty());
                    let folds = folds
                        .split('\u{1f}')
                        .filter(|k| !k.is_empty())
                        .map(unescape)
                        .collect();
                    s.tabs.push(TabState {
                        path: PathBuf::from(unescape(path)),
                        mode: Mode::Read,
                        block: 0,
                        offset_y: 0.0,
                        caret: None,
                        source_top: None,
                        folds,
                        details: None,
                        generated: true,
                        group_id: gid,
                        draft: None,
                        file_draft: None,
                    });
                }
                ["generated_scroll", block, offset] => {
                    if let Some(last) = s.tabs.last_mut()
                        && last.generated
                        && let (Ok(block), Ok(offset_y)) = (block.parse::<usize>(), offset.parse::<f32>())
                    {
                        last.block = block;
                        last.offset_y = if offset_y.is_finite() { offset_y.max(0.0) } else { 0.0 };
                    }
                }
                ["draft", title, mode, block, offset, caret, source, folds, gid, text, base] => {
                    let Some((mode, block, offset_y, caret, source_top, folds)) =
                        parse_tab_fields(mode, block, offset, caret, source, folds)
                    else {
                        continue;
                    };
                    let raw_title = unescape(title);
                    let title = if raw_title.trim().is_empty() { crate::appshell::UNTITLED.to_string() } else { raw_title };
                    let gid = unescape(gid);
                    s.tabs.push(TabState {
                        path: PathBuf::from(&title),
                        mode,
                        block,
                        offset_y,
                        caret,
                        source_top,
                        folds,
                        details: None,
                        generated: false,
                        group_id: (!gid.is_empty()).then_some(gid),
                        draft: Some(DraftState {
                            title,
                            text: unescape(text),
                            base: unescape(base),
                        }),
                        file_draft: None,
                    });
                }
                ["diagram", source, len, w, h] => {
                    if s.diagram_sizes.len() >= MAX_DIAGRAM_SIZES {
                        continue;
                    }
                    let (Ok(source), Ok(len), Ok(w), Ok(h)) = (
                        u64::from_str_radix(source, 16),
                        len.parse::<usize>(),
                        w.parse::<f32>(),
                        h.parse::<f32>(),
                    ) else {
                        continue;
                    };
                    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                        s.diagram_sizes.push((source, len, w, h));
                    }
                }
                _ => {}
            }
        }
        s.tabs.truncate(MAX_TABS);
        Some(s)
    }

    pub fn load(path: &Path) -> Option<Session> {
        Session::decode(&std::fs::read_to_string(path).ok()?)
    }

    /// Written whole beside the old file, then put in its place.
    #[cfg(test)]
    pub fn save_with_cap(&self, path: &Path, max_bytes: usize) -> std::io::Result<()> {
        write_session_capped(path, &self.encode(), max_bytes)
    }

    #[cfg(test)]
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        self.save_with_cap(path, MAX_SESSION_BYTES)
    }
}

#[cfg(test)]
fn persist_captured_session(
    path: &Path,
    captured: Option<Session>,
    has_over_cap: bool,
    max_bytes: usize,
    session_written: &mut String,
) -> Result<bool, String> {
    let Some(plan) = plan_session_write(
        path.to_path_buf(),
        captured,
        has_over_cap,
        max_bytes,
        session_written,
    )
    .map_err(|(e, _)| e)?
    else {
        return Ok(false);
    };
    if write_session_guarded(&plan, None)? {
        *session_written = plan.text;
        Ok(true)
    } else {
        Ok(false)
    }
}

static SESSION_WRITE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SESSION_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(test)]
pub(crate) static SESSION_EPOCH_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct PreparedSessionWrite {
    path: PathBuf,
    text: String,
    only_if_exists: bool,
    max_bytes: usize,
}

fn plan_session_write(
    path: PathBuf,
    captured: Option<Session>,
    has_over_cap: bool,
    max_bytes: usize,
    session_written: &str,
) -> Result<Option<PreparedSessionWrite>, (String, usize)> {
    if has_over_cap {
        crate::log("session not written: 恢复数据过大"); // i18n-ignore
        return Err((t("恢复数据过大").into(), 0));
    }
    let (text, only_if_exists) = match captured {
        Some(s) => (s.encode(), false),
        None => (Session::default().encode(), session_written.is_empty()),
    };
    let text_len = text.len();
    if text_len > max_bytes {
        crate::log(&format!(
            "session not written: 恢复数据过大 ({text_len} bytes > {max_bytes} bytes)" // i18n-ignore
        ));
        return Err((t("恢复数据过大").into(), text_len));
    }
    if !only_if_exists && text == session_written {
        return Ok(None);
    }
    Ok(Some(PreparedSessionWrite {
        path,
        text,
        only_if_exists,
        max_bytes,
    }))
}

fn write_session_guarded(
    plan: &PreparedSessionWrite,
    expected_epoch: Option<u64>,
) -> Result<bool, String> {
    use std::sync::atomic::Ordering;
    let _guard = SESSION_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ep) = expected_epoch && SESSION_WRITE_EPOCH.load(Ordering::Acquire) != ep {
        return Ok(false);
    }
    if plan.only_if_exists && !plan.path.exists() {
        return Ok(false);
    }
    write_session_capped(&plan.path, &plan.text, plan.max_bytes).map_err(|e| e.to_string())?;
    Ok(true)
}

fn is_retryable_rename_err(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33)))
}

fn rename_with_retry(
    mut do_rename: impl FnMut() -> std::io::Result<()>,
    mut sleep: impl FnMut(std::time::Duration),
) -> std::io::Result<()> {
    for attempt in 0.. {
        match do_rename() {
            Ok(()) => return Ok(()),
            Err(err) if attempt < 4 && is_retryable_rename_err(&err) => {
                sleep(std::time::Duration::from_millis(50 << attempt));
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

/// Keeps the two allowed `fs` write calls in one function (`arch-check` `disk:`).
fn write_session_capped(path: &Path, encoded: &str, max_bytes: usize) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if encoded.len() > max_bytes {
        crate::log(&format!(
            "session not written: 恢复数据过大 ({} bytes > {} bytes)", // i18n-ignore
            encoded.len(),
            max_bytes
        ));
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            t("恢复数据过大"),
        ));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("marklore-gate.session");
    let pid = std::process::id();
    let mut created = None;
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Relaxed);
        let temp = path.with_file_name(format!("{name}.tmp.{pid}.{seq}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => {
                created = Some((temp, file));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    let Some((temp, mut file)) = created else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate unique temp file",
        ));
    };
    file.write_all(encoded.as_bytes())?;
    file.sync_all()?;
    drop(file);
    rename_with_retry(|| std::fs::rename(&temp, path), std::thread::sleep)
}

fn source_restore_anchor(
    block: usize,
    offset_y: f32,
    source_top: Option<usize>,
    line_for_offset: impl FnOnce(usize) -> usize,
) -> crate::history::NavAnchor {
    let (block, offset_y) = if block == 0 && offset_y <= 0.0 {
        match source_top.filter(|&top| top > 0) {
            Some(top) => (line_for_offset(top), 0.0),
            None => (0, 0.0),
        }
    } else {
        (block, offset_y)
    };
    crate::history::NavAnchor {
        block,
        in_source: true,
        offset_y,
        caret_path: None,
        caret_at: 0,
        target_id: None,
    }
}

/// A note's mode, place and folds as the session keeps them.
fn capture_tab(
    path: &Path,
    group_id: Option<String>,
    draft: Option<DraftState>,
    file_draft: Option<FileDraftState>,
    e: &Editor,
    cx: &App,
) -> TabState {
    let mut a = e.nav_anchor(None);
    let mut folds: Vec<String> = e.modes.folds.folded.iter().cloned().collect();
    folds.sort();
    let source = e.modes.source.as_ref().filter(|_| e.modes.mode == Mode::Source);
    let source_top = source.map(|s| {
        let sv = s.read(cx);
        let top = sv.list.logical_scroll_top();
        a.block = top.item_ix;
        a.offset_y = f32::from(top.offset_in_item);
        a.caret_path = None;
        a.caret_at = 0;
        sv.top_offset()
    });
    TabState {
        path: path.to_path_buf(),
        mode: e.modes.mode,
        block: a.block,
        offset_y: a.offset_y,
        caret: a.caret_path.map(|p| (p, a.caret_at)),
        source_top,
        folds,
        details: e.doc.open_details_indices(),
        generated: false,
        group_id,
        draft,
        file_draft,
    }
}

/// The note as it was: folds, `<details>`, mode, then the place in it.
fn apply_tab(ed: &Entity<Editor>, t: &TabState, window: &mut Window, cx: &mut Context<Shell>) {
    ed.update(cx, |e, cx| {
        e.modes.folds.folded = t.folds.iter().cloned().collect();
        e.modes.folds.fresh = true;
        e.modes.folds.changed();
        if let Some(open) = &t.details {
            e.doc.apply_open_details(open);
        }
        if t.mode != e.modes.mode {
            e.set_mode(t.mode, window, cx);
        }
        e.note_heights_all();
        if let Some(ix) = &mut e.index_view {
            ix.mark_dirty();
        }
        cx.notify();
        if let Some(src) = e.modes.source.clone().filter(|_| e.modes.mode == Mode::Source) {
            let anchor = source_restore_anchor(t.block, t.offset_y, t.source_top, |top| {
                let s = src.read(cx);
                s.buf.line_of(top.min(s.buf.text.len()))
            });
            src.update(cx, |s, _| {
                if let Some(&start) = s.buf.starts.get(anchor.block.min(s.buf.lines().saturating_sub(1))) {
                    s.buf.move_to(start, false);
                }
            });
            e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
        } else {
            let anchor = crate::history::NavAnchor {
                block: t.block,
                in_source: false,
                offset_y: t.offset_y,
                caret_path: t.caret.as_ref().map(|(p, _)| p.clone()),
                caret_at: t.caret.as_ref().map_or(0, |(_, at)| *at),
                target_id: None,
            };
            e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
            // The split's source pane opened at the preview's place before it moved: it follows now.
            if let Some(src) = e.modes.source.clone().filter(|_| e.is_split_shown()) {
                let at = e.source_offset_for_block(t.block, src.read(cx).text().len());
                src.update(cx, |s, _| s.scroll_to_offset_quiet(at));
            }
        }
        if e.is_folded_away_cached(&e.caret.path) {
            for k in 0..e.caret.path.steps.len() {
                if let Step::Details(i) = e.caret.path.steps[k] {
                    let direct_summary = i == 0 && k + 1 == e.caret.path.steps.len();
                    if direct_summary {
                        continue;
                    }
                    let fold_path = TextPath {
                        block: e.caret.path.block,
                        steps: e.caret.path.steps[..k].to_vec(),
                        cell: None,
                    };
                    if e.doc.fold(&fold_path).is_some_and(|f| f.folded) {
                        let mut summary_steps = fold_path.steps;
                        summary_steps.push(Step::Details(0));
                        e.caret = marklore_core::edit::Caret {
                            path: TextPath {
                                block: e.caret.path.block,
                                steps: summary_steps,
                                cell: None,
                            },
                            at: 0,
                        };
                        e.anchor = None;
                        break;
                    }
                }
            }
        }
        cx.notify();
    });
}

/// The window as the session keeps it; open note tabs (including clean tabs
/// outside library folders) and dirty drafts are persisted.
pub(crate) fn should_persist_tab(untitled: bool, changed: bool, generated: bool) -> bool {
    generated || !untitled || changed
}

pub(crate) fn capture_lazy_tab_state(
    lazy: &TabState,
    live_path: &Path,
    untitled: bool,
    group_id: Option<String>,
    max_bytes: usize,
) -> (Option<TabState>, bool) {
    let changed = lazy.has_unsaved_draft();
    if !should_persist_tab(untitled, changed, lazy.generated) {
        return (None, false);
    }
    let mut state = lazy.clone();
    state.group_id = group_id;
    if let Some(draft) = &state.draft {
        if escaped_len(&draft.text) + escaped_len(&draft.base) + 64 > max_bytes {
            crate::log("session draft skipped: 恢复数据过大"); // i18n-ignore
            return (None, true);
        }
        return (Some(state), false);
    }
    state.path = live_path.to_path_buf();
    let mut over_cap = false;
    if let Some(fd) = &state.file_draft
        && escaped_len(&fd.text) + escaped_len(&fd.base) + 16 > max_bytes
    {
        crate::log("session draft skipped: 恢复数据过大"); // i18n-ignore
        state.file_draft = None;
        over_cap = true;
    }
    (Some(state), over_cap)
}

impl Shell {
    /// The window as the session keeps it; open note tabs and dirty drafts are kept.
    pub(crate) fn capture_session(&self, cx: &App) -> Option<Session> {
        self.capture_session_inner(cx, MAX_SESSION_BYTES).0
    }

    fn capture_session_inner(
        &self,
        cx: &App,
        max_bytes: usize,
    ) -> (Option<Session>, HashSet<EntityId>, bool) {
        let root = self.tree.as_ref().and_then(|t| t.roots.paths().next()).map(Path::to_owned);
        let mut active = None;
        let mut active_ix = None;
        let mut tabs = Vec::new();
        let mut over_cap = HashSet::new();
        let mut lazy_over_cap = false;
        for (shell_ix, t) in self.tabs.iter().enumerate() {
            if let Some(lazy) = t.lazy_state() {
                let (state_opt, over) = capture_lazy_tab_state(
                    lazy,
                    &t.path,
                    t.untitled,
                    t.group_id.clone(),
                    max_bytes,
                );
                if over {
                    lazy_over_cap = true;
                }
                if let Some(state) = state_opt {
                    if self.active == Some(shell_ix) {
                        active_ix = Some(tabs.len());
                        if !t.untitled {
                            active = Some(t.path.clone());
                        }
                    }
                    tabs.push(state);
                }
                continue;
            }
            let Some(ed) = t.editor() else { continue };
            let e = ed.read(cx);
            if e.is_generated_index() {
                let a = e.nav_anchor(None);
                let mut folds: Vec<String> = e.modes.folds.folded.iter().cloned().collect();
                folds.sort();
                let state = TabState {
                    path: t.path.clone(),
                    mode: Mode::Read,
                    block: a.block,
                    offset_y: a.offset_y,
                    caret: None,
                    source_top: None,
                    folds,
                    details: None,
                    generated: true,
                    group_id: t.group_id.clone(),
                    draft: None,
                    file_draft: None,
                };
                if self.active == Some(shell_ix) {
                    active_ix = Some(tabs.len());
                    active = Some(t.path.clone());
                }
                tabs.push(state);
                continue;
            }
            let changed = e.has_changes();
            if !should_persist_tab(t.untitled, changed, false) {
                continue;
            }
            let state = if t.untitled {
                let title = t
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| crate::appshell::UNTITLED.to_string());
                let text = e.note_text();
                let base = e.saved_text().clone();
                if escaped_len(&text) + escaped_len(&base) + 64 > max_bytes {
                    over_cap.insert(ed.entity_id());
                    crate::log("session draft skipped: 恢复数据过大"); // i18n-ignore
                    continue;
                }
                let draft = DraftState { title: title.clone(), text, base };
                capture_tab(Path::new(&title), t.group_id.clone(), Some(draft), None, e, cx)
            } else {
                let file_draft = if changed {
                    let text = e.note_text();
                    let base = e.saved_text().clone();
                    if escaped_len(&text) + escaped_len(&base) + 16 > max_bytes {
                        over_cap.insert(ed.entity_id());
                        crate::log("session draft skipped: 恢复数据过大"); // i18n-ignore
                        None
                    } else {
                        Some(FileDraftState { text, base })
                    }
                } else {
                    None
                };
                capture_tab(&t.path, t.group_id.clone(), None, file_draft, e, cx)
            };
            if self.active == Some(shell_ix) {
                active_ix = Some(tabs.len());
                if !t.untitled {
                    active = Some(t.path.clone());
                }
            }
            tabs.push(state);
        }
        if root.is_none() && tabs.is_empty() {
            return (None, over_cap, lazy_over_cap);
        }
        let groups: Vec<TabGroup> = self
            .tab_groups
            .iter()
            .filter(|g| tabs.iter().any(|t| t.group_id.as_deref() == Some(g.id.as_str())))
            .cloned()
            .collect();
        let unlisted_open = self
            .tree
            .as_ref()
            .map(|t| t.unlisted_open_paths())
            .unwrap_or_default();
        let focus_folder = self
            .tree
            .as_ref()
            .and_then(|t| t.focused_folder().map(Path::to_path_buf));
        (
            Some(Session {
                root,
                active,
                active_ix,
                groups,
                tabs,
                unlisted_open,
                focus_folder,
                diagram_sizes: crate::diagram_view::snapshot_known_sizes(),
            }),
            over_cap,
            lazy_over_cap,
        )
    }

    /// Writes the session if it changed since the last write.
    pub(crate) fn save_session_now(&mut self, cx: &App) -> Result<bool, String> {
        self.save_session_with_cap(MAX_SESSION_BYTES, cx)
    }

    fn prepare_session_write(
        &mut self,
        max_bytes: usize,
        cx: &App,
    ) -> Result<Option<PreparedSessionWrite>, String> {
        let (mut opt, mut over_cap, lazy_over_cap) = self.capture_session_inner(cx, max_bytes);
        if let Some(kept) = &self.disk.kept_session {
            opt = crate::startup_tabs::merge_quick_look(kept, opt);
        }
        #[cfg(test)]
        let path = self.settings_path().with_extension("session");
        #[cfg(not(test))]
        let path = session_path();
        let res = plan_session_write(
            path,
            opt,
            !over_cap.is_empty() || lazy_over_cap,
            max_bytes,
            &self.disk.session_written,
        );
        match res {
            Ok(plan) => {
                // An undo matching the last completed snapshot must still
                // supersede a move whose write is in flight.
                if plan.is_some() {
                    self.disk.session_written.clear();
                }
                self.disk.draft_over_cap = over_cap;
                Ok(plan)
            }
            Err((err, text_len)) => {
                if text_len > max_bytes {
                    for t in &self.tabs {
                        if let Some(ed) = t.editor() && ed.read(cx).has_changes() {
                            over_cap.insert(ed.entity_id());
                        }
                    }
                }
                self.disk.draft_over_cap = over_cap;
                Err(err)
            }
        }
    }

    pub(crate) fn save_session_with_cap(&mut self, max_bytes: usize, cx: &App) -> Result<bool, String> {
        let Some(plan) = self.prepare_session_write(max_bytes, cx)? else {
            return Ok(false);
        };
        SESSION_WRITE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if write_session_guarded(&plan, None)? {
            self.disk.session_written = plan.text;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn run_async_session_save(
        this: &gpui::WeakEntity<Self>,
        cx: &mut gpui::AsyncApp,
        clear_debounce: bool,
    ) -> bool {
        let Ok(prepared) = this.update(cx, |shell, cx| {
            if clear_debounce && let Some(task) = shell.disk.session_debounce.take() {
                // The timer has fired. Dropping its task here would cancel
                // the save when it yields to the background writer.
                task.detach();
            }
            if shell.disk.closing {
                return None;
            }
            let before = shell.disk.draft_over_cap.clone();
            let res = shell.prepare_session_write(MAX_SESSION_BYTES, cx);
            if shell.disk.draft_over_cap != before {
                cx.notify();
            }
            match res {
                Ok(Some(plan)) => {
                    let epoch = SESSION_WRITE_EPOCH
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
                        + 1;
                    Some((plan, epoch))
                }
                Ok(None) => None,
                Err(e) => {
                    crate::log(&format!("session not written: {e}"));
                    None
                }
            }
        }) else {
            return false;
        };
        let Some((plan, epoch)) = prepared else {
            return true;
        };
        let (plan, res) = cx
            .background_executor()
            .spawn(async move {
                let res = write_session_guarded(&plan, Some(epoch));
                (plan, res)
            })
            .await;
        let Ok(()) = this.update(cx, |shell, _| match res {
            Ok(true)
                if SESSION_WRITE_EPOCH.load(std::sync::atomic::Ordering::Acquire) == epoch =>
            {
                shell.disk.session_written = plan.text;
            }
            Ok(_) => {}
            Err(e) => crate::log(&format!("session not written: {e}")),
        }) else {
            return false;
        };
        true
    }

    pub(crate) fn schedule_session_save(&mut self, cx: &mut Context<Self>) {
        if !self.disk.session_on || self.disk.closing {
            return;
        }
        self.disk.session_debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(DEBOUNCE_MS))
                .await;
            Self::run_async_session_save(&this, cx, true).await;
        }));
    }

    /// Forces a fresh session write right before hiding or quitting, matching
    /// Electron's `flushSession` + `closeReady`. Returns `Some(error)` if the
    /// recovery session could not be written (or a dirty draft exceeded the cap).
    pub(crate) fn flush_session_for_close(&mut self, cx: &App) -> Option<String> {
        self.disk.session_debounce = None;
        if !self.disk.session_on {
            return None;
        }
        self.disk.session_written.clear();
        match self.save_session_now(cx) {
            Err(e) => {
                crate::log(&format!("session not written: {e}"));
                Some(truncate_error(&e, 500))
            }
            Ok(_) => None,
        }
    }

    pub(crate) fn clear_closing_draft(&mut self, path: &Path, untitled: bool) {
        let Some(s) = self.disk.closing_session.as_mut() else {
            return;
        };
        if untitled {
            let title = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| crate::appshell::UNTITLED.to_string());
            if let Some(pos) = s
                .tabs
                .iter()
                .position(|t| t.draft.as_ref().is_some_and(|d| d.title == title))
            {
                s.tabs.remove(pos);
                if let Some(aix) = s.active_ix {
                    if aix == pos {
                        s.active_ix = None;
                    } else if aix > pos {
                        s.active_ix = Some(aix - 1);
                    }
                }
            }
        } else if let Some(t) = s
            .tabs
            .iter_mut()
            .find(|t| t.draft.is_none() && same_path(&t.path, path))
        {
            t.file_draft = None;
        }
    }

    fn push_untitled_draft_tab(
        &mut self,
        title: &str,
        text: String,
        base: String,
        t: &TabState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.untitled_seq += 1;
        let name = crate::appshell::untitled_name(Path::new(title));
        let path = crate::appshell::untitled_path_named(self.untitled_seq, &name);
        let ed = self.make_editor(path.clone(), text, None, cx);
        ed.update(cx, |e, _| {
            e.restore_draft_base(base);
        });
        let mut tab = self.make_editor_tab(path, ed.clone(), true, cx);
        tab.group_id = t.group_id.clone();
        tab.dirty = ed.read(cx).has_changes();
        self.tabs.push(tab);
        let ix = self.tabs.len() - 1;
        apply_tab(&ed, t, window, cx);
        self.tabs[ix].dirty = ed.read(cx).has_changes();
        ix
    }

    fn restore_file_draft(
        &mut self,
        t: &TabState,
        fd: &FileDraftState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let disk_text = match crate::extsync::read_disk(&t.path) {
            crate::extsync::Disk::Text(disk_text) => disk_text,
            crate::extsync::Disk::Missing | crate::extsync::Disk::Error(_) => {
                return self.push_untitled_draft_tab(
                    &t.path.to_string_lossy(),
                    fd.text.clone(),
                    fd.base.clone(),
                    t,
                    window,
                    cx,
                );
            }
        };
        let (ix, ed) = match self
            .tabs
            .iter()
            .position(|x| !x.untitled && !x.is_start() && same_path(&x.path, &t.path))
        {
            Some(ix) => {
                if let Some(ed) = self.tabs[ix].editor().cloned() {
                    ed.update(cx, |e, cx| {
                        e.replace_text_in_memory(fd.text.clone(), cx);
                        e.restore_draft_base(fd.base.clone());
                    });
                    (ix, ed)
                } else {
                    let ed = self.make_editor(
                        t.path.clone(),
                        fd.text.clone(),
                        self.library_root_for(&t.path).map(Path::to_owned),
                        cx,
                    );
                    ed.update(cx, |e, _| {
                        e.restore_draft_base(fd.base.clone());
                    });
                    self.install_hydrated_editor(ix, t.path.clone(), ed.clone(), false, cx);
                    (ix, ed)
                }
            }
            None => {
                let ed = self.make_editor(
                    t.path.clone(),
                    fd.text.clone(),
                    self.library_root_for(&t.path).map(Path::to_owned),
                    cx,
                );
                ed.update(cx, |e, _| {
                    e.restore_draft_base(fd.base.clone());
                });
                let tab = self.make_editor_tab(t.path.clone(), ed.clone(), false, cx);
                self.tabs.push(tab);
                (self.tabs.len() - 1, ed)
            }
        };
        self.tabs[ix].group_id = t.group_id.clone();
        if disk_text != fd.base {
            self.disk.conflicts.insert(
                ed.entity_id(),
                crate::extsync::Conflict { disk: disk_text, hidden: false },
            );
        } else {
            self.disk.conflicts.remove(&ed.entity_id());
        }
        apply_tab(&ed, t, window, cx);
        self.tabs[ix].dirty = ed.read(cx).has_changes();
        ix
    }

    pub(crate) fn make_lazy_tab(
        &self,
        path: PathBuf,
        state: TabState,
        cx: &mut Context<Self>,
    ) -> crate::tabs::Tab {
        let dirty = state.has_unsaved_draft();
        let untitled = state.draft.is_some();
        let group_id = state.group_id.clone();
        let mut tab = crate::tabs::Tab {
            id: crate::tabs::TabId::next(),
            path,
            body: crate::tabs::TabBody::Lazy(Box::new(state)),
            dirty,
            untitled,
            index_heading: None,
            index_heading_rev: None,
            group_id,
            focus: cx.focus_handle(),
            _observer: None,
        };
        let root = self.library_root_for(&tab.path);
        tab.sync_lazy_index_heading(root);
        tab
    }

    pub(crate) fn observe_editor(
        &self,
        editor: &Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        cx.observe(editor, |shell, editor, cx| {
            if shell.editor() == Some(&editor) {
                shell.sync_ai_marks(cx);
            }
            shell.remeasure_review_if_active(editor.entity_id(), cx);
            // A read first: an update marks the editor changed (gpui-fast).
            let (dirty, due) = {
                let e = editor.read(cx);
                (e.is_dirty(), e.rich_to_source_due())
            };
            if due {
                editor.update(cx, |e, cx| e.sync_rich_to_source(cx));
            }
            if let Some(tab) = shell.tabs.iter_mut().find(|t| t.editor() == Some(&editor)) {
                let renamed = tab.sync_index_heading(cx);
                if renamed || tab.dirty != dirty {
                    tab.dirty = dirty;
                    cx.notify();
                }
            }
            shell.schedule_session_save(cx);
        })
    }

    fn install_hydrated_editor(
        &mut self,
        ix: usize,
        path: PathBuf,
        editor: Entity<Editor>,
        untitled: bool,
        cx: &mut Context<Self>,
    ) {
        self.sync_note_shell_modal(&editor, cx);
        let observer = self.observe_editor(&editor, cx);
        let tab = &mut self.tabs[ix];
        tab.path = path;
        tab.untitled = untitled;
        tab.body = crate::tabs::TabBody::Editor(editor);
        tab._observer = Some(observer);
        tab.invalidate_index_heading();
        tab.sync_index_heading(cx);
    }

    pub(crate) fn hydrate_tab(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Editor>, String> {
        if ix >= self.tabs.len() {
            return Err("tab index out of range".into());
        }
        if let Some(ed) = self.tabs[ix].editor().cloned() {
            return Ok(ed);
        }
        let Some(st) = self.tabs[ix].lazy_state().cloned() else {
            return Err("not a lazy tab".into());
        };
        let path = self.tabs[ix].path.clone();
        if st.generated {
            if !path.is_dir() {
                return Err(tf!("{}: 文件夹不存在", marklore_core::paths::display_path(&path)));
            }
            let lib_root = self.tree_root_for(&path).map(Path::to_owned);
            let title = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| crate::ai_settings::plain(&path));
            let ed = self.make_editor(path.clone(), format!("# {title}\n"), lib_root, cx);
            ed.update(cx, |e, cx| e.enable_generated_index(path.clone(), cx));
            self.install_hydrated_editor(ix, path, ed.clone(), false, cx);
            let folds = crate::indexview::normalize_legacy_generated_folds(&st.folds);
            let anchor = crate::history::NavAnchor {
                block: st.block,
                in_source: false,
                offset_y: st.offset_y,
                caret_path: None,
                caret_at: 0,
                target_id: None,
            };
            ed.update(cx, |e, cx| {
                e.modes.folds.folded = folds.iter().cloned().collect();
                e.modes.folds.changed();
                if let Some(ix_state) = &mut e.index_view {
                    ix_state.mark_dirty();
                }
                e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
                cx.notify();
            });
            self.tabs[ix].dirty = false;
            self.follow_disk(cx);
            return Ok(ed);
        }
        if let Some(draft) = &st.draft {
            let ed = self.make_editor(path.clone(), draft.text.clone(), None, cx);
            ed.update(cx, |e, _| {
                e.restore_draft_base(draft.base.clone());
            });
            self.install_hydrated_editor(ix, path, ed.clone(), true, cx);
            apply_tab(&ed, &st, window, cx);
            self.tabs[ix].dirty = ed.read(cx).has_changes();
            return Ok(ed);
        }
        if let Some(fd) = &st.file_draft {
            return match crate::extsync::read_disk(&path) {
                crate::extsync::Disk::Text(disk_text) => {
                    let ed = self.make_editor(
                        path.clone(),
                        fd.text.clone(),
                        self.library_root_for(&path).map(Path::to_owned),
                        cx,
                    );
                    ed.update(cx, |e, _| {
                        e.restore_draft_base(fd.base.clone());
                    });
                    self.install_hydrated_editor(ix, path, ed.clone(), false, cx);
                    if disk_text != fd.base {
                        self.disk.conflicts.insert(
                            ed.entity_id(),
                            crate::extsync::Conflict { disk: disk_text, hidden: false },
                        );
                    } else {
                        self.disk.conflicts.remove(&ed.entity_id());
                    }
                    apply_tab(&ed, &st, window, cx);
                    self.tabs[ix].dirty = ed.read(cx).has_changes();
                    self.follow_disk(cx);
                    Ok(ed)
                }
                crate::extsync::Disk::Missing | crate::extsync::Disk::Error(_) => {
                    let title = crate::appshell::untitled_name(&path);
                    self.untitled_seq += 1;
                    let u_path = crate::appshell::untitled_path_named(self.untitled_seq, &title);
                    let ed = self.make_editor(u_path.clone(), fd.text.clone(), None, cx);
                    ed.update(cx, |e, _| {
                        e.restore_draft_base(fd.base.clone());
                    });
                    self.install_hydrated_editor(ix, u_path, ed.clone(), true, cx);
                    apply_tab(&ed, &st, window, cx);
                    self.tabs[ix].dirty = ed.read(cx).has_changes();
                    Ok(ed)
                }
            };
        }
        crate::diffview::check_open(&path)?;
        let lib_root = self.library_root_for(&path).map(Path::to_owned);
        let text = if lib_root.is_some() {
            let root = self.tree_root_for(&path).ok_or("no library")?.to_owned();
            crate::diffview::read_library_file(&root, &path)?
        } else {
            marklore_core::library::read_text_capped(&path)
                .map_err(|e| format!("{}: {e}", marklore_core::paths::display_path(&path)))?
        };
        let ed = self.make_editor(path.clone(), text, lib_root, cx);
        self.install_hydrated_editor(ix, path, ed.clone(), false, cx);
        apply_tab(&ed, &st, window, cx);
        self.tabs[ix].dirty = ed.read(cx).has_changes();
        self.follow_disk(cx);
        Ok(ed)
    }

    fn remove_broken_lazy_tab(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let closing_id = self.tabs[ix].id;
        self.tabs.remove(ix);
        self.tab_ext.tab_bounds.borrow_mut().retain(|(tid, _)| *tid != closing_id);
        if let Some(act) = self.active {
            if act == ix {
                self.active = None;
            } else if ix < act {
                self.active = Some(act - 1);
            }
        }
        self.normalize_tab_groups();
        self.schedule_session_save(cx);
        cx.notify();
    }

    pub(crate) fn ensure_tab_hydrated_for_activate(
        &mut self,
        mut ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        while ix < self.tabs.len() {
            if !self.tabs[ix].is_lazy() {
                return Some(ix);
            }
            match self.hydrate_tab(ix, window, cx) {
                Ok(_) => return Some(ix),
                Err(err) => {
                    if self.tabs[ix].lazy_state().is_some_and(|st| st.file_draft.is_some()) {
                        self.show_toast(err, false, cx);
                        return None;
                    }
                    let closing_group =
                        crate::tabgroups::GroupedTab::group_id(&self.tabs[ix]).map(str::to_owned);
                    self.show_toast(err, false, cx);
                    self.remove_broken_lazy_tab(ix, window, cx);
                    ix = crate::tabgroups::next_active_after_close(
                        &self.tabs,
                        ix,
                        closing_group.as_deref(),
                    )?;
                }
            }
        }
        None
    }

    /// Reopens what the session holds: in the same library, its notes and
    /// dirty drafts in order; a single note opened on its own gets its own
    /// draft, mode and place back.
    pub(crate) fn restore_session(&mut self, s: &Session, window: &mut Window, cx: &mut Context<Self>) -> String {
        let t_restore = crate::trace::begin();
        crate::diagram_view::seed_known_sizes(&s.diagram_sizes);
        let roots = self.roots();
        if !should_restore_session(
            s,
            &roots,
            |p| self.tree_root_for(p).is_some(),
        ) {
            if roots.is_empty() {
                return self.restore_open_note(s, window, cx);
            }
            return "session is of another library".into();
        }
        let was = self.replaying_history;
        self.replaying_history = true;
        let mut restored = 0;
        let mut restored_map: Vec<(usize, crate::tabs::TabId)> = Vec::new();
        for g in &s.groups {
            if !self.tab_groups.iter().any(|existing| existing.id == g.id) {
                self.tab_groups.push(g.clone());
            }
        }
        for (s_ix, t) in s.tabs.iter().take(MAX_TABS).enumerate() {
            if t.generated {
                if !t.path.is_dir() || (!roots.is_empty() && self.tree_root_for(&t.path).is_none()) {
                    continue;
                }
                let mut norm = t.clone();
                norm.folds = crate::indexview::normalize_legacy_generated_folds(&t.folds);
                let tid = match self.tabs.iter().position(|x| x.is_generated_folder(cx) && same_path(&x.path, &t.path)) {
                    Some(ix) => {
                        self.tabs[ix].group_id = t.group_id.clone();
                        if let Some(ed) = self.tabs[ix].editor().cloned() {
                            let anchor = crate::history::NavAnchor {
                                block: t.block,
                                in_source: false,
                                offset_y: t.offset_y,
                                caret_path: None,
                                caret_at: 0,
                                target_id: None,
                            };
                            ed.update(cx, |e, cx| {
                                e.modes.folds.folded = norm.folds.iter().cloned().collect();
                                e.modes.folds.changed();
                                if let Some(ix_state) = &mut e.index_view {
                                    ix_state.mark_dirty();
                                }
                                e.restore_nav_anchor_preserving_folds(&anchor, window, cx);
                                cx.notify();
                            });
                        } else {
                            self.tabs[ix].body = crate::tabs::TabBody::Lazy(Box::new(norm));
                        }
                        self.tabs[ix].id
                    }
                    None => {
                        let tab = self.make_lazy_tab(t.path.clone(), norm, cx);
                        let id = tab.id;
                        self.tabs.push(tab);
                        id
                    }
                };
                restored_map.push((s_ix, tid));
                restored += 1;
                continue;
            }
            if let Some(draft) = &t.draft {
                let ix = self.push_untitled_draft_tab(
                    &draft.title,
                    draft.text.clone(),
                    draft.base.clone(),
                    t,
                    window,
                    cx,
                );
                restored_map.push((s_ix, self.tabs[ix].id));
                restored += 1;
                continue;
            }
            if let Some(fd) = &t.file_draft {
                let ix = self.restore_file_draft(t, fd, window, cx);
                restored_map.push((s_ix, self.tabs[ix].id));
                restored += 1;
                continue;
            }
            if !t.path.is_file() || crate::diffview::check_open(&t.path).is_err() {
                continue;
            }
            let tid = match self.tabs.iter().position(|x| !x.untitled && !x.is_start() && !x.is_generated_folder(cx) && same_path(&x.path, &t.path)) {
                Some(ix) => {
                    self.tabs[ix].group_id = t.group_id.clone();
                    if let Some(ed) = self.tabs[ix].editor().cloned() {
                        apply_tab(&ed, t, window, cx);
                    } else {
                        self.tabs[ix].body = crate::tabs::TabBody::Lazy(Box::new(t.clone()));
                        self.tabs[ix].dirty = t.has_unsaved_draft();
                    }
                    self.tabs[ix].id
                }
                None => {
                    let tab = self.make_lazy_tab(t.path.clone(), t.clone(), cx);
                    let id = tab.id;
                    self.tabs.push(tab);
                    id
                }
            };
            restored_map.push((s_ix, tid));
            restored += 1;
        }
        self.normalize_tab_groups();
        let valid_unlisted: Vec<PathBuf> = s
            .unlisted_open
            .iter()
            .filter(|p| self.tree_root_for(p).is_some() && p.is_dir())
            .cloned()
            .collect();
        let valid_focus = s
            .focus_folder
            .as_ref()
            .filter(|p| self.tree_root_for(p).is_some() && p.is_dir())
            .cloned();
        if let Some(tree) = self.tree.as_mut() {
            tree.set_unlisted_open_paths(valid_unlisted);
            tree.set_focused_folder(valid_focus, cx);
        }
        self.replaying_history = was;
        let active = s
            .active_ix
            .and_then(|aix| restored_map.iter().find(|&&(si, _)| si == aix).map(|&(_, tid)| tid))
            .and_then(|tid| self.index_of_tab(tid))
            .or_else(|| {
                s.active
                    .as_ref()
                    .and_then(|a| self.tabs.iter().position(|t| !t.untitled && !t.is_start() && same_path(&t.path, a)))
            })
            .or_else(|| self.tabs.len().checked_sub(1));
        if let Some(ix) = active {
            self.activate_with_reveal(ix, false, window, cx);
        }
        if restored > 0 {
            self.follow_disk(cx);
        }
        self.disk.session_written = self.capture_session(cx).map(|s| s.encode()).unwrap_or_default();
        crate::trace::end(t_restore, "session_restore", &format!("restored={restored}"));
        format!("restored {restored} notes")
    }

    fn restore_open_note(&mut self, s: &Session, window: &mut Window, cx: &mut Context<Self>) -> String {
        crate::diagram_view::seed_known_sizes(&s.diagram_sizes);
        let Some(ix) = self.active else { return "nothing open".into() };
        let Some(tab) = self.tabs.get(ix) else { return "nothing open".into() };
        let Some(ed) = tab.editor().cloned() else { return "nothing open".into() };
        let Some(t) = s.tabs.iter().find(|t| t.draft.is_none() && !t.generated && same_path(&t.path, &tab.path)) else {
            return "note not in session".into();
        };
        if let Some(fd) = &t.file_draft {
            if let crate::extsync::Disk::Text(disk_text) = crate::extsync::read_disk(&t.path) {
                if disk_text != fd.base {
                    self.disk.conflicts.insert(
                        ed.entity_id(),
                        crate::extsync::Conflict { disk: disk_text, hidden: false },
                    );
                }
            }
            ed.update(cx, |e, cx| {
                e.replace_text_in_memory(fd.text.clone(), cx);
                e.restore_draft_base(fd.base.clone());
            });
            self.tabs[ix].dirty = ed.read(cx).has_changes();
        }
        apply_tab(&ed, t, window, cx);
        if t.file_draft.is_some() {
            self.tabs[ix].dirty = ed.read(cx).has_changes();
        }
        "restored 1 note".into()
    }

    pub(crate) fn start_session_autosave(&mut self, cx: &mut Context<Self>) {
        self.disk.session_on = true;
        self.disk._session_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(AUTOSAVE_MS)).await;
                if !Self::run_async_session_save(&this, cx, false).await {
                    break;
                }
            }
        }));
    }

    /// Restores saved tabs/drafts and opens any incoming CLI paths before the
    /// window's first draw so the first presented frame shows the restored note.
    /// `kept`: the full saved session of a quick-look start (`s` then holds
    /// only its drafts); the window writes it back instead of its own tabs.
    pub(crate) fn restore_startup_tabs(
        &mut self,
        s: Option<&Session>,
        kept: Option<Session>,
        incoming: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = s {
            let note = self.restore_session(s, window, cx);
            crate::log(&format!("session: {note}"));
        }
        // The opened note's reading position still comes from the saved tabs.
        let s = kept.as_ref().or(s);
        let mut files = Vec::new();
        for p in incoming {
            if p.is_dir() {
                if let Err(e) = self.open_library(p, window, cx) {
                    self.show_toast(e, false, cx);
                }
            } else {
                files.push(p);
            }
        }
        if !files.is_empty() {
            let tabs_before: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
            self.open_paths(files, window, cx);
            if let Some(s) = s
                && self.tabs.iter().any(|tab| !tabs_before.contains(&tab.id))
                && !self.active_tab().is_some_and(|t| t.dirty)
            {
                let _ = self.restore_open_note(s, window, cx);
            }
        }
        self.disk.kept_session = kept;
    }

    /// The top bar's "临时窗口" label: says what closing does and offers to keep
    /// the window.
    pub(crate) fn ask_keep_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_l3_modal(cx) {
            return;
        }
        let Some(ed) = self.editor().cloned() else {
            self.keep_window(window, cx);
            return;
        };
        let (cancel_ed, keep_ed) = (ed.downgrade(), ed.downgrade());
        let shell = cx.weak_entity();
        let dlg = ModalDialog {
            title: t("临时窗口").into(),
            message: t("关闭后不保留这里的标签页。保留这个窗口会同时恢复上次的标签页。").into(),
            buttons: vec![
                DialogButton {
                    id: "keep-window-cancel".into(),
                    label: t("取消").into(),
                    tone: ButtonTone::Secondary,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = cancel_ed.update(cx, |e, cx| e.close_dialog(window, cx));
                    }),
                },
                DialogButton {
                    id: "keep-window".into(),
                    label: t("保留这个窗口").into(),
                    tone: ButtonTone::Primary,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = keep_ed.update(cx, |e, cx| e.close_dialog(window, cx));
                        let _ = shell.update(cx, |s, cx| s.keep_window(window, cx));
                    }),
                },
            ],
            default_ix: 1,
            cancel_ix: 0,
        };
        ed.update(cx, |e, cx| e.open_dialog(dlg, window, cx));
    }

    /// Makes a window started by opening a file a normal one: the saved tabs
    /// come back in front of its own, and its tabs are saved from now on. Files
    /// already open here stay untouched, so an unsaved draft is never replaced.
    pub(crate) fn keep_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kept) = self.disk.kept_session.take() else { return };
        let own: Vec<_> = self.tabs.iter().map(|t| t.id).collect();
        let current = self
            .active_tab()
            .filter(|t| !t.is_start())
            .map(|t| (t.id, (!t.untitled).then(|| t.path.clone())));
        let from_start = current.is_none();
        let is_file = |t: &crate::tabs::Tab| !t.untitled && !t.is_start();
        for g in &kept.groups {
            if !self.tab_groups.iter().any(|x| x.id == g.id) {
                self.tab_groups.push(g.clone());
            }
        }
        for saved in kept.tabs.iter().filter(|t| t.group_id.is_some()) {
            if let Some(tab) = self.tabs.iter_mut().find(|t| is_file(t) && same_path(&t.path, &saved.path)) {
                tab.group_id = tab.group_id.take().or_else(|| saved.group_id.clone());
            }
        }
        let open: Vec<PathBuf> = self.tabs.iter().filter(|t| is_file(t)).map(|t| t.path.clone()).collect();
        if let Some(mut saved) = crate::startup_tabs::tabs_to_bring_back(&kept, &open)
            && !saved.tabs.is_empty()
        {
            if let Some((_, Some(path))) = &current {
                saved.active = Some(path.clone());
            }
            let note = self.restore_session(&saved, window, cx);
            crate::log(&format!("session: window kept, {note}"));
        }
        let shown = current.map(|(id, _)| id).or_else(|| self.active_tab().map(|t| t.id));
        if let Some(ix) = shown.and_then(|id| self.index_of_tab(id)) {
            self.activate_with_reveal(ix, false, window, cx);
        }
        if let Some(ix) = self.start_tab_index().filter(|_| from_start && self.tabs.len() > 1) {
            self.drop_start_tab(ix);
        }
        self.tabs.sort_by_key(|t| own.contains(&t.id));
        self.active = shown.and_then(|id| self.index_of_tab(id));
        self.normalize_tab_groups();
        if let Some(item) = self.active.and_then(|ix| self.strip_index_for_tab(ix)) {
            self.tab_scroll.scroll_to_item(item);
        }
        // The file on disk still holds only the kept tabs: write it again.
        self.disk.session_written.clear();
        cx.notify();
    }

    /// Starts tray integration, update checks, and session autosave once the
    /// window is open.
    pub(crate) fn start_session_services(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_tray(window, cx);
        self.start_session_autosave(cx);
    }

    /// At start, restore the saved workspace/drafts first, then open any
    /// incoming CLI paths (Electron's `boot.restored` before `boot.incoming`).
    #[cfg(feature = "shot")]
    pub(crate) fn start_session(
        &mut self,
        s: Option<Session>,
        incoming: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_tray(window, cx);
        let mode = crate::settings::current().startup_tabs;
        let (s, kept) = crate::startup_tabs::startup_sessions(s, mode, &incoming, false);
        self.restore_startup_tabs(s.as_ref(), kept, incoming, window, cx);
        self.start_session_autosave(cx);
    }

    pub(crate) fn save_window_bounds(&self, window: &Window, cx: &gpui::App) {
        // A scripted run's window is hidden; saving it would move the next run's window.
        if crate::appshell::scripted() {
            return;
        }
        let Some(saved) = crate::settings::SavedWindowBounds::from_gpui(window.window_bounds()) else {
            return;
        };
        let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|id| id.to_string());
        if let Err(e) = crate::settings::save_window_bounds(self.settings_path(), saved, display) {
            crate::log(&format!("save window bounds failed: {e}"));
        }
    }

    pub(crate) fn open_quit_prompt(&mut self, prompt: QuitPrompt, window: &mut Window, cx: &mut Context<Self>) {
        self.desktop.restore_hidden_window();
        if !self.desktop.dry_run && !crate::appshell::scripted() {
            window.activate_window();
        }
        self.close_settings(window, cx);
        self.before_shell_modal_open(true, window, cx);
        self.disk.closing = true;
        self.disk.quit_prompt = Some(prompt);
        self.sync_shell_modal_open(cx);
        self.message = None;
        self.dialog_focus.open_focus(window, cx);
        cx.notify();
    }

    pub(crate) fn answer_quit_prompt(
        &mut self,
        choice: QuitChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.disk.quit_prompt.take() else { return };
        self.dialog_focus.close();
        match choice {
            QuitChoice::Cancel => {
                self.disk.closing = false;
                self.disk.quit_after_close = false;
                self.finish_shell_modal_close(window, cx);
                cx.notify();
            }
            // The question before was about the notes alone.
            QuitChoice::Quit if prompt != QuitPrompt::AccessNotInForce && !crate::ai_settings::access_in_force() => {
                self.open_quit_prompt(QuitPrompt::AccessNotInForce, window, cx);
            }
            QuitChoice::Quit => {
                self.sync_shell_modal_open(cx);
                self.save_window_bounds(window, cx);
                self.disk.closing = true;
                self.finish_window_close(window, cx);
            }
        }
    }

    pub(crate) fn build_quit_dialog(&self, prompt: &QuitPrompt, cx: &Context<Self>) -> ModalDialog {
        let spec = quit_prompt_spec(prompt);
        let cancel_shell = cx.weak_entity();
        let quit_shell = cx.weak_entity();
        let confirm_id = if spec.danger { "quit-force" } else { "quit-keep-drafts" };
        let confirm_tone = if spec.danger { ButtonTone::Danger } else { ButtonTone::Primary };
        ModalDialog {
            title: spec.title.into(),
            message: spec.message.into(),
            buttons: vec![
                DialogButton {
                    id: "quit-cancel".into(),
                    label: spec.cancel_label.into(),
                    tone: ButtonTone::Secondary,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = cancel_shell.update(cx, |s, cx| {
                            s.answer_quit_prompt(QuitChoice::Cancel, window, cx);
                        });
                    }),
                },
                DialogButton {
                    id: confirm_id.into(),
                    label: spec.confirm_label.into(),
                    tone: confirm_tone,
                    on_press: std::rc::Rc::new(move |window, cx| {
                        let _ = quit_shell.update(cx, |s, cx| {
                            s.answer_quit_prompt(QuitChoice::Quit, window, cx);
                        });
                    }),
                },
            ],
            default_ix: 0,
            cancel_ix: 0,
        }
    }
}

pub(crate) fn should_restore_session(
    s: &Session,
    roots: &[PathBuf],
    has_tree_root: impl Fn(&Path) -> bool,
) -> bool {
    let has_restorable = s.tabs.iter().any(|t| {
        t.draft.is_some()
            || t.file_draft.is_some()
            || if t.generated {
                roots.is_empty() || has_tree_root(&t.path)
            } else {
                !t.path.as_os_str().is_empty()
            }
    });
    has_restorable
        || (!roots.is_empty()
            && s.root
                .as_ref()
                .is_some_and(|r| roots.iter().any(|root| same_path(r, root))))
}

/// Script steps (`script.rs`): `session-save`, `session-restore`, `session-state`,
/// `session-start`, `session-save-cap`, `session-over-cap`.
#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "session-save"
        | "session-restore"
        | "session-state"
        | "session-start"
        | "session-boot"
        | "session-boot-bench"
        | "session-lazy-state"
        | "session-save-cap"
        | "session-over-cap" => Some(script_step(&handle.0, cmd, arg, cx)),
        _ => None,
    }
}

#[cfg(feature = "shot")]
fn script_step(shell: &gpui::WindowHandle<Shell>, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    match cmd {
        "session-save" => shell
            .update(cx, |s, _, cx| {
                s.disk.session_written.clear();
                s.save_session_now(cx).map(|w| if w { "written".to_string() } else { "no library".to_string() })
            })
            .map_err(|e| e.to_string())?,
        "session-restore" => {
            let s = Session::load(&session_path()).ok_or("no session file")?;
            shell.update(cx, |shell, window, cx| shell.restore_session(&s, window, cx)).map_err(|e| e.to_string())
        }
        "session-state" => shell
            .read(cx)
            .map(|s| match s.capture_session(cx) {
                Some(s) => s.encode().trim_end().replace('\n', " | "),
                None => "no library".into(),
            })
            .map_err(|e| e.to_string()),
        "session-start" => shell
            .update(cx, |shell, window, cx| {
                let s = if arg.trim() == "empty" { None } else { Session::load(&session_path()) };
                let note = s.map(|s| shell.restore_session(&s, window, cx)).unwrap_or_else(|| "empty".into());
                shell.start_session_autosave(cx);
                note
            })
            .map_err(|e| e.to_string()),
        "session-boot" => {
            let incoming: Vec<PathBuf> = arg
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            shell
                .update(cx, |shell, window, cx| {
                    shell.start_session(Session::load(&session_path()), incoming, window, cx);
                    let dirty = shell.tabs.iter().filter(|t| t.dirty).count();
                    format!(
                        "tabs={} active={:?} dirty={dirty}",
                        shell.tabs.len(),
                        shell.active_path().and_then(|p| p.file_name())
                    )
                })
                .map_err(|e| e.to_string())
        }
        "session-boot-bench" => {
            let incoming: Vec<PathBuf> = arg
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            let t0 = std::time::Instant::now();
            let (total, loaded, lazy) = shell
                .update(cx, |shell, window, cx| {
                    shell.start_session(Session::load(&session_path()), incoming, window, cx);
                    let total = shell.tabs.len();
                    let loaded = shell.tabs.iter().filter(|t| t.editor().is_some()).count();
                    let lazy = shell.tabs.iter().filter(|t| t.is_lazy()).count();
                    (total, loaded, lazy)
                })
                .map_err(|e| e.to_string())?;
            let restore_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t_draw = std::time::Instant::now();
            let any: gpui::AnyWindowHandle = (*shell).into();
            any.update(cx, |_, w, cx| {
                w.refresh();
                let tok = w.draw(cx);
                tok.clear(cx);
            })
            .map_err(|e| e.to_string())?;
            let draw_ms = t_draw.elapsed().as_secs_f64() * 1000.0;
            let total_ms = restore_ms + draw_ms;
            Ok(format!(
                "restore_ms={restore_ms:.2} draw_ms={draw_ms:.2} total_ms={total_ms:.2} total={total} loaded={loaded} lazy={lazy}"
            ))
        }
        "session-lazy-state" => shell
            .read(cx)
            .map(|s| {
                let total = s.tabs.len();
                let loaded = s.tabs.iter().filter(|t| t.editor().is_some()).count();
                let lazy = s.tabs.iter().filter(|t| t.is_lazy()).count();
                let active = s.active.map_or_else(|| "-".into(), |i| i.to_string());
                let active_loaded = s.active_tab().is_some_and(|t| t.editor().is_some());
                format!(
                    "total={total} loaded={loaded} lazy={lazy} active={active} active_loaded={active_loaded}"
                )
            })
            .map_err(|e| e.to_string()),
        "session-save-cap" => {
            let max_bytes: usize = arg.trim().parse().map_err(|_| format!("invalid cap {arg:?}"))?;
            shell
                .update(cx, |s, _, cx| {
                    s.disk.session_written.clear();
                    let res = s.save_session_with_cap(max_bytes, cx);
                    cx.notify();
                    res.map(|w| if w { "written".to_string() } else { "no library".to_string() })
                })
                .map_err(|e| e.to_string())?
        }
        "session-over-cap" => shell
            .read(cx)
            .map(|s| {
                let names: Vec<String> = s
                    .tabs
                    .iter()
                    .filter(|t| t.editor_id().is_some_and(|id| s.disk.draft_over_cap.contains(&id)))
                    .map(|t| t.path.file_name().unwrap_or_default().to_string_lossy().into_owned())
                    .collect();
                format!("count={} names={}", names.len(), names.join(","))
            })
            .map_err(|e| e.to_string()),
        _ => Err(format!("unknown step {cmd:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "shot")]
    use marklore_core::treeops::CaseTwins;

    #[cfg(feature = "shot")]
    #[test]
    fn keeping_a_temporary_window_puts_the_saved_tabs_in_front() {
        let mut cx = gpui::TestAppContext::single();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: gpui::px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let dir = std::env::temp_dir().join(format!("marklore-keep-window-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved: Vec<PathBuf> = ["a.md", "b.md"].iter().map(|n| dir.join(n)).collect();
        for p in &saved {
            std::fs::write(p, "text\n").unwrap();
        }
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(window, cx);
                let own = s.active_tab().unwrap().id;
                let tab = |p: &PathBuf| TabState {
                    path: p.clone(),
                    mode: Mode::Read,
                    block: 0,
                    offset_y: 0.0,
                    caret: None,
                    source_top: None,
                    folds: vec![],
                    details: None,
                    generated: false,
                    group_id: None,
                    draft: None,
                    file_draft: None,
                };
                s.disk.kept_session = Some(Session {
                    active_ix: Some(0),
                    tabs: saved.iter().map(tab).collect(),
                    ..Session::default()
                });
                s.keep_window(window, cx);
                assert!(s.disk.kept_session.is_none());
                assert!(s.disk.session_written.is_empty());
                let front: Vec<_> = s.tabs.iter().take(2).map(|t| t.path.clone()).collect();
                assert_eq!(front, saved);
                assert_eq!(s.tabs.last().unwrap().id, own);
                assert_eq!(s.active_tab().unwrap().id, own);
            });
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_restored_note_with_the_split_on_opens_both_panes_at_the_saved_place() {
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        crate::settings::set(crate::settings::Settings { edit_split: true, ..crate::settings::current() });
        let text: String = (0..200).map(|i| format!("Paragraph {i}\n\n")).collect();
        let saved_at = text.find("Paragraph 120\n").unwrap();
        shell
            .update(&mut cx, |s, window, cx| {
                let path = PathBuf::from("a.md");
                let ed = crate::editor::state_tests::test_editor(path.clone(), &text, cx);
                s.insert_tab(path.clone(), ed.clone(), false, cx);
                let t = TabState {
                    path,
                    mode: Mode::Edit,
                    block: 120,
                    offset_y: 0.0,
                    caret: None,
                    source_top: None,
                    folds: vec![],
                    details: None,
                    generated: false,
                    group_id: None,
                    draft: None,
                    file_draft: None,
                };
                apply_tab(&ed, &t, window, cx);
                let e = ed.read(cx);
                assert!(e.is_split_shown());
                assert_eq!(e.list.logical_scroll_top().item_ix, 120);
                let src = e.modes.source.clone().unwrap();
                assert_eq!(src.read(cx).top_offset(), saved_at);
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_index_page_tab_goes_by_its_folder_before_and_after_it_loads() {
        let dir = std::env::temp_dir().join(format!("marklore-index-tab-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths: Vec<PathBuf> = ["titled/_目录.md", "untitled/SUMMARY.md", "titled/a.md"].iter().map(|n| dir.join(n)).collect();
        for (p, text) in paths.iter().zip(["# Own heading\n\n- [A](a.md)\n", "- [A](a.md)\n", "# A title\n"]) {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let mut cx = gpui::TestAppContext::single();
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        let names = |vcx: &mut gpui::VisualTestContext| -> Vec<String> {
            vcx.update(|_, cx| shell.read(cx).tabs.iter().take(3).map(crate::tabbar_ext::tab_display_name).collect())
        };
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(window, cx);
                let tab = |p: &PathBuf| TabState { path: p.clone(), folds: vec![], ..sample().tabs.remove(0) };
                let tabs = paths.iter().map(tab).map(|t| TabState { group_id: None, caret: None, block: 0, ..t }).collect();
                s.disk.kept_session = Some(Session { active_ix: Some(2), tabs, ..Session::default() });
                s.keep_window(window, cx);
            });
        });
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.tabs[..2].iter().all(|t| t.is_lazy()));
            assert_eq!(s.tabs[..3].iter().map(|t| t.is_index_page()).collect::<Vec<_>>(), [true, true, false]);
        });
        assert_eq!(names(vcx), ["Own heading", "untitled", "a.md"]);

        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                for ix in 0..3 {
                    s.hydrate_tab(ix, window, cx).unwrap();
                }
            });
        });
        assert_eq!(names(vcx), ["Own heading", "untitled", "a.md"]);

        // The name follows the heading while the page is edited.
        for (text, name) in [("# Renamed\n\n- [A](a.md)\n", "Renamed"), ("- [A](a.md)\n", "titled")] {
            vcx.update(|_, cx| {
                let ed = shell.read(cx).tabs[0].editor().unwrap().clone();
                ed.update(cx, |e, cx| {
                    e.replace_text_in_memory(text.to_string(), cx);
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            assert_eq!(names(vcx)[0], name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn lazy_summary_reads_its_own_heading_even_when_dir_index_exists() {
        let dir = std::env::temp_dir().join(format!("marklore-summary-coexist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("both");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("_目录.md"), "# Dir Heading\n\n- [A](a.md)\n").unwrap();
        let summary = folder.join("SUMMARY.md");
        std::fs::write(&summary, "# Summary Heading\n\n- [A](a.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        let ix = vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let clean = TabState {
                    path: summary.clone(),
                    folds: vec![],
                    group_id: None,
                    caret: None,
                    block: 0,
                    file_draft: None,
                    ..sample().tabs.remove(0)
                };
                let drafted = TabState {
                    file_draft: Some(FileDraftState {
                        text: "# Draft Heading\n".into(),
                        base: "# Summary Heading\n".into(),
                    }),
                    ..clean.clone()
                };
                let tab = s.make_lazy_tab(summary.clone(), drafted, cx);
                assert_eq!(crate::tabbar_ext::tab_display_name(&tab), "Draft Heading");
                let tab = s.make_lazy_tab(summary.clone(), clean, cx);
                assert_eq!(crate::tabbar_ext::tab_display_name(&tab), "Summary Heading");
                s.tabs.push(tab);
                s.tabs.len() - 1
            })
        });
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert!(s.tabs[ix].is_lazy());
                s.hydrate_tab(ix, window, cx).unwrap();
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[ix]), "Summary Heading");
            });
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn lazy_index_tabs_follow_the_disk_and_a_shared_name_shows_the_path() {
        use crate::watch::{Action, Batch, Change};
        let dir = std::env::temp_dir().join(format!("marklore-lazy-index-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("both");
        std::fs::create_dir_all(&folder).unwrap();
        let paths = [folder.join("_目录.md"), folder.join("SUMMARY.md")];
        std::fs::write(&paths[0], "# Dir\n").unwrap();
        std::fs::write(&paths[1], "# Summary\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        let first = vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let first = s.tabs.len();
                for path in &paths {
                    let state = TabState {
                        path: path.clone(),
                        folds: vec![],
                        group_id: None,
                        caret: None,
                        block: 0,
                        file_draft: None,
                        ..sample().tabs.remove(0)
                    };
                    let tab = s.make_lazy_tab(path.clone(), state, cx);
                    s.tabs.push(tab);
                }
                first
            })
        });
        let prompts = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| [0, 1].map(|i| shell.read(cx).close_prompt_message(first + i)))
        };
        assert_eq!(prompts(vcx), ["Dir", "Summary"]);

        // One page changes on disk, then both lose their headings.
        let change = |path: &PathBuf| Change { path: path.clone(), action: Action::Modified };
        std::fs::write(&paths[1], "# Changed\n").unwrap();
        let batch = Batch { changes: vec![change(&paths[1])], ..Batch::default() };
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.on_disk_batch(batch, window, cx)));
        vcx.run_until_parked();
        assert_eq!(prompts(vcx), ["Dir", "Changed"]);
        for path in &paths {
            std::fs::write(path, "- [A](a.md)\n").unwrap();
        }
        let batch = Batch { rescan: true, ..Batch::default() };
        vcx.update(|window, cx| shell.update(cx, |s, cx| s.on_disk_batch(batch, window, cx)));
        vcx.run_until_parked();
        assert_eq!(prompts(vcx), paths.each_ref().map(|p| format!("both\n{}", crate::ai_settings::plain(p))));
        vcx.update(|_, cx| {
            shell.update(cx, |s, _| {
                assert!(s.tabs[first..].iter().all(|t| t.is_lazy()));
            });
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn index_tab_updates_window_title_close_prompt_heading_cache_and_renames() {
        let dir = std::env::temp_dir().join(format!("marklore-index-tab-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let titled = dir.join("titled");
        let other = dir.join("other");
        let old_dir = dir.join("old-dir");
        std::fs::create_dir_all(&titled).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(&old_dir).unwrap();
        let note_path = titled.join("note.md");
        let idx_path = titled.join("_目录.md");
        let other_idx = other.join("_目录.md");
        let old_idx = old_dir.join("_目录.md");
        std::fs::write(&note_path, "# Guide\n").unwrap();
        std::fs::write(&other_idx, "# Own heading\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&old_idx, "- [A](a.md)\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings_path, window, cx)
        });
        let base_tab = |p: &PathBuf| TabState {
            path: p.clone(),
            folds: vec![],
            group_id: None,
            caret: None,
            block: 0,
            file_draft: None,
            ..sample().tabs.remove(0)
        };
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(window, cx);
                s.disk.kept_session = Some(Session {
                    active_ix: Some(0),
                    tabs: vec![base_tab(&note_path), base_tab(&other_idx), base_tab(&old_idx)],
                    ..Session::default()
                });
                s.keep_window(window, cx);

                // Lazy renames: note -> index, index -> note, and headingless folder rename.
                let plain_path = other.join("plain.md");
                let new_dir = dir.join("new-dir");
                let new_dir_idx = new_dir.join("_目录.md");
                std::fs::rename(&note_path, &idx_path).unwrap();
                std::fs::rename(&other_idx, &plain_path).unwrap();
                std::fs::rename(&old_dir, &new_dir).unwrap();
                let moves = vec![
                    (note_path.to_string_lossy().into_owned(), idx_path.to_string_lossy().into_owned()),
                    (other_idx.to_string_lossy().into_owned(), plain_path.to_string_lossy().into_owned()),
                    (old_dir.to_string_lossy().into_owned(), new_dir.to_string_lossy().into_owned()),
                ];
                crate::treedialogs::remap_tabs_for_moves(s, &moves, &CaseTwins::read(moves.iter().map(|(from, _)| from)), &Default::default(), cx);
                assert_eq!(s.tabs[0].path, idx_path);
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[0]), "Guide");
                assert_eq!(s.tabs[1].path, plain_path);
                assert!(s.tabs[1].index_heading.is_none());
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[1]), "plain.md");
                assert_eq!(s.tabs[2].path, new_dir_idx);
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[2]), "new-dir");
            });
        });

        // Hydrate tab 0 (now titled/_目录.md with "# Guide") and activate it.
        vcx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.hydrate_tab(0, window, cx).unwrap();
                s.activate(0, window, cx);
                s.sync_window_title(window);
                assert_eq!(s.win_chrome.last_title, "Guide — Marklore");
                assert_eq!(s.close_prompt_message(0), "Guide");

                // Heading cache skips re-extraction when doc_rev is unchanged.
                let ed = s.tabs[0].editor().unwrap().clone();
                let rev = ed.read(cx).doc_rev();
                assert_eq!(s.tabs[0].index_heading_rev, Some(rev));
                s.tabs[0].index_heading = Some("cached".into());
                assert!(!s.tabs[0].sync_index_heading(cx));
                assert_eq!(s.tabs[0].index_heading.as_deref(), Some("cached"));
                // Explicit invalidation refreshes at the same doc_rev.
                s.tabs[0].invalidate_index_heading();
                assert!(s.tabs[0].sync_index_heading(cx));
                assert_eq!(s.tabs[0].index_heading.as_deref(), Some("Guide"));
                assert_eq!(s.tabs[0].index_heading_rev, Some(rev));
            });
        });

        // Editor notify without changing doc_rev keeps the cached heading.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.tabs[0].index_heading = Some("cached".into());
                let ed = s.tabs[0].editor().unwrap().clone();
                ed.update(cx, |_, cx| cx.notify());
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).tabs[0].index_heading.as_deref(), Some("cached"));
        });

        // Editing the document bumps doc_rev and updates heading, window title, and close prompt.
        for (text, expected_name, expected_title) in [
            ("# Renamed\n\n- [A](a.md)\n", "Renamed", "● Renamed — Marklore"),
            ("- [A](a.md)\n", "titled", "● titled — Marklore"),
        ] {
            vcx.update(|_, cx| {
                let ed = shell.read(cx).tabs[0].editor().unwrap().clone();
                ed.update(cx, |e, cx| {
                    e.replace_text_in_memory(text.to_string(), cx);
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                shell.update(cx, |s, _| {
                    s.sync_window_title(window);
                    assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[0]), expected_name);
                    assert_eq!(s.win_chrome.last_title, expected_title);
                    assert_eq!(s.close_prompt_message(0), expected_name);
                });
            });
        }

        // Hydrated renames: index -> note, note -> index, and folder rename.
        vcx.update(|_, cx| {
            let ed = shell.read(cx).tabs[0].editor().unwrap().clone();
            ed.update(cx, |e, cx| {
                e.replace_text_in_memory("# Live Guide\n".into(), cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let moved = titled.join("moved.md");
                let to_plain = vec![(idx_path.to_string_lossy().into_owned(), moved.to_string_lossy().into_owned())];
                crate::treedialogs::remap_tabs_for_moves(s, &to_plain, &CaseTwins::read(to_plain.iter().map(|(from, _)| from)), &Default::default(), cx);
                assert!(s.tabs[0].index_heading.is_none());
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[0]), "moved.md");

                let to_idx = vec![(moved.to_string_lossy().into_owned(), idx_path.to_string_lossy().into_owned())];
                crate::treedialogs::remap_tabs_for_moves(s, &to_idx, &CaseTwins::read(to_idx.iter().map(|(from, _)| from)), &Default::default(), cx);
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[0]), "Live Guide");

                // Rename folder containing a headingless hydrated index page.
                let ed = s.tabs[0].editor().unwrap().clone();
                ed.update(cx, |e, cx| e.replace_text_in_memory("- [A](a.md)\n".into(), cx));
                let final_dir = dir.join("final-dir");
                let rename_dir = vec![(titled.to_string_lossy().into_owned(), final_dir.to_string_lossy().into_owned())];
                crate::treedialogs::remap_tabs_for_moves(s, &rename_dir, &CaseTwins::read(rename_dir.iter().map(|(from, _)| from)), &Default::default(), cx);
                assert_eq!(s.tabs[0].path, final_dir.join("_目录.md"));
                assert_eq!(crate::tabbar_ext::tab_display_name(&s.tabs[0]), "final-dir");
            });
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sample() -> Session {
        Session {
            root: Some(PathBuf::from(r"\\?\D:\lib\笔记 库")),
            active: Some(PathBuf::from(r"\\?\D:\lib\笔记 库\b.md")),
            active_ix: None,
            groups: vec![TabGroup {
                id: "g-1".into(),
                name: "研读\t组%".into(),
                color: GroupColor::Amber,
                collapsed: true,
            }],
            tabs: vec![
                TabState {
                    path: PathBuf::from(r"\\?\D:\lib\笔记 库\a.md"),
                    mode: Mode::Read,
                    block: 12,
                    offset_y: 34.5,
                    caret: Some((TextPath { block: 3, steps: vec![Step::List(1, 0), Step::Quote(2), Step::Details(0)], cell: Some((1, 2)) }, 17)),
                    source_top: None,
                    folds: vec!["intro".into(), "odd\tid\\x%41%".into()],
                    details: None,
                    generated: false,
                    group_id: Some("g-1".into()),
                    draft: None,
                    file_draft: None,
                },
                TabState {
                    path: PathBuf::from(r"\\?\D:\lib\笔记 库\b.md"),
                    mode: Mode::Source,
                    block: 0,
                    offset_y: 0.0,
                    caret: None,
                    source_top: Some(4096),
                    folds: vec![],
                    details: None,
                    generated: false,
                    group_id: None,
                    draft: None,
                    file_draft: None,
                },
            ],
            unlisted_open: vec![PathBuf::from(r"\\?\D:\lib\笔记 库\课程")],
            focus_folder: Some(PathBuf::from(r"\\?\D:\lib\笔记 库\课程")),
            diagram_sizes: vec![(0x0123_4567_89ab_cdef, 42, 220.5, 64.25)],
        }
    }

    #[test]
    fn groups_round_trip_and_handle_legacy_and_damaged_lines() {
        let mut text = format!("{HEADER}\n");
        text.push_str("group\tg-1\t工作\tblue\t1\n");
        text.push_str("group\tg-bad\t坏行\tred\tmaybe\n");
        text.push_str("tab\ta.md\tread\t0\t0.0\t-\t-\t\tg-1\n");
        text.push_str("tab\tlegacy.md\tread\t0\t0.0\t-\t-\t\n");
        let s = Session::decode(&text).unwrap();
        assert_eq!(s.groups.len(), 1);
        assert_eq!(s.groups[0].name, "工作");
        assert_eq!(s.groups[0].color, GroupColor::Blue);
        assert!(s.groups[0].collapsed);
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[0].group_id.as_deref(), Some("g-1"));
        assert_eq!(s.tabs[1].group_id, None);
    }

    #[test]
    fn session_round_trips() {
        let s = sample();
        assert_eq!(Session::decode(&s.encode()), Some(s.clone()));
        let path = std::env::temp_dir().join(format!("marklore-session-test-{}.session", std::process::id()));
        s.save(&path).unwrap();
        assert_eq!(Session::load(&path), Some(s));
        let _ = std::fs::remove_file(&path);
        assert_eq!(Session::decode(&Session::default().encode()), Some(Session::default()));
    }

    #[test]
    fn damaged_sessions_lose_only_what_is_damaged() {
        assert_eq!(Session::decode(""), None);
        assert_eq!(Session::decode("something else\nroot\tx"), None);
        let mut text = sample().encode();
        text.push_str("tab\tbroken\n");
        text.push_str("tab\tc.md\tnomode\t1\t0.0\t-\t-\t\n");
        text.push_str("tab\td.md\tedit\t1\t0.0\tgarbage\tx\t\n");
        let s = Session::decode(&text).unwrap();
        assert_eq!(s.tabs.len(), 3);
        assert_eq!(s.tabs[2].path, PathBuf::from("d.md"));
        assert_eq!((s.tabs[2].caret.clone(), s.tabs[2].source_top), (None, None));
    }

    #[test]
    fn carets_encode_every_kind_of_step() {
        let p = TextPath { block: 7, steps: vec![Step::Quote(0), Step::List(2, 1)], cell: None };
        assert_eq!(encode_caret(&p, 5), "7/Q0/L2,1#5");
        assert_eq!(decode_caret("7/Q0/L2,1#5"), Some((p, 5)));
        assert_eq!(decode_caret("0#0"), Some((TextPath::top(0), 0)));
        assert_eq!(decode_caret("1/X2#0"), None);
        assert_eq!(decode_caret("1"), None);
    }

    #[test]
    fn at_most_a_hundred_tabs_come_back() {
        let mut s = sample();
        let t = s.tabs[1].clone();
        s.tabs = vec![t; 150];
        assert_eq!(Session::decode(&s.encode()).unwrap().tabs.len(), MAX_TABS);
    }

    #[test]
    fn diagram_sizes_round_trip_and_skip_damaged_lines() {
        let mut text = sample().encode();
        text.push_str("diagram\tnot-hex\t10\t100\t50\n");
        text.push_str("diagram\t0000000000000001\t10\tNaN\t50\n");
        text.push_str("diagram\t0000000000000002\t10\t0\t50\n");
        text.push_str("diagram\t0000000000000003\t10\t120\t-5\n");
        text.push_str("diagram\t0000000000000004\t15\t300\t88.5\n");
        let decoded = Session::decode(&text).unwrap();
        assert_eq!(
            decoded.diagram_sizes,
            vec![
                (0x0123_4567_89ab_cdef, 42, 220.5, 64.25),
                (4, 15, 300.0, 88.5),
            ]
        );
    }

    #[test]
    fn dirty_untitled_draft_round_trips_in_place_and_keeps_prev_build_compat() {
        let mut s = sample();
        let draft_tab = TabState {
            path: PathBuf::from("未命名.md"),
            mode: Mode::Edit,
            block: 0,
            offset_y: 12.5,
            caret: Some((TextPath::top(0), 5)),
            source_top: None,
            folds: vec![],
            details: None,
            generated: false,
            group_id: None,
            draft: Some(DraftState {
                title: "未命名.md".into(),
                text: "第一行\t制表符%10\n第二行\n".into(),
                base: "---\ntitle: 草稿\n---\n".into(),
            }),
            file_draft: None,
        };
        s.tabs.insert(1, draft_tab);
        s.active_ix = Some(1);
        let encoded = s.encode();
        assert_eq!(Session::decode(&encoded), Some(s.clone()));
        // Previous build ignores unknown record tags (`active_ix`, `draft`).
        let prev_view: String = encoded
            .lines()
            .filter(|l| !l.starts_with("active_ix\t") && !l.starts_with("draft\t"))
            .collect::<Vec<_>>()
            .join("\n");
        let prev_decoded = Session::decode(&prev_view).unwrap();
        assert_eq!(prev_decoded.root, s.root);
        assert_eq!(prev_decoded.active, s.active);
        assert_eq!(prev_decoded.groups, s.groups);
        assert_eq!(prev_decoded.tabs, vec![sample().tabs[0].clone(), sample().tabs[1].clone()]);
    }

    #[test]
    fn damaged_draft_line_is_skipped_without_affecting_other_tabs() {
        let mut text = sample().encode();
        text.push_str("draft\t未命名.md\tnomode\t0\t0.0\t-\t-\t\t\thello\t\n");
        text.push_str("draft\tbroken\n");
        let decoded = Session::decode(&text).unwrap();
        assert_eq!(decoded.tabs.len(), 2);
    }

    #[test]
    fn existing_file_draft_round_trips_and_keeps_compat() {
        let mut s = sample();
        s.tabs[0].file_draft = Some(FileDraftState {
            text: "已修改\t内容\n第二行\n".into(),
            base: "原始内容\n".into(),
        });
        let encoded = s.encode();
        assert_eq!(Session::decode(&encoded), Some(s.clone()));
        let stripped: String = encoded
            .lines()
            .filter(|l| !l.starts_with("tab_draft\t"))
            .collect::<Vec<_>>()
            .join("\n");
        let prev = Session::decode(&stripped).unwrap();
        assert_eq!(prev.tabs[0].file_draft, None);
        assert_eq!(prev.tabs[0].path, s.tabs[0].path);

        let mut damaged = sample().encode();
        damaged.push_str("tab_draft\tonly-one-col\n");
        let decoded = Session::decode(&damaged).unwrap();
        assert_eq!(decoded.tabs[1].file_draft, None);
    }

    #[test]
    fn escaped_len_matches_escape_output() {
        for s in ["", "plain ascii", "中文\t制表%10\n换行\r回车\u{1f}sep", "%%%\t\n"] {
            assert_eq!(escaped_len(s), escape(s).len(), "for {s:?}");
        }
    }

    #[test]
    fn details_and_generated_tabs_round_trip_and_skip_damaged() {
        let mut s = sample();
        s.tabs[0].details = Some(vec![0, 2]);
        s.tabs[1].details = Some(Vec::new());
        s.tabs.push(TabState {
            path: PathBuf::from(r"\\?\D:\lib\笔记 库"),
            mode: Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: vec!["+folder:sub".into(), "folder:other".into()],
            details: None,
            generated: true,
            group_id: Some("g-1".into()),
            draft: None,
            file_draft: None,
        });
        let encoded = s.encode();
        let decoded_rt = Session::decode(&encoded).unwrap();
        assert_eq!(decoded_rt, s);
        assert_eq!(
            crate::indexview::normalize_legacy_generated_folds(&decoded_rt.tabs[2].folds),
            vec!["+ix:sub", "ix:other"]
        );

        let stripped: String = encoded
            .lines()
            .filter(|l| !l.starts_with("tab_details\t") && !l.starts_with("generated\t"))
            .collect::<Vec<_>>()
            .join("\n");
        let prev = Session::decode(&stripped).unwrap();
        assert_eq!(prev.tabs.len(), 2);
        assert_eq!(prev.tabs[0].details, None);
        assert_eq!(prev.tabs[1].details, None);

        let mut damaged = sample().encode();
        damaged.push_str("tab_details\tnot-a-number\n");
        let decoded = Session::decode(&damaged).unwrap();
        assert_eq!(decoded.tabs[1].details, None);
    }

    #[test]
    fn generated_scroll_round_trips_keeps_compat_and_skips_damaged() {
        let mut s = sample();
        s.tabs.push(TabState {
            path: PathBuf::from(r"\\?\D:\lib\gen"),
            mode: Mode::Read,
            block: 42,
            offset_y: 17.5,
            caret: None,
            source_top: None,
            folds: vec!["ix:sub".into()],
            details: None,
            generated: true,
            group_id: None,
            draft: None,
            file_draft: None,
        });
        let encoded = s.encode();
        assert!(encoded.contains("generated_scroll\t42\t17.5\n"));
        assert_eq!(Session::decode(&encoded), Some(s.clone()));

        let legacy: String = encoded
            .lines()
            .filter(|l| !l.starts_with("generated_scroll\t"))
            .collect::<Vec<_>>()
            .join("\n");
        let prev = Session::decode(&legacy).unwrap();
        assert_eq!((prev.tabs[2].block, prev.tabs[2].offset_y), (0, 0.0));

        let mut damaged = encoded.clone();
        damaged.push_str("generated_scroll\tnot-a-num\t5.0\n");
        damaged.push_str("generated_scroll\t10\tNaN\n");
        let dec = Session::decode(&damaged).unwrap();
        assert_eq!((dec.tabs[2].block, dec.tabs[2].offset_y), (10, 0.0));
    }

    #[test]
    fn source_restore_anchor_keeps_subline_offset_and_falls_back_to_legacy_source_top() {
        let a = source_restore_anchor(32, 21.5, Some(2346), |_| 99);
        assert_eq!(a.block, 32);
        assert_eq!(a.offset_y, 21.5);
        assert_eq!(a.caret_path, None);

        let legacy = source_restore_anchor(0, 0.0, Some(2346), |off| if off == 2346 { 32 } else { 0 });
        assert_eq!(legacy.block, 32);
        assert_eq!(legacy.offset_y, 0.0);

        let top = source_restore_anchor(0, 0.0, None, |_| 99);
        assert_eq!((top.block, top.offset_y), (0, 0.0));
    }

    #[test]
    fn over_cap_session_is_not_written_and_keeps_previous_file() {
        let path = std::env::temp_dir().join(format!("marklore-session-cap-{}.session", std::process::id()));
        let prev = sample();
        prev.save(&path).unwrap();
        let prev_bytes = std::fs::read(&path).unwrap();

        let mut big = sample();
        big.tabs[0].file_draft = Some(FileDraftState {
            text: "x".repeat(4096),
            base: "y".into(),
        });
        let err = big.save_with_cap(&path, 512).unwrap_err();
        assert!(err.to_string().contains("恢复数据过大"), "unexpected err: {err}");
        assert_eq!(std::fs::read(&path).unwrap(), prev_bytes);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn quit_prompt_spec_matches_electron_strings() {
        let dirty = quit_prompt_spec(&QuitPrompt::Dirty);
        assert_eq!(dirty.title, "有未保存的笔记");
        assert_eq!(dirty.message, "恢复草稿已写入本机，下次启动时恢复；原文件不会自动覆盖。");
        assert_eq!(dirty.cancel_label, "取消");
        assert_eq!(dirty.confirm_label, "退出并保留恢复草稿");
        assert!(!dirty.danger);

        let err_dirty = quit_prompt_spec(&QuitPrompt::WriteError { error: "拒绝访问".into(), dirty: true });
        assert_eq!(err_dirty.title, "恢复数据未能写入");
        assert_eq!(err_dirty.message, "拒绝访问\n\n未保存的草稿不会在下次启动时恢复。建议取消，先保存笔记。");
        assert_eq!(err_dirty.cancel_label, "取消");
        assert_eq!(err_dirty.confirm_label, "仍然退出");
        assert!(err_dirty.danger);

        let err_clean = quit_prompt_spec(&QuitPrompt::WriteError { error: "disk full".into(), dirty: false });
        assert_eq!(err_clean.message, "disk full\n\n下次启动时可能无法恢复标签页和阅读位置。");

        let access = quit_prompt_spec(&QuitPrompt::AccessNotInForce);
        assert_eq!(access.title, "新的 AI 读取范围还没有生效");
        assert!(access.message.contains("AI 仍可能按之前的选择读取笔记"));
        assert_eq!((access.cancel_label, access.confirm_label), ("取消", "仍然退出"));
        assert!(access.danger);

        let long = "中".repeat(600);
        assert_eq!(truncate_error(&long, 500).chars().count(), 500);
    }

    #[test]
    fn write_session_capped_fails_on_readonly_target() {
        let path = std::env::temp_dir().join(format!("marklore-session-ro-{}.session", std::process::id()));
        let prev = sample();
        prev.save(&path).unwrap();
        let prev_bytes = std::fs::read(&path).unwrap();

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let mut next = sample();
        next.active_ix = Some(0);
        let res = next.save(&path);

        let mut restore = std::fs::metadata(&path).unwrap().permissions();
        restore.set_readonly(false);
        std::fs::set_permissions(&path, restore).unwrap();

        // On Unix as root or when parent dir allows rename, rename can succeed;
        // verify either an error preserved the old bytes or clean up the temp file.
        if res.is_err() {
            assert_eq!(std::fs::read(&path).unwrap(), prev_bytes);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn no_library_save_clears_stale_session_file() {
        let dir = std::env::temp_dir().join(format!("marklore-session-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.session");

        let mut written = String::new();
        assert!(!persist_captured_session(&path, None, false, MAX_SESSION_BYTES, &mut written).unwrap());
        assert!(!path.exists());

        let stale = Session {
            root: None,
            tabs: vec![TabState {
                path: PathBuf::from("未命名.md"),
                mode: Mode::Edit,
                block: 0,
                offset_y: 0.0,
                caret: None,
                source_top: None,
                folds: vec![],
                details: None,
                generated: false,
                group_id: None,
                draft: Some(DraftState {
                    title: "未命名.md".into(),
                    text: "stale draft\n".into(),
                    base: String::new(),
                }),
                file_draft: None,
            }],
            ..Session::default()
        };
        assert!(persist_captured_session(&path, Some(stale.clone()), false, MAX_SESSION_BYTES, &mut written).unwrap());
        assert_eq!(Session::load(&path), Some(stale));

        assert!(persist_captured_session(&path, None, false, MAX_SESSION_BYTES, &mut written).unwrap());
        assert_eq!(Session::load(&path), Some(Session::default()));
        assert!(!persist_captured_session(&path, None, false, MAX_SESSION_BYTES, &mut written).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn over_cap_tab_preserves_earlier_session_on_disk() {
        let dir = std::env::temp_dir().join(format!("marklore-session-overcap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.session");

        let earlier = sample();
        let mut written = String::new();
        assert!(persist_captured_session(&path, Some(earlier.clone()), false, MAX_SESSION_BYTES, &mut written).unwrap());
        let saved_bytes = std::fs::read(&path).unwrap();
        let written_before = written.clone();

        let mut trimmed = earlier.clone();
        trimmed.tabs.pop();
        let err1 = persist_captured_session(&path, Some(trimmed), true, MAX_SESSION_BYTES, &mut written).unwrap_err();
        assert!(err1.contains("恢复数据过大"), "unexpected err1: {err1}");
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        assert_eq!(written, written_before);

        let err2 = persist_captured_session(&path, None, true, MAX_SESSION_BYTES, &mut written).unwrap_err();
        assert!(err2.contains("恢复数据过大"), "unexpected err2: {err2}");
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
        assert_eq!(written, written_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_with_retry_retries_permission_denied_four_times_with_backoff() {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        rename_with_retry(
            || {
                attempts += 1;
                if attempts < 5 {
                    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                } else {
                    Ok(())
                }
            },
            |d| sleeps.push(d.as_millis() as u64),
        )
        .unwrap();
        assert_eq!(attempts, 5);
        assert_eq!(sleeps, vec![50, 100, 200, 400]);

        let mut fail_attempts = 0usize;
        let mut fail_sleeps = Vec::new();
        let err = rename_with_retry(
            || {
                fail_attempts += 1;
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            },
            |d| fail_sleeps.push(d.as_millis() as u64),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(fail_attempts, 5);
        assert_eq!(fail_sleeps, vec![50, 100, 200, 400]);

        let mut nf_attempts = 0usize;
        let mut nf_sleeps = Vec::new();
        let err = rename_with_retry(
            || {
                nf_attempts += 1;
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            },
            |d| nf_sleeps.push(d.as_millis() as u64),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(nf_attempts, 1);
        assert!(nf_sleeps.is_empty());
    }

    #[test]
    fn should_restore_session_keeps_untitled_draft_when_library_root_changes() {
        let mut s = Session {
            root: Some(PathBuf::from(r"D:\old-lib")),
            tabs: vec![TabState {
                path: PathBuf::from("未命名.md"),
                mode: Mode::Edit,
                block: 0,
                offset_y: 0.0,
                caret: None,
                source_top: None,
                folds: vec![],
                details: None,
                generated: false,
                group_id: None,
                draft: Some(DraftState {
                    title: "未命名.md".into(),
                    text: "unsaved\n".into(),
                    base: String::new(),
                }),
                file_draft: None,
            }],
            ..Session::default()
        };
        assert!(should_restore_session(&s, &[], |_| false));
        assert!(should_restore_session(
            &s,
            &[PathBuf::from(r"D:\new-lib")],
            |_| false,
        ));

        // Clean note from another library still restores as an open file tab,
        // while an empty session from another library does not restore.
        s.tabs[0].draft = None;
        s.tabs[0].path = PathBuf::from(r"D:\old-lib\a.md");
        assert!(should_restore_session(&s, &[], |_| false));
        assert!(should_restore_session(
            &s,
            &[PathBuf::from(r"D:\new-lib")],
            |_| false,
        ));
        s.tabs.clear();
        assert!(!should_restore_session(&s, &[], |_| false));
        assert!(!should_restore_session(
            &s,
            &[PathBuf::from(r"D:\new-lib")],
            |_| false,
        ));
    }

    #[test]
    fn outside_library_clean_tabs_persist_and_restore() {
        assert!(should_persist_tab(false, false, false));
        assert!(!should_persist_tab(true, false, false));
        assert!(should_persist_tab(true, true, false));
        assert!(should_persist_tab(false, false, true));

        let session = Session {
            tabs: vec![TabState {
                path: PathBuf::from(r"D:\outside\clean.md"),
                mode: Mode::Read,
                block: 0,
                offset_y: 0.0,
                caret: None,
                source_top: None,
                folds: vec![],
                details: None,
                generated: false,
                group_id: None,
                draft: None,
                file_draft: None,
            }],
            ..Session::default()
        };
        assert!(should_restore_session(&session, &[], |_| false));
        assert!(should_restore_session(
            &session,
            &[PathBuf::from(r"D:\lib")],
            |_| false,
        ));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_restored_draft_goes_by_the_name_of_its_lost_note() {
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        let gone = std::env::temp_dir().join(format!("marklore-lost-note-{}", std::process::id())).join("Budget.md");
        assert!(!gone.exists());
        let tab = |path: PathBuf| TabState { path, folds: vec![], group_id: None, caret: None, block: 0, ..sample().tabs.remove(0) };
        let untitled = |title: &str| TabState {
            draft: Some(DraftState { title: title.into(), text: "text\n".into(), base: String::new() }),
            ..tab(title.into())
        };
        let lost = TabState {
            file_draft: Some(FileDraftState { text: "edited\n".into(), base: "saved\n".into() }),
            ..tab(gone.clone())
        };
        // `Budget.md` as a second restart finds it, then new notes of either language.
        let tabs = vec![lost.clone(), untitled("Budget.md"), untitled("未命名.md"), untitled("Untitled.md"), untitled("")];
        shell
            .update(&mut cx, |s, window, cx| {
                s.restore_session(&Session { tabs, ..Session::default() }, window, cx);
                let lazy = s.make_lazy_tab(gone.clone(), lost, cx);
                s.tabs.push(lazy);
                let last = s.tabs.len() - 1;
                s.hydrate_tab(last, window, cx).unwrap();
                let shown: Vec<_> = (0..s.tabs.len())
                    .filter(|&ix| s.tabs[ix].untitled)
                    .map(|ix| {
                        let name = crate::tabbar_ext::tab_display_name(&s.tabs[ix]);
                        assert_eq!(s.save_as_request(ix, cx).suggested_name, name);
                        name
                    })
                    .collect();
                assert_eq!(shown, ["Budget.md", "Budget.md", "未命名.md", "未命名.md", "未命名.md", "Budget.md"]);
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn undo_before_the_move_write_finishes_still_saves_the_original_tab_path() {
        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, "settings.json".into(), None, false);
        shell.update(&mut cx, |s, _, cx| {
            let path = PathBuf::from("old.md");
            let ed = crate::editor::state_tests::test_editor(path.clone(), "text\n", cx);
            s.insert_tab(path, ed, false, cx);
            let original = s.capture_session(cx).unwrap().encode();
            s.disk.session_written = original.clone();
            assert!(s.prepare_session_write(MAX_SESSION_BYTES, cx).unwrap().is_none());

            for (from, to) in [("old.md", "new.md"), ("new.md", "old.md")] {
                crate::treedialogs::remap_tabs_for_moves(
                    s, &[(from.into(), to.into())], &CaseTwins::read([from]), &HashSet::new(), cx,
                );
                let plan = s.prepare_session_write(MAX_SESSION_BYTES, cx).unwrap().unwrap();
                assert_eq!(Session::decode(&plan.text).unwrap().tabs[0].path, PathBuf::from(to));
                if to == "old.md" {
                    assert_eq!(plan.text, original);
                }
            }
        }).unwrap();
    }

    #[test]
    fn async_session_write_runs_off_thread_drops_stale_epoch_and_clears_when_empty() {
        let _epoch = SESSION_EPOCH_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("marklore-async-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("marklore-gate.session");

        // Empty session with no prior file on disk does not create a new file.
        let empty_new = plan_session_write(path.clone(), None, false, MAX_SESSION_BYTES, "")
            .unwrap()
            .unwrap();
        assert!(empty_new.only_if_exists);
        let written_missing = std::thread::spawn(move || write_session_guarded(&empty_new, None))
            .join()
            .unwrap()
            .unwrap();
        assert!(!written_missing);
        assert!(!path.exists());

        // Write a session on a worker thread with the current epoch.
        let active = Session {
            root: Some(PathBuf::from(r"D:\lib")),
            ..Session::default()
        };
        let plan1 = plan_session_write(path.clone(), Some(active), false, MAX_SESSION_BYTES, "")
            .unwrap()
            .unwrap();
        let ep1 = SESSION_WRITE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let written1 = std::thread::spawn(move || write_session_guarded(&plan1, Some(ep1)))
            .join()
            .unwrap()
            .unwrap();
        assert!(written1);
        assert_eq!(Session::load(&path).unwrap().root, Some(PathBuf::from(r"D:\lib")));

        // Supersede ep1 with ep2: stale ep1 background write is dropped without overwriting disk.
        let _ep2 = SESSION_WRITE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let stale_session = Session {
            root: Some(PathBuf::from(r"D:\stale")),
            ..Session::default()
        };
        let stale_plan =
            plan_session_write(path.clone(), Some(stale_session), false, MAX_SESSION_BYTES, "")
                .unwrap()
                .unwrap();
        let written_stale =
            std::thread::spawn(move || write_session_guarded(&stale_plan, Some(ep1)))
                .join()
                .unwrap()
                .unwrap();
        assert!(!written_stale);
        assert_eq!(Session::load(&path).unwrap().root, Some(PathBuf::from(r"D:\lib")));

        // Clearing when empty overwrites the existing session file with an empty header.
        let clear_plan = plan_session_write(path.clone(), None, false, MAX_SESSION_BYTES, "")
            .unwrap()
            .unwrap();
        let ep3 = SESSION_WRITE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let written_clear =
            std::thread::spawn(move || write_session_guarded(&clear_plan, Some(ep3)))
                .join()
                .unwrap()
                .unwrap();
        assert!(written_clear);
        let cleared = Session::load(&path).unwrap();
        assert_eq!(cleared, Session::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_lazy_tab_state_preserves_metadata_updates_path_and_group_and_enforces_cap() {
        let mut s = sample();
        s.tabs[0].file_draft = Some(FileDraftState {
            text: "draft body".into(),
            base: "orig body".into(),
        });
        let moved_path = PathBuf::from(r"\\?\D:\lib\笔记 库\moved.md");
        let (captured, over) = capture_lazy_tab_state(
            &s.tabs[0],
            &moved_path,
            false,
            Some("g-2".into()),
            MAX_SESSION_BYTES,
        );
        assert!(!over);
        let captured = captured.expect("captured lazy tab");
        assert_eq!(captured.path, moved_path);
        assert_eq!(captured.group_id.as_deref(), Some("g-2"));
        assert_eq!(captured.block, 12);
        assert_eq!(captured.folds, s.tabs[0].folds);
        assert_eq!(captured.file_draft, s.tabs[0].file_draft);

        // Over-cap file draft drops the draft payload and flags over_cap while keeping the tab.
        let (capped, over_cap) = capture_lazy_tab_state(
            &s.tabs[0],
            &moved_path,
            false,
            None,
            10,
        );
        assert!(over_cap);
        let capped = capped.expect("tab metadata kept when draft exceeds cap");
        assert_eq!(capped.file_draft, None);
        assert_eq!(capped.path, moved_path);

        // Clean untitled lazy tab is not persisted; dirty untitled draft exceeding cap is dropped.
        let clean_untitled = TabState {
            path: PathBuf::from("未命名.md"),
            mode: Mode::Edit,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: vec![],
            details: None,
            generated: false,
            group_id: None,
            draft: Some(DraftState {
                title: "未命名.md".into(),
                text: "same".into(),
                base: "same".into(),
            }),
            file_draft: None,
        };
        assert_eq!(
            capture_lazy_tab_state(&clean_untitled, &clean_untitled.path, true, None, MAX_SESSION_BYTES),
            (None, false)
        );
        let mut dirty_untitled = clean_untitled;
        dirty_untitled.draft = Some(DraftState {
            title: "未命名.md".into(),
            text: "edited text".into(),
            base: String::new(),
        });
        assert_eq!(
            capture_lazy_tab_state(&dirty_untitled, &dirty_untitled.path, true, None, 10),
            (None, true)
        );
    }

    #[test]
    fn lazy_tab_session_round_trip_never_drops_unloaded_tabs() {
        let mut tabs = Vec::new();
        for i in 1..=60 {
            let p = PathBuf::from(format!(r"D:\lib\note-{i:02}.md"));
            let base = TabState {
                path: p.clone(),
                mode: if i % 2 == 0 { Mode::Edit } else { Mode::Read },
                block: i,
                offset_y: 4.0,
                caret: None,
                source_top: None,
                folds: vec![format!("sec-{i}")],
                details: Some(vec![0]),
                generated: false,
                group_id: (i <= 3).then(|| "g-1".to_string()),
                draft: None,
                file_draft: None,
            };
            let (out, over) = capture_lazy_tab_state(&base, &p, false, base.group_id.clone(), MAX_SESSION_BYTES);
            assert!(!over);
            tabs.push(out.unwrap());
        }
        let session = Session {
            root: Some(PathBuf::from(r"D:\lib")),
            active: Some(PathBuf::from(r"D:\lib\note-01.md")),
            active_ix: Some(0),
            groups: vec![TabGroup {
                id: "g-1".into(),
                name: "组".into(),
                color: GroupColor::Blue,
                collapsed: false,
            }],
            tabs,
            ..Session::default()
        };
        let encoded = session.encode();
        let decoded = Session::decode(&encoded).unwrap();
        assert_eq!(decoded.tabs.len(), 60);
        assert_eq!(decoded, session);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn apply_tab_restores_folded_section_and_open_details_estimates() {
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("Preamble paragraph {i}.\n\n"));
        }
        text.push_str("## Folded\n\n");
        let folded_row = 50usize;
        for i in 0..60 {
            text.push_str(&format!("Spacer paragraph {i}.\n\n"));
        }
        text.push_str("## Visible\n\n");
        for i in 0..40 {
            text.push_str(&format!("Visible spacer {i}.\n\n"));
        }
        text.push_str("<details>\n<summary>Details</summary>\n\nBody line 1.\n\nBody line 2.\n\nBody line 3.\n\n</details>\n");
        let dir = std::env::temp_dir().join(format!("marklore-apply-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tab.md");
        std::fs::write(&path, &text).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let s = crate::settings::current();
        let style = crate::initial_text_style(&s);
        let settings_path = dir.join("settings.cfg");
        let p = path.clone();
        let (shell, vcx) = cx.add_window_view(move |w, cx| {
            w.set_scroll_layers(false);
            crate::shell::Shell::new(Some(p), Default::default(), style, "test-tab", s.body_size, settings_path, w, cx)
        });
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().unwrap());
        vcx.update(|w, cx| {
            w.activate_window();
            ed.read(cx).list.pause_idle_measure(true);
        });
        vcx.simulate_resize(gpui::size(gpui::px(1000.0), gpui::px(600.0)));
        vcx.update(|w, cx| w.draw(cx).clear(cx));

        let fold_key = vcx.update(|_, cx| ed.update(cx, |e, _| e.sections().list[0].key.clone()));
        let details_row = vcx.update(|_, cx| ed.read(cx).doc.blocks.len() - 1);
        let (before_50, collapsed_est) = vcx.update(|_, cx| {
            let list = &ed.read(cx).list;
            assert!(!list.is_item_measured(folded_row), "folded row must start unmeasured off-screen");
            assert!(!list.is_item_measured(details_row), "details row must start unmeasured off-screen");
            (
                f32::from(list.item_span(folded_row).expect("before folded row hint").1),
                f32::from(list.item_span(details_row).expect("collapsed details hint").1),
            )
        });
        assert!(before_50 > 10.0, "before folding row {folded_row} must be positive: {before_50}");
        let tab = TabState {
            path,
            mode: Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: vec![fold_key],
            details: Some(vec![0]),
            generated: false,
            group_id: None,
            draft: None,
            file_draft: None,
        };
        vcx.update(|w, cx| {
            shell.update(cx, |_, cx| apply_tab(&ed, &tab, w, cx));
            ed.read(cx).list.pause_idle_measure(true);
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let open_est = vcx.update(|_, cx| {
            let list = &ed.read(cx).list;
            assert!(!list.is_item_measured(folded_row), "folded row must remain unmeasured off-screen");
            assert!(!list.is_item_measured(details_row), "details row must remain unmeasured off-screen");
            assert_eq!(f32::from(list.item_span(folded_row).expect("folded row").1), 0.0);
            f32::from(list.item_span(details_row).expect("open details hint").1)
        });
        assert!(
            open_est > collapsed_est + 20.0,
            "restored open details must grow off-screen estimate: {collapsed_est} -> {open_est}"
        );
        let show = |vcx: &mut gpui::VisualTestContext, item_ix| {
            vcx.update(|_, cx| ed.update(cx, |e, cx| {
                e.list.scroll_to(gpui::ListOffset { item_ix, offset_in_item: gpui::px(0.0) });
                cx.notify();
            }));
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        show(vcx, 40);
        vcx.update(|_, cx| {
            let list = &ed.read(cx).list;
            assert_eq!(list.bounds_for_item(folded_row).unwrap().size.height, gpui::px(0.0));
            assert!(!list.is_item_measured(details_row));
        });
        show(vcx, details_row);
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let open_drawn = vcx.update(|_, cx| {
            let list = &ed.read(cx).list;
            assert!(list.is_item_measured(details_row), "details row must be measured after scrolling in");
            f32::from(list.bounds_for_item(details_row).expect("open details drawn").size.height)
        });
        assert!(
            (open_est - open_drawn).abs() <= 24.0,
            "restored open details: est={open_est} drawn={open_drawn}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
