//! Where a link points: the one reader of a link's target. The click, the
//! link index, the rewriting after a rename, the repair of links, the folder
//! index pages and the export all ask here.

use std::path::{Path, PathBuf, is_separator};

use crate::backlinks::{SplitPath, is_escaped, join_split, split_str_path};
use crate::images::percent_decode;
use crate::paths::strip_verbatim_prefix;
use crate::rawview::entity_at;
use crate::treeops::{DestKind, index_target_path, is_markdown_path, is_md_punct};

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
    /// The address itself, free of entities and of backslash escapes: what a
    /// web address is shown and opened as.
    pub address: String,
    pub place: Place,
    /// Without the anchor, a query and `file://`.
    pub path: String,
    pub anchor: Option<String>,
    /// What the address has before its `:`, in lower case (`https`; of `C:/`
    /// the letter). An encoded colon is part of a name.
    pub scheme: Option<String>,
}

impl LinkTarget {
    /// `dest` as the Markdown parser or an HTML attribute gives it: already
    /// free of entities and of backslash escapes.
    pub fn read(dest: &str) -> Self {
        Self::of(Self::address(dest))
    }

    /// The part of `dest` that `read` reads, as it stands.
    pub fn address(dest: &str) -> &str {
        let dest = dest.trim_matches(ends_destination);
        dest.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(dest)
    }

    /// `raw` as it stands in the Markdown source, perhaps with a title after it.
    pub fn written(raw: &str) -> Self {
        Self::of(&decoded(source_address(raw.trim_matches(ends_destination)).0, DestKind::Inline))
    }

    /// A destination `treeops::find_destinations` found.
    pub(crate) fn found(raw: &str, kind: DestKind) -> Self {
        if kind == DestKind::Html { Self::read(&decoded(raw, kind)) } else { Self::written(raw) }
    }

    pub(crate) fn of(text: &str) -> Self {
        let lead = verbatim_lead(text);
        let end = text[lead..].find(['#', '?']).map_or(text.len(), |at| lead + at);
        let (path, suffix) = text.split_at(end);
        let anchor = suffix.split_once('#').map(|(_, a)| percent_decode(a)).filter(|a| !a.is_empty());
        let scheme = path.split_once(':').filter(|_| has_scheme(path)).map(|(scheme, _)| scheme.to_ascii_lowercase());
        // `\\?\C:\` is the disk `C:`, not a share.
        let mut path = strip_verbatim_prefix(&percent_decode(path));
        if let Some(file) = split_file_url(&path).map(|(_, file)| file.to_string()) {
            path = file;
        }
        let slashes = path.chars().take_while(|c| matches!(c, '/' | '\\')).count();
        let place = if path.is_empty() {
            Place::Own
        } else if path.contains('\0') {
            Place::NoFile
        } else if slashes > 1 {
            Place::Share
        } else if has_drive(&path) || path.starts_with(is_separator) {
            Place::Absolute
        } else if has_scheme(&path) {
            Place::NoFile
        } else {
            Place::Relative
        };
        Self { address: text.to_string(), place, path, anchor, scheme }
    }

    /// The file or folder the link in the note `note` points to, whether it
    /// exists or not: the note itself without a path, None on a share and for
    /// another kind of address. A backslash separates folders on Windows and
    /// behind a drive only.
    pub(crate) fn split(&self, note: &SplitPath) -> Option<SplitPath> {
        let mut file = note.clone();
        let mut path = self.path.as_str();
        match self.place {
            Place::Own => return Some(file),
            Place::Relative => drop(file.parts.pop()),
            Place::Absolute => {
                file.parts.clear();
                if has_drive(path) {
                    file.root = path[..2].to_string();
                    path = &path[2..];
                }
            }
            Place::Share | Place::NoFile => return None,
        }
        for part in path.split(|c: char| is_separator(c) || c == '\\' && has_drive(&self.path)) {
            match part {
                "" | "." => {}
                ".." => drop(file.parts.pop()),
                name => file.parts.push(name.to_string()),
            }
        }
        Some(file)
    }

    /// `split` for the path of a note, whose folders keep the form they have
    /// in `note` (`\\?\`). In a note without a file yet only an absolute link
    /// points somewhere.
    pub fn file(&self, note: &Path) -> Option<PathBuf> {
        let from = split_str_path(&note.to_string_lossy());
        let file = self.split(&from)?;
        if self.place == Place::Absolute {
            return Some(index_target_path(&join_split(&file)));
        }
        if note.as_os_str().is_empty() {
            return None;
        }
        let shared = from.parts.iter().zip(&file.parts).take_while(|(a, b)| a == b).count();
        let mut path = note.ancestors().nth(from.parts.len() - shared)?.to_path_buf();
        path.extend(&file.parts[shared..]);
        Some(path)
    }

