//! Unified diffs as read-only Markdown, with byte offsets back into the patch.

use std::ops::Range;

use crate::i18n::tf;

pub fn is_diff_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("diff") || ext.eq_ignore_ascii_case("patch")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    File,
    Meta,
    Hunk,
    Add,
    Delete,
    Note,
    Context,
}

pub struct Line {
    /// Includes the original newline, if present.
    pub bytes: Range<usize>,
    pub kind: LineKind,
}

const GIT_META: &[&str] = &[
    "index ",
    "new file mode",
    "deleted file mode",
    "old mode",
    "new mode",
    "similarity index",
    "rename ",
    "copy ",
];

fn starts_with_any(line: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| line.starts_with(p))
}

fn hunk_counts(line: &str) -> Option<(i64, i64)> {
    fn count(range: &str) -> Option<i64> {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        (digits(start) && digits(count)).then(|| count.parse().unwrap_or(i64::MAX))
    }
    let (old, tail) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = tail.split_once(" @@")?;
    Some((count(old)?, count(new)?))
}

fn content_kind(line: &str) -> LineKind {
    match line.as_bytes().first() {
        Some(b'+') => LineKind::Add,
        Some(b'-') => LineKind::Delete,
        Some(b'\\') => LineKind::Note,
        _ => LineKind::Context,
    }
}

pub fn lines(text: &str) -> impl Iterator<Item = Line> + '_ {
    let mut input = text.split_inclusive('\n').peekable();
    let mut previous = "";
    let mut offset = 0;
    let (mut old, mut new) = (0, 0);
    std::iter::from_fn(move || {
        let raw = input.next()?;
        let line = raw.trim_end_matches(['\r', '\n']);
        let bytes = offset..offset + raw.len();
        offset = bytes.end;
        let kind = if let Some(counts) = hunk_counts(line) {
            (old, new) = counts;
            LineKind::Hunk
        } else if (old > 0 || new > 0)
            && (line.is_empty() || line.starts_with([' ', '+', '-', '\\']))
        {
            let kind = content_kind(line);
            if !matches!(kind, LineKind::Add | LineKind::Note) {
                old -= 1;
            }
            if !matches!(kind, LineKind::Delete | LineKind::Note) {
                new -= 1;
            }
            kind
        } else {
            (old, new) = (0, 0);
            if line.starts_with("diff ")
                || (line.starts_with("--- ")
                    && input.peek().is_some_and(|next| next.starts_with("+++ "))
                    && !previous.starts_with("diff ")
                    && !starts_with_any(previous, GIT_META))
            {
                LineKind::File
            } else if starts_with_any(line, &GIT_META[..6])
                || starts_with_any(
                    line,
                    &[
                        "--- ",
                        "+++ ",
                        "dissimilarity index",
                        "Binary files ",
                        "rename from ",
                        "rename to ",
                        "copy from ",
                        "copy to ",
                    ],
                )
            {
                LineKind::Meta
            } else if line.starts_with("@@") {
                LineKind::Hunk
            } else {
                content_kind(line)
            }
        };
        previous = line;
        Some(Line { kind, bytes })
    })
}

fn longest_ticks(text: &str) -> usize {
    text.as_bytes()
        .split(|&byte| byte != b'`')
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0)
}

fn code_span(value: &str) -> String {
    let ticks = "`".repeat(longest_ticks(value) + 1);
    let pad = if value.starts_with('`') || value.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{value}{pad}{ticks}")
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return value.to_owned();
    };
    decode_quoted(inner).unwrap_or_else(|| inner.to_owned())
}

fn decode_quoted(value: &str) -> Option<String> {
    fn hex(chars: &mut impl Iterator<Item = char>) -> Option<u16> {
        (0..4).try_fold(0, |n, _| Some(n * 16 + chars.next()?.to_digit(16)? as u16))
    }
    let mut chars = value.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next()? {
                c @ ('"' | '/' | '\\') => c,
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => {
                    let first = hex(&mut chars)?;
                    let second = if (0xd800..=0xdbff).contains(&first) {
                        if chars.next()? != '\\' || chars.next()? != 'u' {
                            return None;
                        }
                        Some(hex(&mut chars)?)
                    } else {
                        None
                    };
                    char::decode_utf16(std::iter::once(first).chain(second))
                        .next()?
                        .ok()?
                }
                _ => return None,
            },
            '"' | '\x00'..='\x1f' => return None,
            _ => c,
        });
    }
    Some(out)
}

fn clean_path(value: &str) -> String {
    let path = unquote(value.split('\t').next().unwrap_or_default().trim());
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(&path)
        .to_owned()
}

fn git_paths(line: &str) -> Option<(&str, &str)> {
    let paths = line
        .strip_prefix("diff --git ")?
        .trim_start_matches('"')
        .strip_prefix("a/")?;
    let (from, to) = paths.match_indices(' ').find_map(|(at, _)| {
        let to = paths[at + 1..].trim_start_matches('"').strip_prefix("b/")?;
        Some((paths[..at].trim_end_matches('"'), to.trim_end_matches('"')))
    })?;
    (!from.is_empty() && !to.is_empty()).then_some((from, to))
}

