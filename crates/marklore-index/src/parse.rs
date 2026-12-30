//! desktop/link-index.mjs `parseNote`: a note's links to local notes and its
//! anchors, read from the Markdown source. Heading anchors come from
//! `marklore_core::slug`, shared with the editor and export.

use crate::fast;
use crate::js::{self, len16, trim, Offsets};
use crate::paths;
use crate::snippet::{protected_spans, safe_truncate, safe_window};
use fancy_regex::Regex;
use marklore_core::footnotes::{is_footnote_anchor, FootnoteIndex};
use marklore_core::htmltarget::{is_only_link_targets, lone_link_target, old_name, HtmlTarget, TargetLines};
use marklore_core::linktarget::{LinkTarget, ENDS_DESTINATION};
use marklore_core::properties::front_blanked;
use marklore_core::slug::{HeadingAnchorSet, HeadingInfo, HeadingTable};
use marklore_core::Document;
use std::path::Path;
use std::sync::LazyLock;

const SNIPPET_BEFORE: i64 = 90;
const SNIPPET_AFTER: i64 = 150;

pub static LINK: LazyLock<Regex> = LazyLock::new(|| js::re(&format!(
    r#"(!?)\[((?:\\[^\n]|[^[\]\\\n]|\[(?:\\[^\n]|[^\]\\\n])*\])*)\]\([ \t]*(?:(<[^>\n]*>|[^{ENDS_DESTINATION})]+)(?:[ \t]+(?:"[^"\n]*"|'[^'\n]*'))?[ \t]*)?\)"#
)));
pub const ATX_SRC: &str = r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?(?:[ \t]+#+)?[ \t]*$";
pub const FENCE_SRC: &str = r"^ {0,3}(`{3,}|~{3,})";

pub static ATX: LazyLock<Regex> = LazyLock::new(|| js::re(ATX_SRC));
pub static FENCE: LazyLock<Regex> = LazyLock::new(|| js::re(FENCE_SRC));
// The JavaScript pattern, with "\b" after the tag name written out: the name
// is followed by a character that is not a word character.
// <a\b[^>]*>\s*<\/a>  (i)
static EMPTY_A: LazyLock<Regex> = LazyLock::new(|| js::re_i(r"<a(?:>|[^>\w][^>]*>)\s*<\/a>"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| js::re(r"\s+"));
static BOLD_LEAD: LazyLock<Regex> =
    LazyLock::new(|| js::re(r"^\s*(?:[-*+]\s+|\d+[.)]\s+|>\s*)?\*\*(.+?)\*\*"));
static TRAILING: LazyLock<Regex> = LazyLock::new(|| js::re(r"[。．.:：，,；;]+$"));

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub target: String,
    pub fragment: String,
    pub text: String,
    pub line: u32,
    pub column: u32,
    pub section: String,
    pub snippet: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Anchor {
    pub id: String,
    pub heading_kind: bool,
    pub level: u32,
    pub line: u32,
    pub label: Vec<u16>,
    /// Explicit anchors: the section they are in, and the heading they mark.
    pub section: String,
    pub heading: Option<String>,
}

/// Inline code keeps its width but cannot hold links.
fn blank_code(line: &str) -> String {
    let spans = fast::code_span(line);
    if spans.is_empty() {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut last = 0;
    for (a, b) in spans {
        out.push_str(&line[last..a]);
        out.push_str(&" ".repeat(len16(&line[a..b])));
        last = b;
    }
    out.push_str(&line[last..]);
    out
}

/// The first character after up to three spaces (ATX and FENCE need one).
fn lead(line: &str) -> Option<u8> {
    line.bytes().take(4).find(|&b| b != b' ')
}

/// ATX.exec(line)
pub fn atx(line: &str) -> Option<fancy_regex::Captures<'_, str>> {
    if lead(line) != Some(b'#') {
        return None;
    }
    ATX.captures(line).unwrap()
}

/// FENCE.exec(line)
pub fn fence_open(line: &str) -> Option<fancy_regex::Captures<'_, str>> {
    if !matches!(lead(line), Some(b'`' | b'~')) {
        return None;
    }
    FENCE.captures(line).unwrap()
}

// Quick checks before a pattern runs: each needs a character most lines lack.
fn has_tag(s: &str) -> bool {
    memchr::memchr(b'<', s.as_bytes()).is_some()
}

fn drop_empty_a(s: &str) -> String {
    if has_tag(s) {
        js::replace_all(&EMPTY_A, s, "")
    } else {
        s.to_string()
    }
}

fn link_text(text: &str) -> String {
    if memchr::memmem::find(text.as_bytes(), b"](").is_none() {
        return text.to_string();
    }
    LINK.replace_all(text, |c: &fancy_regex::Captures<str>| {
        if c[1].is_empty() {
            c[2].to_string()
        } else {
            String::new()
        }
    })
    .into_owned()
}

pub fn plain_text(text: &str) -> String {
    let t = drop_empty_a(&link_text(text));
    let t = fast::remove(&t, &fast::plain_marks(&t));
    let t = js::replace_all(&SPACES, &t, " ");
    trim(&t).to_string()
}

fn anchor_label(line: &str) -> Vec<u16> {
    let line = drop_empty_a(line);
    let bold = BOLD_LEAD.captures(&line).unwrap();
    let source = match &bold {
        Some(c) => c.get(1).unwrap().as_str(),
        None => line.as_str(),
    };
    let text = js::replace_all(&TRAILING, &plain_text(source), "");
    safe_truncate(&text, 40)
}

fn snippet_around(paragraph: &str, start: i64, end: i64, hit: &str) -> Vec<u16> {
    let clean = |s: &str| drop_empty_a(&link_text(s));
    let sb = js::byte_at16(paragraph, start);
    let eb = js::byte_at16(paragraph, end);
    let before = clean(&paragraph[..sb]);
    let text = format!("{before}{hit}{}", clean(&paragraph[eb..]));
    let u = js::utf16(&text);
    let len = u.len() as i64;
    let from = len16(&before) as i64;
    let to = from + len16(hit) as i64;
    let mut first = 0i64;
    let mut last = len;
    if from > SNIPPET_BEFORE {
        first = from - SNIPPET_BEFORE;
        let stops: Vec<u16> = js::utf16("，。；,.;");
        if let Some(space) = js::slice16(&u, first, first + 30)
            .iter()
            .position(|&c| js::is_ws16(c) || stops.contains(&c))
        {
            first += space as i64 + 1;
        }
    }
    if len - to > SNIPPET_AFTER {
        last = to + SNIPPET_AFTER;
        let tail = js::slice16(&u, to, last);
        let stop = js::last_index_of16(tail, &js::utf16("。")).max(js::last_index_of16(tail, &js::utf16(". ")));
        if stop > 60 {
            last = to + stop + 1;
        }
    }
    let spans = protected_spans(&text);
    (first, last) = safe_window(len, first, last, (from, to), 240, &spans);
    let mut out: Vec<u16> = Vec::new();
    if first > 0 {
        out.push('…' as u16);
    }
    out.extend_from_slice(js::trim_start16(js::slice16(&u, first, from)));
    out.extend(js::utf16("<mark class=\"backlink-hit\">"));
    out.extend(js::utf16(hit));
    out.extend(js::utf16("</mark>"));
    out.extend_from_slice(js::trim_end16(js::slice16(&u, to, last)));
    let ends_stop = js::slice16(&u, 0, last)
        .last()
        .is_some_and(|&c| c == '。' as u16 || c == '.' as u16);
    if last < len && !ends_stop {
        out.push('…' as u16);
    }
    out
}

pub struct Parsed {
    pub links: Vec<Link>,
    pub anchors: Vec<Anchor>,
    pub heading_anchors: HeadingAnchorSet,
    pub footnote_ref_counts: Box<[u32]>,
}

impl Parsed {
    /// Whether `anchor` resolves to an explicit anchor, footnote anchor, or
    /// heading (canonical or unambiguous legacy) in this note.
    pub fn has_anchor(&self, anchor: &str) -> bool {
        has_anchor(&self.anchors, &self.heading_anchors, &self.footnote_ref_counts, anchor)
    }
}

pub(crate) fn has_anchor(
    anchors: &[Anchor],
    headings: &HeadingAnchorSet,
    footnote_ref_counts: &[u32],
    anchor: &str,
) -> bool {
    let explicit = |name: &str| anchors.iter().any(|a| !a.heading_kind && a.id == name);
    explicit(anchor)
        || headings.contains(anchor)
        || is_footnote_anchor(footnote_ref_counts, anchor)
        || old_name(anchor).is_some_and(|name| explicit(&name))
}

/// The headings and jump targets of a note, taken over line by line.
struct Marks<'a> {
    headings: &'a [HeadingInfo],
    targets: &'a [(u32, HtmlTarget)],
    anchors: Vec<Anchor>,
    /// The anchors that wait for the text or the heading they lead to.
    pending: Vec<usize>,
    last: Option<&'a HeadingInfo>,
}

