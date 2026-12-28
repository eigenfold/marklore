//! Where a link points: the one reader of a link's target. The click, the
//! link index, the rewriting after a rename, the repair of links, the folder
//! index pages and the export all ask here.

use crate::backlinks::{SplitPath, is_escaped};
use crate::images::percent_decode;
use crate::treeops::{DestKind, unescape_md_punct};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The note the link stands in (`#part`).
    Own,
    /// A path from the folder of the note.
    Relative,
    /// A path from the root or a drive, also as a `file:` address.
    Absolute,
    /// A network share.
    Share,
    /// Another kind of address, or no name a file can have.
    NoFile,
}

/// A link's target, decoded: a malformed `%` stands for itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget {
    pub place: Place,
    /// Without the anchor, a query and `file://`.
    pub path: String,
    pub anchor: Option<String>,
}

impl LinkTarget {
    /// `dest` as the Markdown parser or an HTML attribute gives it.
    pub fn read(dest: &str) -> Self {
        let dest = dest.trim();
        Self::of(dest.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(dest))
    }

    /// `raw` as it stands in the Markdown source, perhaps with a title after it.
    pub fn written(raw: &str) -> Self {
        let raw = raw.trim();
        let angle = raw.strip_prefix('<').and_then(|rest| {
            let (end, _) = rest.match_indices('>').find(|&(i, _)| !is_escaped(rest.as_bytes(), i))?;
            Some(&rest[..end])
        });
        Self::of(&unescape_md_punct(angle.unwrap_or_else(|| raw.split_whitespace().next().unwrap_or(""))))
    }

    /// A destination `treeops::find_destinations` found.
    pub(crate) fn found(raw: &str, kind: DestKind) -> Self {
        if kind == DestKind::Html { Self::read(raw) } else { Self::written(raw) }
    }

    fn of(text: &str) -> Self {
        let (path, suffix) = text.split_at(text.find(['#', '?']).unwrap_or(text.len()));
        let anchor = suffix.split_once('#').map(|(_, a)| percent_decode(a)).filter(|a| !a.is_empty());
        let mut path = percent_decode(path);
        let is_url = path.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:"));
        if let Some(file) = is_url.then(|| file_url_path(&path[5..])).flatten().map(str::to_string) {
            path = file;
        }
        let slashes = path.chars().take_while(|c| matches!(c, '/' | '\\')).count();
        let place = if path.is_empty() {
            Place::Own
        } else if path.contains('\0') {
            Place::NoFile
        } else if has_drive(&path) || slashes == 1 {
            Place::Absolute
        } else if slashes > 1 {
            Place::Share
        } else if has_scheme(&path) {
            Place::NoFile
        } else {
            Place::Relative
        };
        Self { place, path, anchor }
    }

    /// The file a relative link in a note of `dir` points to.
    pub(crate) fn under(&self, dir: &SplitPath) -> Option<SplitPath> {
        if self.place != Place::Relative {
            return None;
        }
        let mut file = dir.clone();
        for part in self.path.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => drop(file.parts.pop()),
                name => file.parts.push(name.to_string()),
            }
        }
        Some(file)
    }

    /// The folders and the name of a relative link that stays under the
    /// note's folder.
    pub fn parts(&self) -> Option<Vec<&str>> {
        let parts: Vec<&str> = self.path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
        (self.place == Place::Relative && !parts.contains(&"..")).then_some(parts)
    }
}

/// The path of a `file:` address after its scheme; None on another machine.
fn file_url_path(rest: &str) -> Option<&str> {
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let local = rest.get(..10).is_some_and(|host| host.eq_ignore_ascii_case("localhost/"));
    let rest = if local { &rest[9..] } else { rest };
    let from_drive = rest.trim_start_matches('/');
    if has_drive(from_drive) {
        Some(from_drive)
    } else {
        rest.starts_with('/').then_some(rest)
    }
}

fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

fn has_scheme(path: &str) -> bool {
    path.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}