fn title(text: &str, lines: &[Line]) -> String {
    use LineKind::*;
    let (mut from, mut to, mut rename_from, mut rename_to) = (None, None, None, None);
    let (mut added, mut removed) = (0, 0);
    let line_text = |line: &Line| text[line.bytes.clone()].trim_end_matches(['\r', '\n']);
    for line in lines {
        let value = line_text(line);
        match line.kind {
            Add => added += 1,
            Delete => removed += 1,
            File | Meta => {
                if let Some(v) = value.strip_prefix("--- ") {
                    from.get_or_insert_with(|| clean_path(v));
                } else if let Some(v) = value.strip_prefix("+++ ") {
                    to.get_or_insert_with(|| clean_path(v));
                } else if let Some(v) = value.strip_prefix("rename from ") {
                    rename_from = Some(unquote(v));
                } else if let Some(v) = value.strip_prefix("rename to ") {
                    rename_to = Some(unquote(v));
                }
            }
            _ => {}
        }
    }
    let first = line_text(&lines[0]);
    if from.is_none()
        && to.is_none()
        && let Some((a, b)) = git_paths(first)
    {
        (from, to) = (Some(a.to_owned()), Some(b.to_owned()));
    }
    let from = from.as_deref().unwrap_or_default();
    let to = to.as_deref().unwrap_or_default();
    let mut heading = match (rename_from.as_deref(), rename_to.as_deref()) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
            format!("{} → {}", code_span(a), code_span(b))
        }
        _ if from == "/dev/null" => tf!("{} · 新文件", code_span(to)),
        _ if to == "/dev/null" => tf!("{} · 已删除", code_span(from)),
        _ => code_span(
            [to, from, first]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or_default(),
        ),
    };
    if added != 0 {
        heading.push_str(&format!(" · +{added}"));
    }
    if removed != 0 {
        let separator = if added == 0 { " · " } else { " " };
        heading.push_str(&format!("{separator}−{removed}"));
    }
    heading
}

struct Segment {
    at: usize,
    from: usize,
    length: usize,
}

#[derive(Default)]
pub struct DiffDocument {
    pub markdown: String,
    pub files: usize,
    segments: Vec<Segment>,
}

impl DiffDocument {
    fn generated(&mut self, text: &str, from: usize) {
        self.segments.push(Segment {
            at: self.markdown.len(),
            from,
            length: 0,
        });
        self.markdown.push_str(text);
    }

    fn block(&mut self, text: &str, bytes: Range<usize>, fence: &str, language: &str) {
        let source = &text[bytes.clone()];
        self.generated(&format!("{fence}{language}\n"), bytes.start);
        self.segments.push(Segment {
            at: self.markdown.len(),
            from: bytes.start,
            length: bytes.len(),
        });
        self.markdown.push_str(source);
        let newline = if source.ends_with('\n') { "" } else { "\n" };
        self.generated(&format!("{newline}{fence}\n\n"), bytes.end);
    }

    /// Synthetic text maps to the start or end of its original section.
    pub fn source_offset(&self, position: usize) -> usize {
        let index = self.segments.partition_point(|part| part.at <= position);
        self.segments[..index]
            .last()
            .map_or(0, |part| part.from + (position - part.at).min(part.length))
    }
}