impl Marks<'_> {
    /// Adds the anchors up to `line`, in the order they stand in the note.
    fn read_to(&mut self, line: u32) {
        loop {
            let heading = self.headings.first().filter(|h| h.line <= line);
            let target = self.targets.first().filter(|t| t.0 <= line);
            match (heading, target) {
                (Some(h), t) if t.map_or(true, |t| h.line <= t.0) => {
                    self.anchors.push(Anchor {
                        id: h.id.clone(),
                        heading_kind: true,
                        level: h.level as u32,
                        line: h.line,
                        label: js::utf16(&h.display),
                        section: String::new(),
                        heading: None,
                    });
                    self.last = Some(h);
                    self.headings = &self.headings[1..];
                    self.mark_heading();
                }
                (_, Some((line, target))) => {
                    for id in target.names() {
                        self.pending.push(self.anchors.len());
                        self.anchors.push(Anchor {
                            id: id.to_string(),
                            heading_kind: false,
                            level: 0,
                            line: *line,
                            label: Vec::new(),
                            section: self.section().to_string(),
                            heading: None,
                        });
                    }
                    self.targets = &self.targets[1..];
                }
                _ => return,
            }
        }
    }

    /// The text of the heading read last.
    fn section(&self) -> &str {
        self.last.map_or("", |h| h.display.as_str())
    }

    /// The waiting anchors lead to the heading read last.
    fn mark_heading(&mut self) {
        for a in self.pending.drain(..) {
            self.anchors[a].heading = self.last.map(|h| h.id.clone());
        }
    }

    /// The waiting anchors lead to the text of `line`.
    fn label(&mut self, line: &str) {
        if !self.pending.is_empty() {
            let label = anchor_label(line);
            for a in self.pending.drain(..) {
                self.anchors[a].label = label.clone();
            }
        }
    }
}

