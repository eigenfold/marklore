//! Source toolbar transactions, and Markdown for the insertion forms.

use std::ops::Range;

use marklore_core::htmlmark::PaintKind;
use marklore_core::i18n::{t, tf};

use crate::sourcebuf::{Buffer, eol_of};
use crate::sourceedit::Change;

use marklore_core::block_edit::Structure;

fn change(range: Range<usize>, insert: String, offset: usize, len: usize) -> Change {
    let anchor = range.start + offset;
    Change {
        range,
        insert,
        anchor,
        head: anchor + len,
    }
}

/// Insert a standalone block without altering neighboring bytes.
pub(crate) fn block(b: &Buffer, body: &str, offset: usize, len: usize) -> Change {
    let range = b.sel();
    let before = &b.text[..range.start];
    let after = &b.text[range.end..];
    let trailing = |s: &str| {
        s.bytes()
            .rev()
            .take_while(|c| matches!(c, b'\r' | b'\n'))
            .filter(|&c| c == b'\n')
            .count()
    };
    let leading = after
        .bytes()
        .take_while(|c| matches!(c, b'\r' | b'\n'))
        .filter(|&c| c == b'\n')
        .count();
    let prefix = b
        .eol
        .repeat(if before.trim_start_matches('\u{feff}').is_empty() {
            0
        } else {
            2usize.saturating_sub(trailing(before))
        });
    let suffix = b.eol.repeat(if after.is_empty() {
        1
    } else {
        2usize.saturating_sub(leading)
    });
    change(
        range,
        format!("{prefix}{body}{suffix}"),
        prefix.len() + offset,
        len,
    )
}

/// A table to insert: `rows` counts the header row when it has one, and
/// `row_header` writes the body rows' first cells bold (a row-header column,
/// `Table::first_column_is_row_header`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableShape {
    pub columns: usize,
    pub rows: usize,
    pub header: bool,
    pub row_header: bool,
}

/// The Markdown of a new table and where its caret goes: in `cell`, over
/// the first `select` bytes of the cell's text, which start `offset` bytes
/// into `markdown`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NewTable {
    pub markdown: String,
    pub cell: (usize, usize),
    pub offset: usize,
    pub select: usize,
}

/// With a header, `列 1…列 N` and the first header cell selected; without,
/// a blank header (hidden when reading) and the caret in the first body row,
/// over `行 1` when the first column is a row header.
pub(crate) fn table(shape: TableShape, eol: &str) -> Option<NewTable> {
    let TableShape { columns, rows, header, row_header } = shape;
    if !(1..=12).contains(&columns) || !(1..=30).contains(&rows) {
        return None;
    }
    let body_rows = if header { rows - 1 } else { rows };
    let mut lines = Vec::with_capacity(body_rows + 2);
    let row_of = |cell: &dyn Fn(usize) -> String| (1..=columns).fold(String::from("|"), |s, c| s + &cell(c));
    lines.push(row_of(&|c| if header { tf!(" 列 {col} |", col => c) } else { "   |".into() }));
    lines.push(row_of(&|_| " --- |".into()));
    for r in 1..=body_rows {
        lines.push(row_of(&|c| if c == 1 && row_header { format!(" **{}** |", tf!("行 {row}", row => r)) } else { "   |".into() }));
    }
    let body_start = lines[0].len() + lines[1].len() + 2 * eol.len();
    let (cell, offset, select) = match (header, row_header) {
        (true, _) => ((0, 0), 2, lines[0][2..].split(" |").next().map_or(0, str::len)),
        (false, true) => ((1, 0), body_start + "| **".len(), tf!("行 {row}", row => 1).len()),
        (false, false) => ((1, 0), body_start + 2, 0),
    };
    Some(NewTable { markdown: lines.join(eol), cell, offset, select })
}

pub(super) fn code(language: &str, text: &str, eol: &str) -> (String, usize) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    let start = fence.len() + language.len() + eol.len();
    let body = if text.is_empty() {
        format!("{fence}{language}{eol}{fence}")
    } else {
        format!("{fence}{language}{eol}{text}{eol}{fence}")
    };
    (body, start)
}