pub fn document(text: &str) -> DiffDocument {
    let lines: Vec<_> = lines(text).collect();
    let starts: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| (line.kind == LineKind::File).then_some(i))
        .collect();
    let offset = |i| {
        lines
            .get(i)
            .map_or(text.len(), |line: &Line| line.bytes.start)
    };
    let mut doc = DiffDocument {
        files: starts.len(),
        ..Default::default()
    };
    let fence = "`".repeat(longest_ticks(text).max(2) + 1);
    let preamble = offset(starts.first().copied().unwrap_or(lines.len()));
    if !text[..preamble].trim().is_empty() {
        let language = if starts.is_empty() && lines.iter().any(|l| l.kind == LineKind::Hunk) {
            "diff"
        } else {
            ""
        };
        doc.block(text, 0..preamble, &fence, language);
    }
    for (i, &start) in starts.iter().enumerate() {
        let stop = starts.get(i + 1).copied().unwrap_or(lines.len());
        let title = title(text, &lines[start..stop]);
        doc.generated(&format!("## {title}\n\n"), offset(start));
        doc.block(text, offset(start)..offset(stop), &fence, "diff");
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;
    use LineKind::*;

    const GIT: &str = concat!(
        "diff --git a/src/app.js b/src/app.js\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/app.js\n",
        "+++ b/src/app.js\n",
        "@@ -1,4 +1,4 @@\n",
        " keep\n",
        "--- a removed line that starts with two dashes\n",
        "+++ an added line that starts with two pluses\n",
        " keep\n",
        "\\ No newline at end of file\n",
        "diff --git a/README.md b/README.md\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/README.md\n",
        "@@ -0,0 +1,2 @@\n",
        "+# Title\n",
        "+`code` and ```fences```\n",
    );

    #[test]
    fn recognizes_diff_and_patch_names() {
        assert!(is_diff_name("fix.diff") && is_diff_name("C:/x/0001-fix.PATCH"));
        assert!(!is_diff_name("notes.md") && !is_diff_name("diff.txt"));
    }

    #[test]
    fn hunks_can_contain_header_lookalikes() {
        assert_eq!(
            lines(GIT).map(|line| line.kind).collect::<Vec<_>>(),
            [
                File, Meta, Meta, Meta, Hunk, Context, Delete, Add, Context, Note, File, Meta,
                Meta, Meta, Hunk, Add, Add,
            ]
        );
    }

    #[test]
    fn wrong_hunk_counts_fall_back_to_line_prefixes() {
        let text = [
            "--- a/x",
            "+++ b/x",
            "@@ -1 +1 @@",
            "-old",
            "+new",
            "+more than the count said",
            " context",
            "@@ -10,99 +10,99 @@",
            "-gone",
            "diff --git a/y b/y",
        ]
        .join("\n");
        assert_eq!(
            lines(&text).map(|l| l.kind).collect::<Vec<_>>(),
            [
                File, Meta, Hunk, Delete, Add, Add, Context, Hunk, Delete, File,
            ]
        );
    }

    #[test]
    fn line_ranges_keep_literal_text_and_newlines_for_copy() {
        // The native renderer draws text, so there is no HTML escaping step.
        let text = "+<b>&\n-old\n x\n";
        let parts: Vec<_> = lines(text).map(|l| (l.kind, &text[l.bytes])).collect();
        assert_eq!(
            parts,
            [(Add, "+<b>&\n"), (Delete, "-old\n"), (Context, " x\n")]
        );
        assert_eq!(lines("+a").next().unwrap().bytes, 0..2);
    }

    #[test]
    fn one_section_per_file_with_offsets_into_the_patch() {
        let doc = document(GIT);
        assert_eq!(doc.files, 2);
        assert_eq!(
            doc.markdown
                .lines()
                .filter(|l| l.starts_with("## "))
                .collect::<Vec<_>>(),
            ["## `src/app.js` · +1 −1", "## `README.md` · 新文件 · +2"]
        );
        assert!(doc.markdown.lines().any(|l| l == "````diff"));
        for (rendered, original) in [
            ("@@ -0,0 +1,2 @@", "@@ -0,0 +1,2 @@"),
            ("## `README.md`", "diff --git a/README.md"),
        ] {
            assert_eq!(
                doc.source_offset(doc.markdown.find(rendered).unwrap()),
                GIT.find(original).unwrap()
            );
        }
        assert_eq!(doc.source_offset(0), 0);
        assert_eq!(doc.source_offset(doc.markdown.len()), GIT.len());
    }

    #[test]
    fn format_patch_preamble_renames_and_deletes() {
        let text = [
            "From 1234 Mon Sep 17 00:00:00 2001",
            "Subject: [PATCH] Rename",
            "",
            "---",
            " a.txt | 0",
            "",
            "diff --git a/old name.txt b/new name.txt",
            "similarity index 100%",
            "rename from old name.txt",
            "rename to new name.txt",
            "diff --git a/gone.txt b/gone.txt",
            "deleted file mode 100644",
            "--- a/gone.txt",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-bye",
        ]
        .join("\n");
        let doc = document(&text);
        assert!(doc.markdown.starts_with("```\nFrom 1234"));
        assert!(
            doc.markdown
                .contains("\n## `old name.txt` → `new name.txt`\n")
        );
        assert!(doc.markdown.contains("\n## `gone.txt` · 已删除 · −1\n"));
        assert_eq!(
            doc.source_offset(doc.markdown.find("Subject:").unwrap()),
            text.find("Subject:").unwrap()
        );
    }

    #[test]
    fn shows_text_without_file_headers_whole() {
        assert_eq!(
            document("@@ -1 +1 @@\n-a\n+b\n").markdown,
            "```diff\n@@ -1 +1 @@\n-a\n+b\n```\n\n"
        );
        assert_eq!(document("just words").markdown, "```\njust words\n```\n\n");
        assert!(document("").markdown.is_empty());
    }

    #[test]
    fn quoted_paths_crlf_and_multibyte_offsets() {
        let text =
            "--- \"a/旧.md\"\t2026\r\n+++ \"b/新.md\"\t2026\r\n@@ -1 +1 @@\r\n-旧\r\n+新\r\n";
        let doc = document(text);
        assert!(doc.markdown.starts_with("## `新.md` · +1 −1\n"));
        let line = "+新\r\n";
        assert_eq!(
            doc.source_offset(doc.markdown.find(line).unwrap()),
            text.find(line).unwrap()
        );
        assert_eq!(unquote(r#""x\uD83D\uDE00""#), "x😀");
    }
}
