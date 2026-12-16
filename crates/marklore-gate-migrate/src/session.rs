//! Electron `session.json` and `recent.json` mapped to `marklore-gate.session`,
//! `marklore-gate.recent`, and `marklore-gate.image-dirs`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marklore_core::Document;
use marklore_core::excluded::{excluded_key, is_absolute_path};
use marklore_core::paths::strip_verbatim_prefix;
use serde_json::Value;

const SESSION_HEADER: &str = "marklore-gate session 1";
const RECENT_HEADER: &str = "marklore-gate recent 1";
const MAX_TABS: usize = 100;
const MAX_GROUPS: usize = 100;
const MAX_GROUP_NAME_CHARS: usize = 40;
const MAX_RECENT: usize = 12;
const MAX_IMAGE_DIRS: usize = 100;
const MAX_ROOTS: usize = 10;
const UNTITLED: &str = "未命名.md";
const DEFAULT_GROUP_NAME: &str = "分组";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    pub color: String,
    pub collapsed: bool,
}

#[derive(Clone, Debug)]
pub struct MigratedTab {
    pub orig_id: Option<String>,
    pub orig_path: Option<String>,
    pub path: PathBuf,
    pub mode: &'static str,
    pub block: usize,
    pub source_top: Option<usize>,
    pub folds: Vec<String>,
    pub details: Option<Vec<usize>>,
    pub generated: bool,
    pub group_id: Option<String>,
    pub draft: Option<(String, String, String)>,
    pub file_draft: Option<(String, String)>,
}

#[derive(Default)]
pub struct SessionImport {
    pub roots: Vec<PathBuf>,
    pub active: Option<PathBuf>,
    pub active_ix: Option<usize>,
    pub groups: Vec<TabGroup>,
    pub tabs: Vec<MigratedTab>,
    pub image_dirs: Vec<String>,
    pub dropped_paths: Vec<String>,
    pub skipped_tabs: usize,
    pub draft_count: usize,
}

impl SessionImport {
    pub fn has_session(&self) -> bool {
        !self.roots.is_empty() || !self.tabs.is_empty()
    }