    /// The folders and the name of a relative link that stays under the
    /// note's folder; None too with a backslash in a name (`check_name`).
    pub fn parts(&self) -> Option<Vec<&str>> {
        let parts: Vec<&str> = self.path.split(is_separator).filter(|p| !p.is_empty() && *p != ".").collect();
        let inside = !parts.iter().any(|p| *p == ".." || p.contains('\\'));
        (self.place == Place::Relative && inside).then_some(parts)
    }

    /// Whether the link names a note, by its name alone. Without a path it
    /// names the note it stands in, with an anchor or not.
    pub fn names_a_note(&self) -> bool {
        match self.place {
            Place::Own => true,
            Place::Relative | Place::Absolute => is_markdown_path(&self.path),
            Place::Share | Place::NoFile => false,
        }
    }
}

/// The address `raw` begins with as the text of a note writes it, and whether
/// it stands in angle brackets, which are left out.
fn source_address(raw: &str) -> (&str, bool) {
    let angle = raw.strip_prefix('<').and_then(|rest| {
        let (end, _) = rest.match_indices('>').find(|&(i, _)| !is_escaped(rest.as_bytes(), i))?;
        Some(&rest[..end])
    });
    match angle {
        Some(inner) => (inner, true),
        None => (raw.split(ends_destination).next().unwrap_or(""), false),
    }
}

/// Where the destination inside `src[area_start..area_end]` stands, and
/// whether it is wrapped in angle brackets.
pub(crate) fn destination_span(src: &str, area_start: usize, area_end: usize) -> (usize, usize, bool) {
    let bytes = src.as_bytes();
    let mut from = area_start;
    while from < area_end && matches!(bytes[from], b' ' | b'\t' | b'\r' | b'\n') {
        from += 1;
    }
    if from >= area_end {
        return (area_end, area_end, false);
    }
    if bytes[from] == b'<' {
        let mut i = from + 1;
        while i < area_end {
            if bytes[i] == b'\\' && i + 1 < area_end {
                i += 2;
                continue;
            }
            if bytes[i] == b'>' {
                return (from, i + 1, true);
            }
            i += 1;
        }
        return (from, area_end, true);
    }
    let mut to = from;
    while let Some(ch) = src[to..area_end].chars().next() {
        if ends_destination(ch) {
            break;
        }
        to += ch.len_utf8();
    }
    (from, to, false)
}

/// The address of a link `[…](…)` in the text of a note, read once: where it
/// stands there, and what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineAddress {
    /// Its first byte and the one behind it, with angle brackets around it if
    /// it has them.
    pub from: usize,
    pub to: usize,
    pub angle: bool,
    /// Where the link ends, behind its `)`.
    pub end: usize,
    pub target: LinkTarget,
}

/// Whether a link's target without angle brackets ends at `c`: at a space or a
/// control character of ASCII, as CommonMark has it. An ideographic space is
/// part of a name.
pub fn ends_destination(c: char) -> bool {
    c == ' ' || c.is_ascii_control()
}

/// The characters of `ends_destination` as a regular expression names them
/// between `[` and `]`.
pub const ENDS_DESTINATION: &str = r"\x00-\x20\x7f";

/// How many bytes `strip_verbatim_prefix` takes off the start of `text`. The
/// `?` of `\\?\C:\` is among them: no query starts there.
fn verbatim_lead(text: &str) -> usize {
    text.len() - strip_verbatim_prefix(text).len()
}

/// Reads `source`, a target as the text of a note writes it, piece by piece:
/// `piece` gets where each piece starts and what it stands for. An entity
/// stands for what it names and, but in HTML, a mark after a backslash for
/// itself.
fn read_source(source: &str, kind: DestKind, mut piece: impl FnMut(usize, &str)) {
    let mut at = 0;
    while let Some(c) = source[at..].chars().next() {
        let rest = &source[at..];
        let mark = rest[c.len_utf8()..].chars().next().filter(|&m| c == '\\' && kind != DestKind::Html && is_md_punct(m));
        if let Some((len, named)) = entity_at(rest) {
            piece(at, &named);
            at += len;
        } else if let Some(mark) = mark {
            piece(at, &rest[1..1 + mark.len_utf8()]);
            at += 1 + mark.len_utf8();
        } else {
            piece(at, &rest[..c.len_utf8()]);
            at += c.len_utf8();
        }
    }
}

