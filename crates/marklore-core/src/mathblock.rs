//! Display formulas (`Block::MathDisplay`, `$$…$$` blocks) opened for
//! editing as the Electron editor does (`src/rich/math.js`, `src/rich/markdown.js`):
//! splitting raw delimiters (`displayParts`), preserving original delimiters
//! (`merge_math`), creating via `$$` + Enter / `$$` + Space, exiting via
//! Shift+Enter (`exitCode`), and removing via Backspace/Delete.

use crate::doc::{Document, Entry};
use crate::edit::{ATOM, Caret, Flat, Step, TextPath, block_at_mut};
use crate::model::{Block, Inline};

/// Opening delimiter, editable TeX body, and closing delimiter of a display
/// formula (`src/rich/math.js::displayParts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayParts {
    pub lead: String,
    pub text: String,
    pub tail: String,
}

/// Splits a raw display formula source into `(lead, text, tail)`, matching
/// Electron's `displayParts`:
/// `/^(\$\$|\\\[)([ \t]*\r?\n)?([\s\S]*?)(\r?\n[ \t]*)?(\$\$|\\\])$/`.
pub fn display_parts(raw: &str) -> DisplayParts {
    let (open, rest) = if let Some(r) = raw.strip_prefix("$$") {
        ("$$", r)
    } else if let Some(r) = raw.strip_prefix("\\\\[") {
        ("\\\\[", r)
    } else if let Some(r) = raw.strip_prefix("\\[") {
        ("\\[", r)
    } else {
        return DisplayParts {
            lead: String::new(),
            text: raw.to_string(),
            tail: String::new(),
        };
    };
    let close = match open {
        "$$" => "$$",
        "\\\\[" => "\\\\]",
        _ => "\\]",
    };
    let Some(mid_and_tail) = rest.strip_suffix(close) else {
        return DisplayParts {
            lead: String::new(),
            text: raw.to_string(),
            tail: String::new(),
        };
    };

    // Optional `[ \t]*\r?\n` immediately after the opening delimiter.
    let mut lead_end = 0usize;
    let bytes = mid_and_tail.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'\r' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'\n' {
        lead_end = i + 1;
    }
    let after_lead = &mid_and_tail[lead_end..];

    // Optional `\r?\n[ \t]*` immediately before the closing delimiter.
    let trimmed_trail = after_lead.trim_end_matches([' ', '\t']);
    let tail_start = if let Some(before) = crate::strip_eol_opt(trimmed_trail) {
        before.len()
    } else {
        after_lead.len()
    };

    DisplayParts {
        lead: format!("{open}{}", &mid_and_tail[..lead_end]),
        text: after_lead[..tail_start].to_string(),
        tail: format!("{}{close}", &after_lead[tail_start..]),
    }
}

/// Writes an edited `Block::MathDisplay` back using its original delimiter
/// envelope when it came from a file slot. Only the changed middle of the
/// body is replaced, so untouched lines keep their line endings (`markdown.js`
/// `merge`).
pub fn merge_math(origin_source: &str, tex: &str) -> String {
    let parts = display_parts(origin_source);
    let old = parts.text.as_str();
    let norm = old.replace("\r\n", "\n");
    let mut pre = 0;
    for (a, b) in norm.chars().zip(tex.chars()) {
        if a != b {
            break;
        }
        pre += a.len_utf8();
    }
    let mut suf = 0;
    for (a, b) in norm[pre..].chars().rev().zip(tex[pre..].chars().rev()) {
        if a != b {
            break;
        }
        suf += a.len_utf8();
    }
    // Byte `k` of the LF body in `old` (a CRLF counts as its `\n`, from its `\r`).
    let orig = |k: usize| {
        let b = old.as_bytes();
        let mut n = 0;
        for i in 0..b.len() {
            if n == k {
                return i;
            }
            if !(b[i] == b'\r' && b.get(i + 1) == Some(&b'\n')) {
                n += 1;
            }
        }
        b.len()
    };
    let (from, to) = (orig(pre), orig(norm.len() - suf));
    format!("{}{}{}{}{}", parts.lead, &old[..from], &tex[pre..tex.len() - suf], &old[to..], parts.tail)
}