pub fn parse_note(text: &str, file: &str) -> Parsed {
    let body = front_blanked(text);
    let lines = marklore_core::properties::split_lines(&body);
    let n = lines.len();
    let mut links = Vec::new();
    let doc = Document::open(text);
    let heading_table = HeadingTable::from_doc_and_source(&doc, text);
    let footnote_ref_counts: Box<[u32]> = FootnoteIndex::build(&doc)
        .entries
        .iter()
        .map(|e| e.refs.len() as u32)
        .collect();
    let headings = heading_table.headings();
    let target_lines = TargetLines::of(&doc, text);
    let mut marks = Marks {
        headings,
        targets: &target_lines.targets,
        anchors: Vec::new(),
        pending: Vec::new(),
        last: None,
    };
    // Those of blocks that hold jump targets and nothing to read.
    let mut alone = vec![false; n];
    for &(a, b) in &target_lines.alone {
        let b = (b as usize).min(n);
        alone[(a as usize - 1).min(b)..b].fill(true);
    }
    let mut heading_lines = vec![false; n];
    // Those of headings that stand in no quote, list, fold or column.
    let mut own_lines = vec![false; n];
    for h in headings {
        let a = (h.line as usize).saturating_sub(1);
        let b = (h.end_line as usize).saturating_sub(1).min(n.saturating_sub(1));
        if a < n {
            heading_lines[a..=b].fill(true);
            if h.path.steps.is_empty() {
                own_lines[a..=b].fill(true);
            }
        }
    }
    // Paragraph boundaries for snippets: blank lines, headings and fences.
    let bound: Vec<bool> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| trim(l).is_empty() || heading_lines[i] || fence_open(l).is_some())
        .collect();
    let boundary = |i: usize| i >= n || bound[i];
    let mut code = vec![false; n];
    let mut fence: Option<String> = None;
    for i in 0..n {
        let open = fence_open(lines[i]);
        let open = open.as_ref().map(|c| c.get(1).unwrap().as_str());
        if let Some(f) = &fence {
            code[i] = true;
            if let Some(o) = open {
                if o.as_bytes()[0] == f.as_bytes()[0] && o.len() >= f.len() {
                    fence = None;
                }
            }
            continue;
        }
        if let Some(o) = open {
            fence = Some(o.to_string());
            code[i] = true;
        }
    }
    let mut i = 0;
    while i < n {
        if code[i] {
            i += 1;
            continue;
        }
        let line = lines[i];
        marks.read_to(i as u32 + 1);
        if own_lines[i] {
            marks.mark_heading();
            i += 1;
            continue;
        }
        let stripped = blank_code(line);
        let only_anchors = alone[i] || is_only_link_targets(&stripped) || lone_link_target(&stripped).is_some();
        if !only_anchors && !trim(line).is_empty() {
            marks.label(line);
        }
        let offsets = Offsets::new(&stripped);
        for c in LINK.captures_iter(stripped.as_str()) {
            let c = c.unwrap();
            if !c[1].is_empty() {
                continue;
            }
            // `[x]()` has no target to match.
            let link = LinkTarget::written(c.get(3).map_or("", |target| target.as_str()));
            let Some(target) = link.file(Path::new(file)).filter(|_| link.names_a_note()) else {
                continue;
            };
            let fragment = link.anchor.unwrap_or_default();
            let mut top = i;
            let mut bottom = i;
            while top > 0 && !boundary(top - 1) && !code[top - 1] {
                top -= 1;
            }
            while bottom + 1 < n && !boundary(bottom + 1) && !code[bottom + 1] {
                bottom += 1;
            }
            let before = lines[top..i].join(" ");
            let offset = if before.is_empty() { 0 } else { len16(&before) as i64 + 1 };
            let paragraph = lines[top..=bottom].join(" ");
            let m = c.get(0).unwrap();
            let at = offsets.at(m.start());
            let end = offsets.at(m.end());
            links.push(Link {
                target: paths::resolve(&[&target.to_string_lossy()]),
                fragment,
                text: c[2].to_string(),
                line: i as u32 + 1,
                column: at as u32 + 1,
                section: marks.section().to_string(),
                snippet: snippet_around(&paragraph, offset + at, offset + end, &c[2]),
            });
        }
        i += 1;
    }
    marks.read_to(u32::MAX);
    let anchors = marks.anchors;
    let heading_anchors = heading_table.into_anchor_set();
    Parsed { links, anchors, heading_anchors, footnote_ref_counts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_core::slug::heading_slug;

    #[test]
    fn note_lines_count_lone_cr_in_headings_and_links() {
        assert_eq!(marklore_core::properties::split_lines("a\r\nb\nc\r"), vec!["a", "b", "c", ""]);
        let parsed = parse_note("# Here\r\r[link](Note.md)\r", "Index.md");
        assert_eq!(parsed.anchors.len(), 1);
        assert_eq!(parsed.links[0].line, 3);
    }

    #[test]
    fn targets_in_a_heading_lead_to_it() {
        let parsed = parse_note("a\n\n## <a id='in' name=\"old\"></a>B\n\n<a id=\"own\"></a>\ntext\n", "n.md");
        let got: Vec<_> = parsed
            .anchors
            .iter()
            .filter(|a| !a.heading_kind)
            .map(|a| (a.id.as_str(), a.line, String::from_utf16_lossy(&a.label), a.heading.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("in", 3, String::new(), Some("b")),
                ("old", 3, String::new(), Some("b")),
                ("own", 5, "text".to_string(), None),
            ]
        );
    }

    #[test]
    fn slugs() {
        assert_eq!(heading_slug("Parseval's identity"), "parsevals-identity");
        assert_eq!(heading_slug("Lemma B.7 — Hoeffding’s Lemma"), "lemma-b7-hoeffdings-lemma");
        assert_eq!(heading_slug("常用 性质"), "常用-性质");
        assert_eq!(heading_slug("!!!"), "section");
        let ids = |md: &str| -> Vec<String> {
            parse_note(md, "n.md")
                .anchors
                .into_iter()
                .filter(|a| a.heading_kind)
                .map(|a| a.id)
                .collect()
        };
        assert_eq!(ids("# 定义\n\n# 定义\n"), vec!["定义", "定义-1"]);
        assert_eq!(ids("# A\n\n# A-1\n\n# A\n\n# A\n"), vec!["a", "a-1", "a-2", "a-3"]);
    }

    #[test]
    fn links_and_anchors() {
        let note = [
            "# Sep 29 — Hoeffding’s Lemma",
            "",
            "此前的 [Hoeffding 不等式](./Sep01.md#hoeffding)控制样本平均偏离期望的概率。",
            "",
            "<a id=\"hoeffding-lemma\"></a>",
            "",
            "## Lemma B.7 — Hoeffding’s Lemma",
            "",
            "<a id=\"erm\"></a>",
            "",
            "**Definition（ERM）。** 经验风险最小化选取 $h_S$，见 [Sep27](Sep27.md)。",
            "",
            "```markdown",
            "[not a link](Ignored.md)",
            "```",
            "",
            "Code `[inline](Nope.md)`, an ![image](pic.md), [web](https://example.com) and [mail](mailto:a@b.c).",
            "",
            "Setext heading",
            "--------------",
            "",
            "Back to [the lemma](#hoeffding-lemma) and [space](<My Note.md#Part%20Two>).",
        ]
        .join("\n");
        let file = if cfg!(windows) { "C:\\kb\\Sep29.md" } else { "/kb/Sep29.md" };
        let p = parse_note(&note, file);
        let got: Vec<_> = p
            .links
            .iter()
            .map(|l| (paths::basename(&l.target), l.fragment.clone(), l.text.clone(), l.line))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Sep01.md".into(), "hoeffding".into(), "Hoeffding 不等式".into(), 3),
                ("Sep27.md".into(), "".into(), "Sep27".into(), 11),
                ("Sep29.md".into(), "hoeffding-lemma".into(), "the lemma".into(), 22),
                ("My Note.md".into(), "Part Two".into(), "space".into(), 22),
            ]
        );
        assert_eq!(p.links[0].column, 5);
        assert_eq!(p.links[1].section, "Lemma B.7 — Hoeffding’s Lemma");
        let snip = String::from_utf16(&p.links[0].snippet).unwrap();
        assert!(snip.starts_with("此前的 <mark class=\"backlink-hit\">Hoeffding 不等式</mark>控制"), "{snip}");
        let erm = p.anchors.iter().find(|a| a.id == "erm").unwrap();
        assert_eq!(String::from_utf16(&erm.label).unwrap(), "Definition（ERM）");
        let lemma = p.anchors.iter().find(|a| a.id == "hoeffding-lemma").unwrap();
        assert_eq!(lemma.heading.as_deref(), Some("lemma-b7-hoeffdings-lemma"));
        assert!(p.anchors.iter().any(|a| a.id == "setext-heading" && a.level == 2));
    }

    /// The names of `marklore-core`'s table of notes, as links the index keeps.
    #[test]
    fn note_names() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/note-names.tsv");
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            let links = parse_note(&format!("[x]({})\n", row[0]), "note.md").links;
            assert_eq!(!links.is_empty(), row[1] == "yes", "{}", row[0]);
        }
    }

    /// `marklore-core`'s table of link targets, as the index keeps them.
    #[test]
    fn link_targets() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/link-targets.tsv");
        let file = if cfg!(windows) { "C:\\lib\\notes\\main.md" } else { "/lib/notes/main.md" };
        let drive = if cfg!(windows) { "C:\\" } else { "" };
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            let target = if cfg!(windows) { row.get(3) } else { None }.unwrap_or(&row[2]);
            let links = parse_note(&format!("[x]({})\n", row[0]), file).links;
            let found = links.first().map(|l| (l.target.clone(), l.fragment.clone()));
            let want = (*target != "none").then(|| (paths::resolve(&[drive, target]), row[1].to_string()));
            assert_eq!(found, want, "{}", row[0]);
        }
    }

    /// The patterns name the characters that end a target, the readers of
    /// `marklore-core` ask for them: they are the same ones.
    #[test]
    fn a_pattern_ends_a_target_where_the_reader_does() {
        let ends = js::re(&format!("[{ENDS_DESTINATION}]"));
        for c in (0..128u8).map(char::from) {
            let read = marklore_core::linktarget::ends_destination(c);
            assert_eq!(ends.is_match(&c.to_string()).unwrap(), read, "{c:?}");
        }
    }

    #[test]
    fn link_destinations_require_both_angle_brackets() {
        let note = "[x](<)\n\n[x](<a)\n\n[x](<>)\n\n[x](<a.md)\n\n[x](<a.md>)\n";
        let parsed = parse_note(note, "note.md");
        let targets: Vec<_> = parsed.links.iter().map(|l| paths::basename(&l.target)).collect();
        // `<>` names the note itself.
        assert_eq!(targets, ["note.md", "<a.md", "a.md"]);
    }

    /// A link without a path is one of the note to itself, as `[x](#part)` is.
    #[test]
    fn a_link_without_a_path_is_one_to_the_note_itself() {
        let file = if cfg!(windows) { "C:\\kb\\Note.md" } else { "/kb/Note.md" };
        for text in ["[x]()", "[x]( )", "[x](<>)", "[x](#)", "[x](?v=1)", "[x](#part)", "[x](Note.md)"] {
            let links = parse_note(text, file).links;
            let targets: Vec<_> = links.iter().map(|l| l.target.as_str()).collect();
            assert_eq!(targets, [file], "{text}");
        }
    }

    /// Links, anchors and the text around a link come from the body alone, at
    /// their places in the whole file.
    #[test]
    fn front_matter_holds_no_links_and_no_anchors() {
        for end in ["\n", "\r\n"] {
            let note = [
                "---",
                "# In front",
                "related: [In](In.md)",
                "id: <a id=\"front\"></a>",
                "---",
                "See [Out](Out.md).",
                "",
                "# Body",
            ]
            .join(end);
            let parsed = parse_note(&note, "note.md");
            let links: Vec<_> = parsed.links.iter().map(|l| (l.text.as_str(), l.line, l.column)).collect();
            assert_eq!(links, [("Out", 6, 5)]);
            let snippet = String::from_utf16(&parsed.links[0].snippet).unwrap();
            assert_eq!(snippet, "See <mark class=\"backlink-hit\">Out</mark>.");
            let anchors: Vec<_> = parsed.anchors.iter().map(|a| (a.id.as_str(), a.line)).collect();
            assert_eq!(anchors, [("body", 8)]);
        }
    }

    /// `marklore-core`'s table of moved entries: a link the rewriter wrote is
    /// one to the new place for the index.
    #[test]
    fn moved_paths() {
        use marklore_core::treeops::{CaseTwins, rewrite_links};
        let table = include_str!("../../marklore-core/tests/fixtures/rules/moved-paths.tsv");
        let lib = Path::new("/lib");
        let twins = CaseTwins::read::<&Path>([]).with(lib, "a.md").with(lib, "box");
        let steps = ["A.md", "Box", "Long.md"].map(|name| (format!("/lib/{name}"), format!("/lib/Done/{name}")));
        let file = if cfg!(windows) { "C:\\lib\\main.md" } else { "/lib/main.md" };
        let root = if cfg!(windows) { "C:\\lib" } else { "/lib" };
        for row in table.lines().skip(1) {
            let (path, after) = row.split_once('\t').unwrap();
            let text = format!("[x]({path})\n");
            let moved = rewrite_links(&text, "/lib/main.md", "/lib/main.md", &steps, &twins, &[]).text;
            let targets: Vec<_> = parse_note(&moved, file).links.into_iter().map(|l| l.target).collect();
            // The index keeps links to notes only.
            let want = marklore_core::treeops::is_markdown_path(after).then(|| paths::resolve(&[root, after]));
            assert_eq!(targets, Vec::from_iter(want), "{path}");
        }
        // The same for a name with a space of another script.
        let step = [("/lib/A.md".to_string(), "/lib/项目　计划.md".to_string())];
        let renamed = rewrite_links("[x](A.md)", "/lib/main.md", "/lib/main.md", &step, &twins, &[]).text;
        let targets: Vec<_> = parse_note(&renamed, file).links.into_iter().map(|l| l.target).collect();
        assert_eq!(targets, [paths::resolve(&[root, "项目　计划.md"])], "{renamed}");
    }

    #[test]
    fn escaped_brackets_in_link_labels() {
        let note = [
            "# Escaped Labels",
            "",
            r"See [A \] B](Hub.md), [A [nested \] x] B](Sub.md), and [Trailing \\](End.md).",
        ]
        .join("\n");
        let file = if cfg!(windows) { "C:\\kb\\Note.md" } else { "/kb/Note.md" };
        let p = parse_note(&note, file);
        let got: Vec<_> = p
            .links
            .iter()
            .map(|l| (paths::basename(&l.target), l.text.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Hub.md".into(), r"A \] B".into()),
                ("Sub.md".into(), r"A [nested \] x] B".into()),
                ("End.md".into(), r"Trailing \\".into()),
            ]
        );
    }
}