fn decoded(source: &str, kind: DestKind) -> String {
    let mut text = String::with_capacity(source.len());
    read_source(source, kind, |_, piece| text.push_str(piece));
    text
}

/// Where the path of the target `source` ends in the text of a note, at the
/// query or the anchor's mark, and where the name behind that mark starts.
pub(crate) fn path_and_anchor(source: &str, kind: DestKind) -> (usize, Option<usize>) {
    let lead = verbatim_lead(&decoded(source, kind));
    let (mut read, mut end, mut anchor, mut marked) = (0, None, None, false);
    read_source(source, kind, |at, piece| {
        if marked && anchor.is_none() {
            anchor = Some(at);
        }
        if end.is_none() && read >= lead && piece.contains(['#', '?']) {
            end = Some(at);
        }
        marked |= piece.contains('#');
        read += piece.len();
    });
    (end.unwrap_or(source.len()), anchor.or(marked.then_some(source.len())))
}

/// The absolute path `path`, encoded for a target, in the form of `source`:
/// a `file:` address when that is one.
pub(crate) fn in_form_of(source: &str, path: &str) -> String {
    match split_file_url(source) {
        Some((lead, _)) => format!("{lead}/{}", path.trim_start_matches('/')),
        None => path.to_string(),
    }
}

/// A `file:` address as its scheme with this machine's name (`file://`), and
/// its path; None on another machine.
fn split_file_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.get(..5).filter(|scheme| scheme.eq_ignore_ascii_case("file:")).map(|_| &url[5..])?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let local = rest.get(..10).is_some_and(|host| host.eq_ignore_ascii_case("localhost/"));
    let rest = if local { &rest[9..] } else { rest };
    let lead = &url[..url.len() - rest.len()];
    let from_drive = rest.trim_start_matches('/');
    let path = if has_drive(from_drive) { from_drive } else { rest };
    (path.starts_with('/') || has_drive(path)).then_some((lead, path))
}

pub(crate) fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