/// `tex` without its blank lines: a display formula read from a file ends at
/// one. A formula with nothing but blanks stays as it is.
pub fn without_blank_lines(tex: &str) -> String {
    if tex.trim().is_empty() {
        return tex.to_string();
    }
    tex.split('\n').filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

impl Document {
    /// Whether `p` addresses an editable `Block::MathDisplay`.
    pub fn is_math_display(&self, p: &TextPath) -> bool {
        p.cell.is_none()
            && matches!(self.node(p), Some(Block::MathDisplay { .. }))
    }

    /// TeX body of the display formula at `p`, if `p` addresses one.
    pub fn math_display_tex(&self, p: &TextPath) -> Option<&str> {
        if !self.is_math_display(p) {
            return None;
        }
        match self.node(p) {
            Some(Block::MathDisplay { tex }) => Some(tex.as_str()),
            _ => None,
        }
    }

    /// Trimmed opening/closing delimiters to display above and below an open
    /// display formula (`CodeView` `dataset.lead` / `dataset.tail`).
    pub fn math_display_delims(&self, p: &TextPath) -> (String, String) {
        if p.steps.is_empty() {
            if let Some(src) = self
                .blocks
                .get(p.block)
                .and_then(|e| e.origin)
                .and_then(|k| self.slots().get(k))
                .and_then(|s| s.text.as_deref())
            {
                let parts = display_parts(src);
                return (parts.lead.trim().to_string(), parts.tail.trim().to_string());
            }
        }
        ("$$".to_string(), "$$".to_string())
    }

    pub(crate) fn math_display_flat(&self, p: &TextPath) -> Option<Flat> {
        Some(Flat::from_code(self.math_display_tex(p)?))
    }

    /// Replaces the TeX inside the display formula at `p`; returns `false` if unchanged.
    pub fn set_math_display_tex(&mut self, p: &TextPath, next_tex: &str) -> bool {
        if !self.is_math_display(p) {
            return false;
        }
        let Some(Block::MathDisplay { tex }) = self.node_mut(p) else {
            return false;
        };
        if tex == next_tex {
            return false;
        }
        *tex = next_tex.to_string();
        true
    }

    /// The formula at `p` is no longer edited in its place: its blank lines
    /// go. One that is as the file holds it keeps its bytes. `true` if it changed.
    pub fn close_math_display(&mut self, p: &TextPath) -> bool {
        let Some(tex) = self.math_display_tex(p) else {
            return false;
        };
        let kept = without_blank_lines(tex);
        if kept == tex || self.matching_slot(p.block).is_some() {
            return false;
        }
        self.set_math_display_tex(p, &kept)
    }

    /// Removes the display formula at `p` (emptied in the editor's popover,
    /// or deleted while selected); a note left with no block gets an empty
    /// paragraph. `false` if `p` is no display formula.
    pub fn remove_math_display(&mut self, p: &TextPath) -> bool {
        if !self.is_math_display(p) {
            return false;
        }
        if p.steps.is_empty() && self.blocks.len() == 1 {
            self.blocks[0] = Entry { block: Block::empty_paragraph(), origin: None };
        } else {
            self.remove_preserving_defs(p);
        }
        true
    }

    /// Turns the display formula at `p` back into an empty paragraph (a
    /// formula just made with `$$` + Enter, left empty).
    pub fn empty_math_display(&mut self, p: &TextPath) -> bool {
        if !self.is_math_display(p) {
            return false;
        }
        if let Some(node) = self.node_mut(p) {
            *node = Block::empty_paragraph();
        }
        self.drop_origin(p);
        true
    }

    /// Replaces the paragraph at `p` with an empty display formula (upgrading
    /// a newly opened `$` popover when a second `$` is typed on an empty line).
    pub fn promote_to_math_display(&mut self, p: &TextPath) -> bool {
        if p.cell.is_some() || !matches!(self.node(p), Some(Block::Paragraph(_))) {
            return false;
        }
        if let Some(node) = self.node_mut(p) {
            *node = Block::MathDisplay { tex: String::new() };
        }
        if p.steps.is_empty() {
            if let Some(entry) = self.blocks.get_mut(p.block) {
                entry.origin = None;
            }
        }
        true
    }

    /// Removes the empty inline math atom at `at` of `p` and replaces/splits `p`
    /// so a `Block::MathDisplay` sits at that point (even when the same line
    /// already holds text or another formula before/after `at`). Returns the
    /// path of the new `Block::MathDisplay`.
    pub fn split_inline_atom_to_math_display(&mut self, p: &TextPath, at: usize) -> Option<TextPath> {
        if p.cell.is_some() {
            return None;
        }
        if !matches!(self.node(p), Some(Block::Paragraph(_) | Block::Heading { .. })) {
            return None;
        }
        let mut left = self.flat(p)?;
        if !matches!(left.atom_at(at), Some(Inline::Math { .. })) {
            return None;
        }
        let mut right = left.split_off(at);
        right.delete(0, ATOM.len_utf8());
        // The spaces around the split point belonged to the line: a paragraph
        // must not start with them (Markdown drops them on the next read) or
        // end with them (two make a hard break).
        let lead = right.text.len() - right.text.trim_start().len();
        right.delete(0, lead);
        let keep = left.text.trim_end().len();
        left.delete(keep, left.text.len());
        let is_details_summary = matches!(p.steps.last(), Some(Step::Details(0)));
        let is_para = matches!(self.node(p), Some(Block::Paragraph(_))) && !is_details_summary;
        let left_empty = left.text.trim().is_empty() && left.atoms.is_empty();
        let right_empty = right.text.trim().is_empty() && right.atoms.is_empty();
        if let Some(entry) = self.blocks.get_mut(p.block) {
            entry.origin = None;
        }
        if is_para && left_empty && right_empty {
            self.replace_block_with(p, vec![Block::MathDisplay { tex: String::new() }]);
            return Some(p.clone());
        }
        if is_para && left_empty {
            self.replace_block_with(
                p,
                vec![Block::MathDisplay { tex: String::new() }, Block::Paragraph(right.to_inlines())],
            );
            return Some(p.clone());
        }
        self.set_flat(p, &left);
        let mut inserted = vec![Block::MathDisplay { tex: String::new() }];
        if !right_empty {
            inserted.push(Block::Paragraph(right.to_inlines()));
        }
        Some(self.insert_blocks_at(p, false, inserted))
    }

    /// Enter at the end of a paragraph reading `$$` turns it into an open
    /// display formula (`src/rich/editor.js::blockOnEnter`).
    pub fn enter_display_math(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        if crate::rules::paragraph_enter_text(self, caret)? != "$$" {
            return None;
        }
        if let Some(node) = self.node_mut(p) {
            *node = Block::MathDisplay { tex: String::new() };
        }
        if p.steps.is_empty() {
            if let Some(entry) = self.blocks.get_mut(p.block) {
                entry.origin = None;
            }
        }
        Some(Caret { path: p.clone(), at: 0 })
    }

    /// Shift+Enter / Mod-Enter inside a display formula creates an empty
    /// paragraph right after it (`src/rich/editor.js::exitCode`).
    pub fn exit_math_display(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        if !self.is_math_display(p) {
            return None;
        }
        match p.steps.last() {
            None => {
                let next_block = p.block + 1;
                self.blocks.insert(
                    next_block,
                    Entry {
                        block: Block::empty_paragraph(),
                        origin: None,
                    },
                );
                Some(Caret {
                    path: TextPath::top(next_block),
                    at: 0,
                })
            }
            Some(&Step::List(item_ix, child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Block::List { items, .. } = block_at_mut(&mut self.blocks[p.block].block, parent)? else {
                    return None;
                };
                items.get_mut(item_ix)?.blocks.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::List(_, c)) = next.steps.last_mut() {
                    *c += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
            Some(&Step::Quote(child_ix) | &Step::Details(child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Some(children) = crate::edit::seq_mut(block_at_mut(&mut self.blocks[p.block].block, parent)?) else {
                    return None;
                };
                children.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::Quote(i) | Step::Details(i)) = next.steps.last_mut() {
                    *i += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
            Some(&Step::Column(col_ix, child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[p.block].block, parent) else {
                    return None;
                };
                cols.get_mut(col_ix)?.blocks.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::Column(_, i)) = next.steps.last_mut() {
                    *i += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{FormatMark, apply_input_rule, insert_text_with_marks, toggle_code_selection, toggle_format_selection};

    #[test]
    fn editing_one_line_keeps_the_line_endings_of_the_others() {
        // Review item 7.
        let mut d = Document::open("\\[\r\nx\r\ny\r\n\\]\r\n");
        let p = TextPath::top(0);
        let tex = d.math_display_tex(&p).unwrap().replace("\r\n", "\n").replacen('x', "x+1", 1);
        d.set_math_display_tex(&p, &tex);
        assert_eq!(d.save(), "\\[\r\nx+1\r\ny\r\n\\]\r\n");
        assert_eq!(merge_math("$$\r\na\r\nb\r\n$$", "a\nc\nb"), "$$\r\na\r\nc\nb\r\n$$");
    }

    #[test]
    fn a_closed_formula_has_no_blank_lines_and_reads_back_the_same() {
        for (src, saved) in [
            ("$$\na\n$$\n\nAfter.\n", "$$\na\nb\n$$\n\nAfter.\n"),
            ("$$\r\na\r\n$$\r\n\r\nAfter.\r\n", "$$\r\na\nb\r\n$$\r\n\r\nAfter.\r\n"),
            ("> $$\n> a\n> $$\n", "> $$\n> a\n> b\n> $$\n"),
        ] {
            let mut d = Document::open(src);
            let p = d.places_in(0).into_iter().find(|p| d.is_math_display(p)).unwrap();
            d.paste(&Caret { path: p.clone(), at: 1 }, "\n\n \t\nb\n");
            assert_eq!(d.math_display_tex(&p), Some("a\n\n \t\nb\n"), "kept while it is typed");
            assert!(d.close_math_display(&p));
            assert_eq!(d.save(), saved);
            assert_eq!(Document::open(saved).math_display_tex(&p), Some("a\nb"));
            assert!(!d.close_math_display(&p));
        }
        assert_eq!(without_blank_lines("a\\\\\n\n  b"), "a\\\\\n  b");
        assert_eq!(without_blank_lines("\n\n"), "\n\n");
    }

    #[test]
    fn a_formula_closed_unchanged_keeps_its_bytes() {
        for src in ["$$\nx\n   $$\n", "> $$\n> x\n>   $$\n"] {
            let mut d = Document::open(src);
            for p in d.places_in(0) {
                assert!(!d.close_math_display(&p), "{src:?}");
            }
            assert_eq!(d.save(), src);
        }
    }

    #[test]
    fn display_formulas_are_removed_or_emptied() {
        let mut d = Document::open("a\n\n$$x$$\n\nb\n");
        assert!(!d.remove_math_display(&TextPath::top(0)));
        assert!(d.remove_math_display(&TextPath::top(1)));
        assert_eq!(d.save(), "a\n\nb\n");
        let mut d = Document::open("$$x$$\n");
        assert!(d.remove_math_display(&TextPath::top(0)));
        assert_eq!(d.blocks.len(), 1);
        assert!(matches!(d.blocks[0].block, Block::Paragraph(_)));
        let mut d = Document::open("- a\n\n  $$x$$\n");
        let p = d.text_paths().into_iter().chain((0..d.blocks.len()).flat_map(|b| d.places_in(b))).find(|p| d.is_math_display(p)).unwrap();
        assert!(d.empty_math_display(&p));
        assert!(!d.is_math_display(&p));
    }

    #[test]
    fn display_parts_matches_electron() {
        assert_eq!(
            display_parts("$$x^2$$"),
            DisplayParts {
                lead: "$$".into(),
                text: "x^2".into(),
                tail: "$$".into(),
            }
        );
        assert_eq!(
            display_parts("$$\n\\frac{a}{b}\n$$"),
            DisplayParts {
                lead: "$$\n".into(),
                text: "\\frac{a}{b}".into(),
                tail: "\n$$".into(),
            }
        );
        assert_eq!(
            display_parts("$$  \r\n  x  \r\n  $$"),
            DisplayParts {
                lead: "$$  \r\n".into(),
                text: "  x  ".into(),
                tail: "\r\n  $$".into(),
            }
        );
        assert_eq!(
            display_parts("\\[\nx+1\n\\]"),
            DisplayParts {
                lead: "\\[\n".into(),
                text: "x+1".into(),
                tail: "\n\\]".into(),
            }
        );
        assert_eq!(
            display_parts("\\begin{align}a&=b\\end{align}"),
            DisplayParts {
                lead: String::new(),
                text: "\\begin{align}a&=b\\end{align}".into(),
                tail: String::new(),
            }
        );
    }

    #[test]
    fn edits_single_and_multiline_and_keeps_untouched_byte_for_byte() {
        let src = "Before.\n\n$$x^2$$\n\n$$\n\\frac{a}{b}\n$$\n\n$$\n\\sum_{i=1}^n i\n$$\n\nAfter.\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        assert_eq!(doc.places_in(1), vec![TextPath::top(1)]);
        assert_eq!(doc.places_in(2), vec![TextPath::top(2)]);

        // Edit single-line formula: keeps single-line delimiters.
        let p1 = TextPath::top(1);
        assert_eq!(doc.math_display_delims(&p1), ("$$".into(), "$$".into()));
        let c1 = doc.insert_text(&Caret { path: p1.clone(), at: 3 }, "+1");
        assert_eq!(c1.at, 5);

        // Edit multi-line formula with Enter: keeps multi-line delimiters, block 3 untouched.
        let p2 = TextPath::top(2);
        let len2 = doc.flat(&p2).unwrap().text.len();
        let c2 = doc.enter(&Caret { path: p2.clone(), at: len2 });
        doc.insert_text(&c2, "c = d");

        let saved = doc.save();
        assert_eq!(
            saved,
            "Before.\n\n$$x^2+1$$\n\n$$\n\\frac{a}{b}\nc = d\n$$\n\n$$\n\\sum_{i=1}^n i\n$$\n\nAfter.\n"
        );

        // Empty single-line formula -> $$$$, empty multi-line -> $$\n\n$$.
        doc.delete_range(&p1, 0, 5);
        let len2_now = doc.flat(&p2).unwrap().text.len();
        doc.delete_range(&p2, 0, len2_now);
        assert_eq!(
            doc.save(),
            "Before.\n\n$$$$\n\n$$\n\n$$\n\n$$\n\\sum_{i=1}^n i\n$$\n\nAfter.\n"
        );
    }

    #[test]
    fn enter_space_create_exit_paste_copy_and_delete() {
        // Create with $$ + Enter
        let mut doc = Document::open("Before.\n\n$$\n\nAfter.\n");
        let c = doc.enter_display_math(&Caret { path: TextPath::top(1), at: 2 }).unwrap();
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        let c = doc.insert_text(&c, "E = mc^2");
        assert_eq!(doc.save(), "Before.\n\n$$\nE = mc^2\n$$\n\nAfter.\n");

        // Exit via Shift+Enter
        let exited = doc.exit_math_display(&c).unwrap();
        assert_eq!(exited, Caret { path: TextPath::top(2), at: 0 });
        doc.insert_text(&exited, "Mid.");
        assert_eq!(doc.save(), "Before.\n\n$$\nE = mc^2\n$$\n\nMid.\n\nAfter.\n");

        // Multi-line paste and copy inside display math
        let p = TextPath::top(1);
        let c = doc.paste(&Caret { path: p.clone(), at: 8 }, "\na + b");
        assert_eq!(c.at, 14);
        assert_eq!(
            doc.copy_markdown(&Caret { path: p.clone(), at: 0 }, &Caret { path: p.clone(), at: 14 }),
            "E = mc^2\na + b"
        );

        // Backspace at start inside display math is isolating (does nothing)
        assert_eq!(doc.join_backward(&Caret { path: p.clone(), at: 0 }), None);

        // Input rules & inline formatting do not apply inside display math
        let mut d2 = Document::open("$$\nx\n$$\n");
        let mp = TextPath::top(0);
        let c = insert_text_with_marks(&mut d2, &Caret { path: mp.clone(), at: 1 }, "$y$ ", None);
        assert!(apply_input_rule(&mut d2, &c, 4).is_none());
        assert!(!toggle_format_selection(
            &mut d2,
            &Caret { path: mp.clone(), at: 0 },
            &Caret { path: mp.clone(), at: 3 },
            FormatMark::Strong
        ));
        assert!(toggle_code_selection(
            &mut d2,
            &Caret { path: mp.clone(), at: 0 },
            &Caret { path: mp.clone(), at: 3 }
        ).is_none());

        // Delete at end of paragraph before display math removes it; Backspace after removes it
        let mut d3 = Document::open("Before.\n\n$$x$$\n\nAfter.\n");
        assert!(d3.delete_at_boundary(&Caret { path: TextPath::top(0), at: 7 }, true).is_some());
        assert_eq!(d3.save(), "Before.\n\nAfter.\n");

        let mut d4 = Document::open("Before.\n\n$$x$$\n\nAfter.\n");
        assert!(d4.delete_at_boundary(&Caret { path: TextPath::top(2), at: 0 }, false).is_some());
        assert_eq!(d4.save(), "Before.\n\nAfter.\n");
    }

    #[test]
    fn split_inline_atom_upgrades_standalone_same_line_and_containers() {
        // Standalone empty inline formula -> in-place display math
        let mut d = Document::open("\n");
        let p = TextPath::top(0);
        let c = crate::rules::insert_inline_formula(&mut d, &Caret { path: p.clone(), at: 0 }, &Caret { path: p, at: 0 }).unwrap();
        let dp = d.split_inline_atom_to_math_display(&c.path, c.at).unwrap();
        assert_eq!(dp, TextPath::top(0));
        assert!(d.is_math_display(&dp));
        d.set_math_display_tex(&dp, "E=mc^2");
        assert_eq!(d.save(), "$$\nE=mc^2\n$$\n");

        // Same line after existing inline formula and text
        let mut d2 = Document::open("设 $x$ 后 \n");
        let p2 = d2.text_paths()[0].clone();
        let end = d2.flat(&p2).unwrap().text.len();
        let c2 = crate::rules::insert_inline_formula(&mut d2, &Caret { path: p2.clone(), at: end }, &Caret { path: p2, at: end }).unwrap();
        let dp2 = d2.split_inline_atom_to_math_display(&c2.path, c2.at).unwrap();
        assert_eq!(dp2, TextPath::top(1));
        assert!(d2.is_math_display(&dp2));
        d2.set_math_display_tex(&dp2, "a+b");
        // (a space the line already ended with is the note's own and stays)
        assert_eq!(d2.save(), "设 $x$ 后 \n\n$$\na+b\n$$\n");

        // Middle of line -> splits into before, display math, after
        let mut d3 = Document::open("before after\n");
        let p3 = TextPath::top(0);
        let mid = d3.flat(&p3).unwrap().text.find("after").unwrap();
        let c3 = crate::rules::insert_inline_formula(&mut d3, &Caret { path: p3.clone(), at: mid }, &Caret { path: p3, at: mid }).unwrap();
        let dp3 = d3.split_inline_atom_to_math_display(&c3.path, c3.at).unwrap();
        assert_eq!(dp3, TextPath::top(1));
        d3.set_math_display_tex(&dp3, "y");
        assert_eq!(d3.save(), "before\n\n$$\ny\n$$\n\nafter\n");

        // Between two formulas: no space left at either edge of the split
        let mut d6 = Document::open("左 $a$ 中 $b$ 右\n");
        let p6 = TextPath::top(0);
        let f6 = d6.flat(&p6).unwrap();
        let mid6 = f6.text.find("中").unwrap() + "中 ".len();
        let c6 = crate::rules::insert_inline_formula(&mut d6, &Caret { path: p6.clone(), at: mid6 }, &Caret { path: p6, at: mid6 }).unwrap();
        let dp6 = d6.split_inline_atom_to_math_display(&c6.path, c6.at).unwrap();
        d6.set_math_display_tex(&dp6, "d");
        assert_eq!(d6.save(), "左 $a$ 中\n\n$$\nd\n$$\n\n$b$ 右\n");

        // Inside a quote / list item
        let mut d4 = Document::open("> intro \n");
        let p4 = d4.text_paths()[0].clone();
        let end4 = d4.flat(&p4).unwrap().text.len();
        let c4 = crate::rules::insert_inline_formula(&mut d4, &Caret { path: p4.clone(), at: end4 }, &Caret { path: p4, at: end4 }).unwrap();
        let dp4 = d4.split_inline_atom_to_math_display(&c4.path, c4.at).unwrap();
        assert_eq!(dp4.steps, vec![Step::Quote(1)]);
        d4.set_math_display_tex(&dp4, "z");
        assert_eq!(d4.save(), "> intro\n>\n> $$\n> z\n> $$\n");

        // Rejects table cells
        let mut d5 = Document::open("| A |\n| --- |\n| x |\n");
        let cell = TextPath { block: 0, steps: Vec::new(), cell: Some((1, 0)) };
        let c5 = crate::rules::insert_inline_formula(&mut d5, &Caret { path: cell.clone(), at: 1 }, &Caret { path: cell, at: 1 }).unwrap();
        assert!(d5.split_inline_atom_to_math_display(&c5.path, c5.at).is_none());
    }
}
