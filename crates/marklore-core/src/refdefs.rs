//! Document-wide link reference definitions (`[id]: url "title"`),
//! resolution for reference links/images across blocks, and standalone
//! definition detection so Read hides them and Edit keeps them editable.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use pulldown_cmark::Parser;

use crate::model::{Block, RawKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefDefs {
    map: HashMap<String, (String, String)>,
    hash: u64,
}

impl RefDefs {
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn hash(&self) -> u64 {
        self.hash
    }

    pub fn get(&self, label: &str) -> Option<(&str, &str)> {
        let key = normalize_label(label);
        self.map.get(&key).map(|(d, t)| (d.as_str(), t.as_str()))
    }

    pub(crate) fn extend_from(&mut self, other: &RefDefs) {
        for (k, v) in &other.map {
            self.map.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

/// Normalizes a CommonMark link reference label: trim outer ASCII whitespace,
/// collapse internal whitespace runs to `' '`, and lowercase.
pub fn normalize_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut in_ws = false;
    for ch in label.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Extracts all link reference definitions present in `src`.
pub fn extract(src: &str) -> RefDefs {
    if !src.contains("]:") {
        return RefDefs::default();
    }
    let parser = Parser::new_ext(src, crate::read::options());
    let defs = parser.reference_definitions();
    if defs.iter().next().is_none() {
        return RefDefs::default();
    }
    let mut map: HashMap<String, (String, String)> = HashMap::new();
    for (label, def) in defs.iter() {
        let key = normalize_label(label);
        let title = def.title.as_deref().unwrap_or("").to_string();
        map.entry(key).or_insert_with(|| (def.dest.to_string(), title));
    }
    let mut entries: Vec<(&str, &str, &str)> = map
        .iter()
        .map(|(k, (d, t))| (k.as_str(), d.as_str(), t.as_str()))
        .collect();
    entries.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    entries.len().hash(&mut h);
    for e in entries {
        e.hash(&mut h);
    }
    RefDefs {
        map,
        hash: h.finish(),
    }
}

fn editable_labels(origin: &Block) -> HashSet<String> {
    // A definition with its own block can be deleted or renamed in the editor.
    let mut editable = HashSet::new();
    crate::slug::walk_block::<()>(origin, 0, |_, block, _| {
        if let Block::Raw { source, kind: RawKind::Other | RawKind::Quote } = block {
            editable.extend(extract(source).map.into_keys());
        }
        None
    });
    editable
}

/// Whether `source` carries any link reference definition that has no
/// editable block of its own in `origin`.
pub(crate) fn has_hidden_defs(source: &str, origin: &Block) -> bool {
    if !source.contains("]:") {
        return false;
    }
    let parser = Parser::new_ext(source, crate::read::options());
    let editable = editable_labels(origin);
    parser
        .reference_definitions()
        .iter()
        .any(|(label, _)| !editable.contains(&normalize_label(label)))
}

fn format_missing_defs(source: &str, origin: &Block, present: &RefDefs, gap: &str) -> String {
    let parser = Parser::new_ext(source, crate::read::options());
    let mut missing: Vec<_> = parser.reference_definitions().iter()
        .filter(|(label, _)| present.get(label).is_none())
        .collect();
    if missing.is_empty() {
        return String::new();
    }
    let editable = editable_labels(origin);
    missing.sort_by_key(|(_, def)| def.span.start);
    let mut defs = String::new();
    for (label, def) in missing {
        let key = normalize_label(label);
        if editable.contains(&key) {
            continue;
        }
        // A span can include quote markers and item indentation on later lines.
        let exact = |text: &str| {
            let mut check = Parser::new_ext(text, crate::read::options());
            if check.next().is_some() {
                return false;
            }
            let mut defs = check.reference_definitions().iter();
            let Some((name, back)) = defs.next() else { return false };
            defs.next().is_none() && normalize_label(name) == key && back.dest == def.dest && back.title == def.title
        };
        let raw = source[def.span.clone()].trim_end_matches(['\r', '\n']);
        let mut text = raw.to_owned();
        if !exact(raw) {
            text = format!("[{label}]: ");
            crate::write::write_link_target(&mut text, &def.dest, def.title.as_deref().unwrap_or(""));
            if def.title.as_deref() == Some("") {
                text.push_str(" \"\"");
            }
            text = crate::match_crlf(source, &text);
            if !exact(&text) {
                continue;
            }
        }
        if !defs.is_empty() {
            defs.push_str(gap);
        }
        defs.push_str(&text);
    }
    defs
}

/// Standalone text of all link definitions in `source` that have no editable
/// node of their own in `origin`, if any.
pub(crate) fn hidden_defs_block(source: &str, origin: &Block) -> Option<String> {
    if !source.contains("]:") {
        return None;
    }
    let gap = if source.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let defs = format_missing_defs(source, origin, &RefDefs::default(), gap);
    (!defs.is_empty()).then_some(defs)
}

/// A list can hold definitions that have no node in the edited tree. Check
/// the writing on its own: a document-wide resolver can mask their loss.
pub(crate) fn keep_missing(source: &str, origin: &Block, written: &mut String) {
    keep_missing_with(source, origin, written, None, false);
}

/// Same as [`keep_missing`], optionally accounting for definitions already
/// present in sibling blocks split from the same slot (`extra_present`) and
/// preferring to place recovered definitions before `written` (`prefer_before`).
pub(crate) fn keep_missing_with(
    source: &str,
    origin: &Block,
    written: &mut String,
    extra_present: Option<&RefDefs>,
    prefer_before: bool,
) {
    if !source.contains("]:") {
        return;
    }
    let present_here = extract(written);
    let mut lookup = present_here.clone();
    if let Some(extra) = extra_present {
        lookup.extend_from(extra);
    }
    let gap = if source.contains("\r\n") || written.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let defs = format_missing_defs(source, origin, &lookup, gap);
    if defs.is_empty() {
        return;
    }
    let added = extract(&defs);
    let defs_preserved = |text: &str| {
        let saved = extract(text);
        added.map.iter().all(|(k, v)| saved.map.get(k) == Some(v))
            && present_here.map.iter().all(|(k, v)| saved.map.get(k) == Some(v))
            && saved.map.len() == present_here.map.len() + added.map.len()
    };
    if written.is_empty() {
        if defs_preserved(&defs) {
            *written = defs;
        }
        return;
    }
    let try_before = |written: &mut String| -> bool {
        let candidate = format!("{defs}{gap}{written}");
        let offset = defs.len() + gap.len();
        if defs_preserved(&candidate) && keeps_tail_blocks(written, &candidate, offset) {
            *written = candidate;
            true
        } else {
            false
        }
    };
    let try_after = |written: &mut String| -> bool {
        let end = written.len();
        written.push_str(gap);
        written.push_str(&defs);
        if defs_preserved(written) {
            true
        } else {
            written.truncate(end);
            false
        }
    };
    if prefer_before {
        if !try_before(written) {
            let _ = try_after(written);
        }
    } else if !try_after(written) {
        let _ = try_before(written);
    }
}

/// Whether prepending definitions before `base` leaves every block of `base`
/// with the same relative span and raw kind, without displacing front matter.
fn keeps_tail_blocks(base: &str, candidate: &str, offset: usize) -> bool {
    let base_spans = crate::read::split(base);
    if base_spans.iter().any(|s| s.raw == Some(RawKind::FrontMatter)) {
        return false;
    }
    let cand_spans = crate::read::split(candidate);
    let tail_start = cand_spans.partition_point(|s| s.from < offset);
    if !cand_spans[..tail_start].iter().all(|s| {
        s.to <= offset
            && s.raw == Some(RawKind::Other)
            && is_link_ref_def_source(&candidate[s.from..s.to])
    }) {
        return false;
    }
    let tail = &cand_spans[tail_start..];
    tail.len() == base_spans.len()
        && tail.iter().zip(&base_spans).all(|(c, b)| {
            c.from.checked_sub(offset) == Some(b.from)
                && c.to.checked_sub(offset) == Some(b.to)
                && c.raw == b.raw
        })
}

/// Returns `true` when a raw block `source` consists solely of one or more
/// link reference definitions (`[id]: url ...`).
pub fn is_link_ref_def_source(source: &str) -> bool {
    if !source.contains("]:") {
        return false;
    }
    let mut parser = Parser::new_ext(source, crate::read::options());
    parser.reference_definitions().iter().next().is_some() && parser.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_normalizes_and_identifies_link_ref_defs() {
        let src = "See [Area][A  b] and ![Plot][p].\n\n[a b]: area.md \"Area Title\"\n[p]: <my dir/plot.png>\n";
        let defs = extract(src);
        assert_eq!(defs.get("A\n b"), Some(("area.md", "Area Title")));
        assert_eq!(defs.get("P"), Some(("my dir/plot.png", "")));
        assert!(is_link_ref_def_source("[a b]: area.md \"Area Title\"\n[p]: <my dir/plot.png>"));
        assert!(!is_link_ref_def_source("[^a]: footnote body"));
        assert!(!is_link_ref_def_source("[a]: area.md\nTrailing paragraph"));
    }
}