/// Whether `path` starts with the scheme of an address (`mailto:`), as a
/// drive letter does too.
pub fn has_scheme(path: &str) -> bool {
    path.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entity_is_decoded_once_and_in_source_text_only() {
        for (raw, path) in [
            ("a&amp;b.md", "a&b.md"),
            ("a&amp;amp;b.md", "a&amp;b.md"),
            (r"a\&amp;b.md", "a&amp;b.md"),
            ("<a&#32;b.md>", "a b.md"),
            ("&#x61;.md#x", "a.md"),
        ] {
            assert_eq!(LinkTarget::written(raw).path, path, "{raw}");
        }
        assert_eq!(LinkTarget::found("a&amp;b.md", DestKind::Html).path, "a&b.md");
        assert_eq!(LinkTarget::read("a&amp;b.md").path, "a&amp;b.md");
    }

    /// Where an address stands and what it means, as the parser of Markdown
    /// has it; what it takes for no link has no address.
    #[test]
    fn an_inline_address_is_found_and_read_at_once() {
        for (link, stands, path, angle) in [
            ("(a.md)", "a.md", "a.md", false),
            ("( a.md  'x (y)' ) (z)", "a.md", "a.md", false),
            ("(a(b).md)", "a(b).md", "a(b).md", false),
            ("(< a.pdf>)", "< a.pdf>", " a.pdf", true),
            (r#"(<a\>b.md> "t")"#, r"<a\>b.md>", "a>b.md", true),
            ("(<a&amp;b.md>)", "<a&amp;b.md>", "a&b.md", true),
            ("()", "", "", false),
        ] {
            let at = "- [x]".len();
            let line = format!("- [x]{link}");
            let entry = crate::index_list::scan_index(&line).entries.pop().unwrap();
            let read = entry.address;
            assert_eq!((&line[read.from..read.to], read.target.path.as_str(), read.angle), (stands, path, angle), "{link}");
            assert_eq!(read.target, LinkTarget::written(&line[at + 1..read.end - 1]), "{link}");
        }
        for none in ["(a b.md)", "(<a.md)", "(<a<b.md>)", "(a.md", "(a.md 'x)"] {
            let line = format!("- [x]{none}");
            assert!(crate::index_list::scan_index(&line).entries.is_empty(), "{none}");
        }
    }

    /// Only a space or a control character of ASCII ends a target; a space of
    /// another script is part of the name.
    #[test]
    fn an_ideographic_space_is_part_of_a_name() {
        for (raw, path) in [
            ("项目　计划.md", "项目　计划.md"),
            (" 项目　计划.md \"title\"", "项目　计划.md"),
            ("a\u{a0}b.md\t'title'", "a\u{a0}b.md"),
            ("　a.md", "　a.md"),
        ] {
            assert_eq!(LinkTarget::written(raw).path, path, "{raw}");
        }
        assert_eq!(LinkTarget::read(" 　a.md ").path, "　a.md");
        assert_eq!(LinkTarget::address(" <　a b.md>\t"), "　a b.md");
    }

    /// The scheme is the one the address is written with: a program that opens
    /// it reads no encoded colon as one.
    #[test]
    fn the_scheme_of_an_address() {
        for (href, scheme) in [
            ("HTTPS://example.com/a?b=c:d", Some("https")),
            ("<mailto:a@b.org>", Some("mailto")),
            ("C:/a.md", Some("c")),
            ("https%3A//example.com", None),
            ("a.md#b:c", None),
            ("", None),
        ] {
            assert_eq!(LinkTarget::read(href).scheme.as_deref(), scheme, "{href}");
        }
    }

    /// The long spelling of a path has a `?` that starts no query, however it
    /// is written; behind it a query and an anchor are found as in any target.
    #[test]
    fn the_long_spelling_of_a_path_is_read_before_its_query() {
        for (raw, path, anchor, end) in [
            ("//?/C:/lib/a.md?v=1#x", "C:/lib/a.md", Some("x"), 15),
            (r"\\\\?\\C:/lib/a.md#x", "C:/lib/a.md", Some("x"), 18),
            ("//&#63;/C:/lib/a.md", "C:/lib/a.md", None, 19),
            ("%5C%5C%3F%5CC:/lib/a.md?v=1", "C:/lib/a.md", None, 23),
        ] {
            let link = LinkTarget::written(raw);
            assert_eq!((link.place, link.path.as_str(), link.anchor.as_deref()), (Place::Absolute, path, anchor), "{raw}");
            assert_eq!(path_and_anchor(raw, DestKind::Inline).0, end, "{raw}");
        }
        assert_eq!(LinkTarget::read("//?/UNC/server/share/a.md").place, Place::Share);
        assert_eq!(LinkTarget::read("//?v=1").place, Place::Share);
    }

    #[test]
    fn where_the_anchor_stands_in_the_text() {
        for (raw, path, anchor) in [
            ("a.md", 4, None),
            ("a.md#", 4, Some(5)),
            ("a.md#x#y", 4, Some(5)),
            ("a.md?v=1#x", 4, Some(9)),
            ("a.md&#35;x", 4, Some(9)),
            (r"a.md\#x", 4, Some(6)),
            ("a&amp;b.md?c=&#38;d#x", 10, Some(20)),
        ] {
            assert_eq!(path_and_anchor(raw, DestKind::Inline), (path, anchor), "{raw}");
        }
    }

    #[test]
    fn a_note_without_a_file_has_only_absolute_links() {
        let unsaved = Path::new("");
        assert_eq!(LinkTarget::read("a.md").file(unsaved), None);
        assert_eq!(LinkTarget::read("#x").file(unsaved), None);
        assert_eq!(LinkTarget::read("/a.md").file(unsaved), Some(PathBuf::from("/a.md")));
    }

    #[test]
    fn a_linked_file_keeps_the_form_of_the_notes_path() {
        let file = |note: &str, href: &str| LinkTarget::read(href).file(Path::new(note)).unwrap();
        assert_eq!(file("main.md", "sub/a.md"), Path::new("sub/a.md"));
        assert_eq!(file("/lib/main.md", "../../../a.md"), Path::new("/a.md"));
        // `C:a.md` starts from the folder a program has open on the drive.
        assert_eq!(file("/lib/main.md", "C:a.md"), Path::new("C:/a.md"));
        assert_eq!(file("/lib/main.md", r"C:\lib\.\a.md"), Path::new("C:/lib/a.md"));
        #[cfg(windows)]
        for (href, path) in [("#x", r"\\?\C:\lib\main.md"), ("../a.md", r"\\?\C:\a.md"), ("C:/a.md", r"C:\a.md")] {
            assert_eq!(file(r"\\?\C:\lib\main.md", href).to_str(), Some(path), "{href}");
        }
    }
}