pub(super) fn language(input: &str) -> Option<&str> {
    let s = input.trim();
    (s.len() <= 40
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+#.-".contains(&b)))
    .then_some(s)
}

pub(super) fn destination(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.contains(['\0', '\r', '\n']) {
        return None;
    }
    if let Some((scheme, rest)) = s.split_once(':') {
        let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b));
        let drive = scheme.len() == 1 && rest.starts_with(['/', '\\']);
        if is_scheme
            && !drive
            && !matches!(
                scheme.to_ascii_lowercase().as_str(),
                "http" | "https" | "mailto" | "tel"
            )
        {
            return None;
        }
    }
    let mut dest = String::new();
    for c in s.chars() {
        if c == '\\' {
            dest.push('/');
        } else if c.is_whitespace() || matches!(c, '<' | '>' | '"') {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                dest.push_str(&format!("%{byte:02X}"));
            }
        } else {
            dest.push(c);
        }
    }
    Some(dest)
}

pub(super) fn link(b: &Buffer, label: &str, dest: &str) -> Change {
    let range = b.sel();
    let selected = &b.text[range.clone()];
    let fallback = t("链接");
    let label = [label, selected, fallback]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or(fallback);
    let mut escaped = String::new();
    for c in label.replace("\r\n", " ").chars() {
        match c {
            '\r' | '\n' => escaped.push(' '),
            '\\' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    let markdown = format!("[{escaped}](<{dest}>)");
    let len = markdown.len();
    change(range, markdown, 0, len)
}

fn list_prefix(s: &str) -> (Option<Structure>, usize) {
    for marker in ["- ", "* ", "+ "] {
        if let Some(tail) = s.strip_prefix(marker) {
            if let Some(task) = ["[ ] ", "[x] ", "[X] "]
                .into_iter()
                .find(|p| tail.starts_with(p))
            {
                return (Some(Structure::Task), marker.len() + task.len());
            }
            return (Some(Structure::Bullet), marker.len());
        }
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && (s[digits..].starts_with(". ") || s[digits..].starts_with(") ")) {
        return (Some(Structure::Ordered), digits + 2);
    }
    (None, 0)
}

fn quote_prefix(s: &str) -> usize {
    if s.starts_with("> ") {
        2
    } else {
        usize::from(s.starts_with('>'))
    }
}

fn heading_prefix(s: &str) -> usize {
    let n = s.bytes().take_while(|&c| c == b'#').count();
    if (1..=6).contains(&n) && s[n..].starts_with([' ', '\t']) {
        s.len() - s[n..].trim_start_matches([' ', '\t']).len()
    } else {
        0
    }
}

pub(crate) fn heading_level(b: &Buffer) -> usize {
    let line = b.line(b.line_of(b.head)).trim_start_matches('\u{feff}');
    let indent = line.bytes().take(3).take_while(|&c| c == b' ').count();
    let line = &line[indent..];
    if heading_prefix(line) == 0 {
        0
    } else {
        line.bytes().take_while(|&c| c == b'#').count()
    }
}

fn lines(b: &Buffer, edit: impl FnOnce(&[&str]) -> Vec<String>) -> Change {
    let sel = b.sel();
    let first = b.line_of(sel.start);
    let last = b.line_of(
        if sel.start < sel.end && b.text.as_bytes()[sel.end - 1] == b'\n' {
            sel.end - 1
        } else {
            sel.end
        },
    );
    let mut range = b.line_range(first).start..b.line_range(last).end;
    let mut old: Vec<_> = (first..=last).map(|i| b.line(i)).collect();
    if first == 0 {
        if let Some(text) = old[0].strip_prefix('\u{feff}') {
            old[0] = text;
            range.start += 3;
        }
    }
    let new = edit(&old);
    // Preserve the line endings even in notes with mixed LF and CRLF.
    let mut insert = String::new();
    for (i, s) in new.iter().enumerate() {
        if i > 0 {
            insert.push_str(&b.text[b.line_range(first + i - 1).end..b.starts[first + i]]);
        }
        insert.push_str(s);
    }
    let len = insert.len();
    let mut result = change(range, insert, 0, len);
    if b.anchor > b.head {
        std::mem::swap(&mut result.anchor, &mut result.head);
    }
    result
}

pub(super) fn heading(b: &Buffer, level: u8) -> Change {
    lines(b, |old| {
        old.iter()
            .map(|line| {
                let indent = line.bytes().take(3).take_while(|&c| c == b' ').count();
                let text = &line[indent..];
                let prefix = if level == 0 {
                    String::new()
                } else {
                    format!("{} ", "#".repeat(level.into()))
                };
                format!(
                    "{}{prefix}{}",
                    &line[..indent],
                    &text[heading_prefix(text)..]
                )
            })
            .collect()
    })
}

pub(super) fn structure(b: &Buffer, kind: Structure) -> Change {
    lines(b, |old| {
        let prefix = |s: &str| {
            if kind == Structure::Quote {
                let n = quote_prefix(s);
                ((n > 0).then_some(Structure::Quote), n)
            } else {
                list_prefix(s)
            }
        };
        let mut nonblank = old.iter().filter(|s| !s.trim().is_empty()).peekable();
        let remove =
            nonblank.peek().is_some() && nonblank.all(|s| prefix(s.trim_start()).0 == Some(kind));
        let mut number = 0;
        old.iter()
            .map(|line| {
                if old.len() > 1 && line.trim().is_empty() {
                    return (*line).to_string();
                }
                let text = line.trim_start_matches([' ', '\t']);
                let indent = &line[..line.len() - text.len()];
                let (_, old_len) = prefix(text);
                if remove {
                    return format!("{indent}{}", &text[old_len..]);
                }
                number += 1;
                match kind {
                    Structure::Bullet => format!("{indent}- {}", &text[old_len..]),
                    Structure::Ordered => format!("{indent}{number}. {}", &text[old_len..]),
                    Structure::Task => format!("{indent}- [ ] {}", &text[old_len..]),
                    Structure::Quote => format!("{indent}> {text}"),
                }
            })
            .collect()
    })
}

fn paint_open(kind: PaintKind, tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    match kind {
        PaintKind::Highlight => {
            lower == "<mark>" || lower.starts_with("<mark style=\"background-color: ")
        }
        PaintKind::Color => lower.starts_with("<span style=\"color: "),
    }
}

fn without_paint(mut text: &str, kind: PaintKind, close: &str) -> String {
    let mut out = String::new();
    while let Some(i) = text.find('<') {
        out.push_str(&text[..i]);
        text = &text[i..];
        let Some(end) = text.find('>').map(|n| n + 1) else {
            break;
        };
        if paint_open(kind, &text[..end]) {
            if let Some(close_at) = text[end..].to_ascii_lowercase().find(close) {
                let body = &text[end..end + close_at];
                if !body.to_ascii_lowercase().contains(match kind {
                    PaintKind::Highlight => "<mark",
                    PaintKind::Color => "<span",
                }) {
                    out.push_str(body);
                    text = &text[end + close_at + close.len()..];
                    continue;
                }
            }
        }
        out.push_str(&text[..end]);
        text = &text[end..];
    }
    out.push_str(text);
    out
}

fn structural_prefix(mut text: &str) -> usize {
    let original = text.len();
    loop {
        let trimmed = text.trim_start_matches([' ', '\t']);
        let marker = heading_prefix(trimmed)
            .max(quote_prefix(trimmed))
            .max(list_prefix(trimmed).1);
        if marker == 0 {
            return original - text.len();
        }
        text = &trimmed[marker..];
    }
}

pub(super) fn paint(b: &Buffer, kind: PaintKind, color: Option<&str>) -> Change {
    let mut range = b.sel();
    let close = match kind {
        PaintKind::Highlight => "</mark>",
        PaintKind::Color => "</span>",
    };
    let before = &b.text[..range.start];
    let selected = &b.text[range.clone()];
    if before.ends_with('>')
        && b.text
            .get(range.end..range.end + close.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(close))
    {
        if let Some(open) = before
            .rfind('<')
            .filter(|&p| paint_open(kind, &before[p..]))
        {
            range = open..range.end + close.len();
        }
    }
    let body = without_paint(selected, kind, close);
    let Some(hex) = color else {
        let len = body.len();
        return change(range, body, 0, len);
    };
    let mark = kind.make_mark(hex);
    let starts_line = range.start == 0 || b.text.as_bytes()[range.start - 1] == b'\n';
    if !body.contains('\n') {
        let prefix_len = if starts_line {
            structural_prefix(&body)
        } else {
            0
        };
        let (prefix, text) = body.split_at(prefix_len);
        let text = if text.is_empty() { t("文字") } else { text };
        let insert = format!("{prefix}{}{text}{}", mark.open, mark.close);
        return change(range, insert, prefix_len + mark.open.len(), text.len());
    }
    let mut insert = String::new();
    for (i, line) in body.split_inclusive('\n').enumerate() {
        let content = line.trim_end_matches(['\r', '\n']);
        if content.trim().is_empty() {
            insert.push_str(line);
            continue;
        }
        let prefix_len = if i > 0 || starts_line {
            structural_prefix(content)
        } else {
            0
        };
        let (prefix, text) = content.split_at(prefix_len);
        insert.push_str(prefix);
        insert.push_str(&mark.open);
        insert.push_str(text);
        insert.push_str(&mark.close);
        insert.push_str(&line[content.len()..]);
    }
    let len = insert.len();
    change(range, insert, 0, len)
}

pub(crate) fn details(b: &Buffer) -> Change {
    let selected = &b.text[b.sel()];
    let eol = b.eol;
    let head = format!("<details>{eol}<summary>");
    let body = if selected.is_empty() {
        format!("{head}</summary>{eol}{eol}</details>")
    } else {
        format!("{head}</summary>{eol}{eol}{selected}{eol}{eol}</details>")
    };
    block(b, &body, head.len(), 0)
}

pub(crate) fn footnote(b: &Buffer) -> Change {
    let n = marklore_core::footnotes::next_footnote_number_in_text(&b.text);
    let at = b.sel().end;
    let ref_str = format!("[^{n}]");
    let def_str = format!("[^{n}]: ");
    let trimmed_tail = b.text[at..].trim_end_matches(['\r', '\n']);
    let had_eol = b.text.ends_with('\n');
    let mut insert = String::new();
    insert.push_str(&ref_str);
    if !trimmed_tail.is_empty() {
        insert.push_str(trimmed_tail);
    }
    insert.push_str(b.eol);
    insert.push_str(b.eol);
    insert.push_str(&def_str);
    let caret_offset = insert.len();
    if had_eol {
        insert.push_str(b.eol);
    }
    change(at..b.text.len(), insert, caret_offset, 0)
}

pub(super) fn frontmatter(text: &str) -> (usize, Option<Change>) {
    if let Some(front) = marklore_core::properties::split_front(text) {
        return (front.to, None);
    }
    let bom = text.strip_prefix('\u{feff}').map_or(0, |rest| text.len() - rest.len());
    let eol = eol_of(text);
    let open = format!("---{eol}");
    let place = format!("{open}{eol}---{eol}{eol}");
    // The place made here before, with nothing written in it yet, is that place.
    let made = text[bom..].starts_with(&place);
    let at = bom + open.len();
    (at, (!made).then(|| change(bom..bom, place, open.len(), 0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sourceedit::{Format, format};

    fn applied(text: &str, c: Change) -> String {
        let mut out = text.to_string();
        out.replace_range(c.range, &c.insert);
        out
    }

    #[test]
    fn line_commands_use_the_existing_markdown_and_eols() {
        let mut b = Buffer::new("\u{feff}uno\r\n* dos\n\nkeep  \n".into());
        b.head = b.starts[3];
        assert_eq!(
            applied(&b.text, structure(&b, Structure::Ordered)),
            "\u{feff}1. uno\r\n2. dos\n\nkeep  \n"
        );
        assert_eq!(
            applied(&b.text, structure(&b, Structure::Task)),
            "\u{feff}- [ ] uno\r\n- [ ] dos\n\nkeep  \n"
        );
        assert_eq!(
            applied(&b.text, structure(&b, Structure::Bullet)),
            "\u{feff}- uno\r\n- dos\n\nkeep  \n"
        );
        assert_eq!(
            applied(&b.text, structure(&b, Structure::Quote)),
            "\u{feff}> uno\r\n> * dos\n\nkeep  \n"
        );
        b.head = 6;
        assert_eq!(
            applied(&b.text, heading(&b, 6)),
            "\u{feff}###### uno\r\n* dos\n\nkeep  \n"
        );
    }

    #[test]
    fn inline_math_strike_and_paint_wrap_content() {
        let mut b = Buffer::new("> line\r\n- two\r\n".into());
        assert_eq!(
            applied(&b.text, format(&b.text, 2, 6, Format::Strike)),
            "> ~~line~~\r\n- two\r\n"
        );
        assert_eq!(
            applied(&b.text, format(&b.text, 2, 2, Format::InlineMath)),
            "> $x$line\r\n- two\r\n"
        );
        b.head = b.text.len();
        let hex = "#246d5d";
        assert_eq!(
            applied(&b.text, paint(&b, PaintKind::Color, Some(hex))),
            "> <span style=\"color: #246d5d\">line</span>\r\n- <span style=\"color: #246d5d\">two</span>\r\n"
        );
        let b = Buffer::new(String::new());
        let c = paint(&b, PaintKind::Highlight, Some(hex));
        assert_eq!(
            c.insert,
            format!(
                "<mark style=\"background-color: {hex}; color: {}\">文字</mark>",
                marklore_core::htmlmark::highlight_ink(hex)
            )
        );
    }

    #[test]
    fn insert_forms_write_markdown_and_select_the_editable_content() {
        let mut b = Buffer::new("keep  \r\n\r\nkeep too\r\n".into());
        b.anchor = b.starts[1];
        b.head = b.anchor;
        let new = table(shape(2, 2, true, false), b.eol).unwrap();
        let table = new.markdown;
        assert_eq!(table, "| 列 1 | 列 2 |\r\n| --- | --- |\r\n|   |   |");
        let c = block(&b, &table, new.offset, new.select);
        let at = c.anchor..c.head;
        let text = applied(&b.text, c);
        assert_eq!(text, format!("keep  \r\n\r\n{table}\r\n\r\nkeep too\r\n"));
        assert_eq!(&text[at], "列 1");
        assert!(super::table(shape(13, 1, true, false), b.eol).is_none());
        assert!(super::table(shape(1, 31, true, false), b.eol).is_none());
        assert!(super::table(shape(1, 0, false, false), b.eol).is_none());
        assert_eq!(
            code("rust", "one ``` two", "\n"),
            ("````rust\none ``` two\n````".to_string(), 9)
        );
        assert_eq!(
            applied("text", block(&Buffer::new("text".into()), "---", 3, 0)),
            "---\n\ntext"
        );
        assert_eq!(
            applied(
                "text",
                block(&Buffer::new("text".into()), "$$\nx^2\n$$", 3, 3)
            ),
            "$$\nx^2\n$$\n\ntext"
        );
        let dest = destination("sub dir/文.md#题").unwrap();
        assert_eq!(
            applied("", link(&Buffer::new("".into()), "[文]", &dest)),
            "[\\[文\\]](<sub%20dir/文.md#题>)"
        );
        assert!(destination("javascript:alert(0)").is_none());
        assert!(language("r\nnext").is_none());
    }

    #[test]
    fn source_properties_keep_the_bom_and_edit_the_yaml() {
        let text = "\u{feff}body  \r\n";
        let (at, c) = frontmatter(text);
        let with_front = applied(text, c.unwrap());
        assert_eq!(with_front, "\u{feff}---\r\n\r\n---\r\n\r\nbody  \r\n");
        assert_eq!(&with_front[at..at + 2], "\r\n");
        let (at_existing, c) = frontmatter(&with_front);
        assert_eq!(at_existing, at);
        assert!(c.is_none());
    }

    /// Pressed again before anything is written there, it goes to the same
    /// place; what is written there is the front matter.
    #[test]
    fn source_properties_find_the_place_they_made() {
        for text in ["body\n", "---\n---\n\nbody\n", ""] {
            let (at, c) = frontmatter(text);
            let made = applied(text, c.unwrap());
            let (again, c) = frontmatter(&made);
            assert_eq!(again, at, "{made:?}");
            assert!(c.is_none(), "{made:?}");
            let typed = format!("{}a: 1{}", &made[..at], &made[at..]);
            assert_eq!(marklore_core::properties::split_front(&typed).unwrap().yaml, "a: 1");
            let (end, c) = frontmatter(&typed);
            assert_eq!(end, at + "a: 1".len(), "{typed:?}");
            assert!(c.is_none() && typed.ends_with(text), "{typed:?}");
        }
    }

    #[test]
    fn source_details_wraps_selection_and_places_caret_in_summary() {
        let mut b = Buffer::new("para\n".into());
        b.anchor = 5;
        b.head = 5;
        let c = details(&b);
        let text = applied(&b.text, c.clone());
        assert_eq!(text, "para\n\n<details>\n<summary></summary>\n\n</details>\n");
        assert_eq!(c.anchor, "para\n\n<details>\n<summary>".len());
        assert_eq!(c.head, c.anchor);

        let mut b2 = Buffer::new("one\ntwo\n".into());
        b2.anchor = 0;
        b2.head = 7;
        let c2 = details(&b2);
        let text2 = applied(&b2.text, c2.clone());
        assert_eq!(text2, "<details>\n<summary></summary>\n\none\ntwo\n\n</details>\n\n");
        assert_eq!(c2.anchor, "<details>\n<summary>".len());
    }

    #[test]
    fn source_footnote_inserts_ref_and_appends_definition() {
        let mut b = Buffer::new("Hello world.\n".into());
        b.anchor = 12;
        b.head = 12;
        let c = footnote(&b);
        let text = applied(&b.text, c.clone());
        assert_eq!(text, "Hello world.[^1]\n\n[^1]: \n");
        assert_eq!(c.anchor, "Hello world.[^1]\n\n[^1]: ".len());

        let mut b2 = Buffer::new("Hello[^1] and more.\n\n[^1]: First.\n".into());
        b2.anchor = 19;
        b2.head = 19;
        let c2 = footnote(&b2);
        let text2 = applied(&b2.text, c2);
        assert_eq!(text2, "Hello[^1] and more.[^2]\n\n[^1]: First.\n\n[^2]: \n");
    }

    fn shape(columns: usize, rows: usize, header: bool, row_header: bool) -> TableShape {
        TableShape { columns, rows, header, row_header }
    }

    /// The four header × first-column combinations: the Markdown, the cell
    /// the caret goes to and the text it selects there.
    #[test]
    fn table_shapes_write_headers_and_place_the_caret() {
        let cases = [
            (true, false, "| 列 1 | 列 2 |\n| --- | --- |\n|   |   |\n|   |   |", (0, 0), "列 1"),
            (false, false, "|   |   |\n| --- | --- |\n|   |   |\n|   |   |\n|   |   |", (1, 0), ""),
            (true, true, "| 列 1 | 列 2 |\n| --- | --- |\n| **行 1** |   |\n| **行 2** |   |", (0, 0), "列 1"),
            (false, true, "|   |   |\n| --- | --- |\n| **行 1** |   |\n| **行 2** |   |\n| **行 3** |   |", (1, 0), "行 1"),
        ];
        for (header, row_header, md, cell, selected) in cases {
            let new = table(shape(2, 3, header, row_header), "\n").unwrap();
            assert_eq!(new.markdown, md, "header {header}, first column {row_header}");
            assert_eq!(new.cell, cell);
            assert_eq!(&new.markdown[new.offset..new.offset + new.select], selected);
            // The caret of an empty cell sits inside it.
            assert!(new.markdown[..new.offset].ends_with("| ") || new.markdown[..new.offset].ends_with("| **"));
            let parsed = marklore_core::table::Table::parse(&new.markdown).unwrap();
            assert_eq!(parsed.header_is_blank(), !header);
            assert_eq!(parsed.first_column_is_row_header(), row_header);
        }
        // CRLF moves the body's offsets by the line ends.
        let crlf = table(shape(1, 1, false, true), "\r\n").unwrap();
        assert_eq!(&crlf.markdown[crlf.offset..crlf.offset + crlf.select], "行 1");
        // One row with a header is the header alone.
        assert_eq!(table(shape(2, 1, true, false), "\n").unwrap().markdown, "| 列 1 | 列 2 |\n| --- | --- |");
    }
}