    pub fn encode_session(&self) -> Option<String> {
        if !self.has_session() {
            return None;
        }
        let mut out = format!("{SESSION_HEADER}\n");
        if let Some(root) = self.roots.first() {
            out.push_str(&format!("root\t{}\n", escape(&root.to_string_lossy())));
        }
        if let Some(active) = &self.active {
            out.push_str(&format!("active\t{}\n", escape(&active.to_string_lossy())));
        }
        if let Some(ix) = self.active_ix {
            out.push_str(&format!("active_ix\t{ix}\n"));
        }
        for g in self.groups.iter().take(MAX_GROUPS) {
            out.push_str(&format!(
                "group\t{}\t{}\t{}\t{}\n",
                escape(&g.id),
                escape(&g.name),
                g.color,
                if g.collapsed { 1 } else { 0 }
            ));
        }
        for t in &self.tabs {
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
                continue;
            }
            if let Some((title, text, base)) = &t.draft {
                let gid = t.group_id.as_deref().map(escape).unwrap_or_default();
                out.push_str(&format!(
                    "draft\t{}\t{}\t{}\t0.0\t-\t{source}\t{}\t{gid}\t{}\t{}\n",
                    escape(title),
                    t.mode,
                    t.block,
                    folds.join("\u{1f}"),
                    escape(text),
                    escape(base),
                ));
            } else {
                let gid_suffix = match &t.group_id {
                    Some(gid) => format!("\t{}", escape(gid)),
                    None => String::new(),
                };
                out.push_str(&format!(
                    "tab\t{}\t{}\t{}\t0.0\t-\t{source}\t{}{gid_suffix}\n",
                    escape(&t.path.to_string_lossy()),
                    t.mode,
                    t.block,
                    folds.join("\u{1f}"),
                ));
                if let Some((text, base)) = &t.file_draft {
                    out.push_str(&format!("tab_draft\t{}\t{}\n", escape(text), escape(base)));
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
        Some(out)
    }

    pub fn encode_image_dirs(&self) -> Option<String> {
        if self.image_dirs.is_empty() {
            return None;
        }
        Some(self.image_dirs.join("\n"))
    }
}

pub fn import_session(session_val: Option<&Value>) -> SessionImport {
    let mut out = SessionImport::default();
    let Some(obj) = session_val.and_then(Value::as_object) else {
        return out;
    };

    // Roots: modern array `roots`, or legacy single string `root`.
    let raw_roots: Vec<String> = if let Some(arr) = obj.get("roots").and_then(Value::as_array) {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .take(MAX_ROOTS)
            .collect()
    } else if let Some(single) = obj.get("root").and_then(Value::as_str) {
        vec![single.to_owned()]
    } else {
        Vec::new()
    };
    let mut seen_roots = HashSet::new();
    for raw in raw_roots {
        let plain = strip_verbatim_prefix(raw.trim());
        if plain.is_empty() || !is_absolute_path(&plain) {
            continue;
        }
        let key = excluded_key(&plain);
        if !seen_roots.insert(key) {
            continue;
        }
        if Path::new(&plain).is_dir() {
            let canon = std::fs::canonicalize(&plain).unwrap_or_else(|_| PathBuf::from(&plain));
            out.roots.push(canon);
        } else {
            out.dropped_paths.push(format!("library: {plain}"));
        }
    }

    // Image directories (cap 100).
    if let Some(arr) = obj.get("imageDirectories").and_then(Value::as_array) {
        let mut seen_dirs = HashSet::new();
        for raw in arr.iter().filter_map(Value::as_str).take(MAX_IMAGE_DIRS) {
            let plain = strip_verbatim_prefix(raw.trim());
            if plain.is_empty()
                || plain.contains(['\r', '\n'])
                || !is_absolute_path(&plain)
            {
                continue;
            }
            let key = excluded_key(&plain);
            if !seen_dirs.insert(key) {
                continue;
            }
            if Path::new(&plain).is_dir() {
                let canon = std::fs::canonicalize(&plain)
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or(plain);
                if !canon.contains(['\r', '\n']) {
                    out.image_dirs.push(canon);
                }
            } else {
                out.dropped_paths.push(format!("imageDirectory: {plain}"));
            }
        }
        out.image_dirs.sort_unstable();
    }

    // Tabs (cap MAX_TABS).
    if let Some(raw_tabs) = obj.get("tabs").and_then(Value::as_array) {
        for raw in raw_tabs {
            if out.tabs.len() >= MAX_TABS {
                out.skipped_tabs += 1;
                continue;
            }
            if raw.get("kind").and_then(Value::as_str) == Some("start") {
                continue;
            }
            if let Some(tab) = convert_tab(raw, &mut out) {
                out.tabs.push(tab);
            }
        }
    }

    // Active tab lookup BEFORE group normalization, then tracked across reorder.
    let raw_active = obj.get("active").and_then(Value::as_str);
    let mut active_ix = raw_active.and_then(|key| {
        let key_norm = excluded_key(key);
        out.tabs.iter().position(|t| {
            t.orig_id.as_deref() == Some(key)
                || t.orig_path
                    .as_deref()
                    .is_some_and(|p| excluded_key(p) == key_norm)
        })
    });
    if active_ix.is_none() && !out.tabs.is_empty() {
        active_ix = Some(out.tabs.len() - 1);
    }

    // Normalize tab groups and reorder grouped tabs contiguously.
    if let Some(raw_groups) = obj
        .get("settings")
        .and_then(|s| s.get("tabGroups"))
        .and_then(Value::as_array)
    {
        out.groups = parse_groups(raw_groups);
    }
    normalize_groups(&mut out.tabs, &mut out.groups, &mut active_ix);

    out.active_ix = active_ix;
    out.active = active_ix.and_then(|ix| {
        let t = &out.tabs[ix];
        if t.draft.is_some() {
            None
        } else {
            Some(t.path.clone())
        }
    });

    out
}

fn convert_tab(raw: &Value, out: &mut SessionImport) -> Option<MigratedTab> {
    let orig_id = raw.get("id").and_then(Value::as_str).map(str::to_owned);
    let mode = match raw.get("mode").and_then(Value::as_str) {
        Some("edit") => "edit",
        Some("source") => "source",
        _ => "read",
    };
    let group_id = raw
        .get("groupId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let folds: Vec<String> = raw
        .get("folds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let details: Option<Vec<usize>> = raw
        .get("details")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .map(|v| v.as_u64().and_then(|u| usize::try_from(u).ok()))
                .collect()
        });

    let raw_path = raw
        .get("path")
        .and_then(Value::as_str)
        .map(|s| strip_verbatim_prefix(s.trim()))
        .filter(|s| !s.is_empty());
    let raw_gen_path = raw
        .get("generatedPath")
        .and_then(Value::as_str)
        .map(|s| strip_verbatim_prefix(s.trim()))
        .filter(|s| !s.is_empty());

    let draft_text = raw.get("draft").and_then(Value::as_str).map(str::to_owned);
    let base_text = raw
        .get("base")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let content_text = raw.get("content").and_then(Value::as_str).map(str::to_owned);

    if let Some(gen_path) = raw_gen_path
        && raw_path.is_none()
    {
        if !Path::new(&gen_path).is_dir() {
            out.dropped_paths.push(format!("generated tab folder: {gen_path}"));
            return None;
        }
        let canon = std::fs::canonicalize(&gen_path).unwrap_or_else(|_| PathBuf::from(&gen_path));
        return Some(MigratedTab {
            orig_id,
            orig_path: Some(gen_path),
            path: canon,
            mode: "read",
            block: 0,
            source_top: None,
            folds,
            details: None,
            generated: true,
            group_id,
            draft: None,
            file_draft: None,
        });
    }

    if let Some(file_path) = raw_path {
        if Path::new(&file_path).is_file() {
            let (block, source_top) = compute_scroll_pos(
                mode,
                raw.get("anchor"),
                draft_text.as_deref(),
                Some(Path::new(&file_path)),
            );
            let file_draft = draft_text.map(|text| {
                out.draft_count += 1;
                (text, base_text)
            });
            let canon = std::fs::canonicalize(&file_path).unwrap_or_else(|_| PathBuf::from(&file_path));
            return Some(MigratedTab {
                orig_id,
                orig_path: Some(file_path),
                path: canon,
                mode,
                block,
                source_top,
                folds,
                details,
                generated: false,
                group_id,
                draft: None,
                file_draft,
            });
        }
        out.dropped_paths.push(format!("tab file: {file_path}"));
        // Preserve unsaved edits as an untitled draft so user work is not lost.
        if let Some(text) = draft_text {
            let title = Path::new(&file_path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(UNTITLED)
                .to_owned();
            let (block, source_top) =
                compute_scroll_pos(mode, raw.get("anchor"), Some(&text), None);
            out.draft_count += 1;
            return Some(MigratedTab {
                orig_id,
                orig_path: Some(file_path),
                path: PathBuf::from(&title),
                mode,
                block,
                source_top,
                folds,
                details,
                generated: false,
                group_id,
                draft: Some((title, text, base_text)),
                file_draft: None,
            });
        }
        return None;
    }

    // Untitled tab: persist if it has a draft or non-empty content.
    let text = match (draft_text, content_text) {
        (Some(d), _) => d,
        (None, Some(c)) if !c.trim().is_empty() => c,
        _ => return None,
    };
    let title = raw
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNTITLED)
        .to_owned();
    let (block, source_top) = compute_scroll_pos(mode, raw.get("anchor"), Some(&text), None);
    out.draft_count += 1;
    Some(MigratedTab {
        orig_id,
        orig_path: None,
        path: PathBuf::from(&title),
        mode,
        block,
        source_top,
        folds,
        details,
        generated: false,
        group_id,
        draft: Some((title, text, base_text)),
        file_draft: None,
    })
}

fn compute_scroll_pos(
    mode: &str,
    anchor: Option<&Value>,
    in_mem_text: Option<&str>,
    file_path: Option<&Path>,
) -> (usize, Option<usize>) {
    let Some(anchor) = anchor else {
        return (0, None);
    };
    if anchor.get("top").and_then(Value::as_bool) == Some(true) {
        return (0, None);
    }
    let from_utf16 = anchor.get("from").and_then(Value::as_u64).unwrap_or(0) as usize;
    if from_utf16 == 0 {
        return (0, None);
    }
    let owned;
    let text = match in_mem_text {
        Some(t) => t,
        None => match file_path.and_then(|p| std::fs::read_to_string(p).ok()) {
            Some(s) => {
                owned = s;
                &owned
            }
            None => return (0, None),
        },
    };
    let byte_off = utf16_to_byte_offset(text, from_utf16);
    if mode == "source" {
        return (0, Some(byte_off));
    }
    let doc = Document::open(text);
    let block = block_at_offset(&doc, text.len(), byte_off);
    (block, None)
}

fn utf16_to_byte_offset(s: &str, utf16_off: usize) -> usize {
    let mut u16_acc = 0usize;
    for (byte_ix, ch) in s.char_indices() {
        if u16_acc >= utf16_off {
            return byte_ix;
        }
        u16_acc += ch.len_utf16();
    }
    s.len()
}

fn block_at_offset(doc: &Document, text_len: usize, at: usize) -> usize {
    let slots = doc.slots();
    let mut offsets = vec![0usize; slots.len()];
    let mut tail = 0usize;
    for (k, s) in slots.iter().enumerate().rev() {
        tail += s.text.as_ref().map_or(0, |t| t.len()) + s.gap.len();
        offsets[k] = text_len.saturating_sub(tail);
    }
    (0..doc.blocks.len())
        .rev()
        .find(|&b| {
            doc.blocks[b]
                .origin
                .and_then(|k| offsets.get(k))
                .is_some_and(|&o| o <= at)
        })
        .unwrap_or(0)
}

fn parse_groups(raw_groups: &[Value]) -> Vec<TabGroup> {
    let mut out = Vec::new();
    for g in raw_groups {
        let Some(id) = g.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_name) = g.get("name").and_then(Value::as_str) else {
            continue;
        };
        let trimmed: String = raw_name.trim().chars().take(MAX_GROUP_NAME_CHARS).collect();
        let name = if trimmed.is_empty() {
            DEFAULT_GROUP_NAME.to_string()
        } else {
            trimmed
        };
        let color = match g
            .get("color")
            .and_then(Value::as_str)
            .map(|c| c.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("blue") => "blue",
            Some("amber") => "amber",
            Some("rose") => "rose",
            Some("violet") => "violet",
            Some("gray" | "grey") => "gray",
            _ => "green",
        }
        .to_string();
        let collapsed = g.get("collapsed").and_then(Value::as_bool) == Some(true);
        out.push(TabGroup {
            id: id.to_string(),
            name,
            color,
            collapsed,
        });
    }
    out
}

fn normalize_groups(
    tabs: &mut Vec<MigratedTab>,
    groups: &mut Vec<TabGroup>,
    active_ix: &mut Option<usize>,
) {
    let mut seen = HashSet::new();
    groups.retain(|g| {
        if g.id.is_empty() || !seen.insert(g.id.clone()) {
            return false;
        }
        tabs.iter().any(|t| t.group_id.as_deref() == Some(g.id.as_str()))
    });
    groups.truncate(MAX_GROUPS);

    let valid_ids: HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    for t in tabs.iter_mut() {
        if let Some(gid) = &t.group_id
            && !valid_ids.contains(gid.as_str())
        {
            t.group_id = None;
        }
    }

    // Reorder tabs so group members sit contiguously at their first member's position.
    let mut tagged: Vec<(usize, MigratedTab)> = tabs.drain(..).enumerate().collect();
    let mut placed_groups = HashSet::new();
    let mut ordered: Vec<(usize, MigratedTab)> = Vec::with_capacity(tagged.len());
    let mut i = 0;
    while i < tagged.len() {
        let gid = tagged[i].1.group_id.clone();
        match gid {
            None => {
                ordered.push(tagged.remove(i));
            }
            Some(gid) if placed_groups.insert(gid.clone()) => {
                let mut rest = Vec::new();
                for entry in tagged.drain(i..) {
                    if entry.1.group_id.as_deref() == Some(gid.as_str()) {
                        ordered.push(entry);
                    } else {
                        rest.push(entry);
                    }
                }
                tagged.extend(rest);
            }
            Some(_) => {
                i += 1;
            }
        }
    }

    let old_active = *active_ix;
    *active_ix = old_active.and_then(|old| ordered.iter().position(|(orig, _)| *orig == old));
    *tabs = ordered.into_iter().map(|(_, t)| t).collect();
}

pub struct RecentImport {
    pub encoded: Option<String>,
    pub count: usize,
    pub dropped_paths: Vec<String>,
}

pub fn import_recent(recent_val: Option<&Value>) -> RecentImport {
    let mut entries: Vec<String> = Vec::new();
    let mut dropped_paths: Vec<String> = Vec::new();
    if let Some(arr) = recent_val.and_then(Value::as_array) {
        for v in arr {
            let Some(raw) = v.as_str() else { continue };
            let plain = strip_verbatim_prefix(raw.trim());
            if !is_absolute_path(&plain) {
                continue;
            }
            let key = excluded_key(&plain);
            if entries.iter().any(|e| excluded_key(e) == key) {
                continue;
            }
            if Path::new(&plain).is_file() {
                entries.push(plain);
                if entries.len() >= MAX_RECENT {
                    break;
                }
            } else {
                dropped_paths.push(format!("recent: {plain}"));
            }
        }
    }
    let count = entries.len();
    let encoded = if entries.is_empty() {
        None
    } else {
        let mut out = format!("{RECENT_HEADER}\n");
        for p in &entries {
            out.push_str(p);
            out.push('\n');
        }
        Some(out)
    };
    RecentImport {
        encoded,
        count,
        dropped_paths,
    }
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
