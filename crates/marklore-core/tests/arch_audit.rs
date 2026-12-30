use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

mod common;
use common::rust_lex::{K_CHAR, K_IDENT, K_NUM, K_STR, K_STR_ESC, Tok, lex, unescape_str};

const BASELINE_REL: &str = "scripts/arch-audit-baseline.txt";
const REQUIRED_OWNERS: &[&str] = &["win-prefix", "lock-retry", "frontmatter", "local-time", "index-names", "note-names", "wheel"];

impl Tok {
    fn char_val<'a>(self, src: &'a str) -> Option<Cow<'a, str>> {
        if self.kind != K_CHAR { return None; }
        let s = self.slice(src);
        Some(if s.contains('\\') { Cow::Owned(unescape_str(s)) } else { Cow::Borrowed(s) })
    }
}

fn parse_int(raw: &str) -> Option<u64> {
    let mut s = raw.replace('_', "");
    for suf in ["i128", "u128", "isize", "usize", "i64", "u64", "i32", "u32", "i16", "u16", "i8", "u8"] {
        if let Some(stem) = s.strip_suffix(suf) { s.truncate(stem.len()); break; }
    }
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) { u64::from_str_radix(h, 16).ok() }
    else if let Some(o) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) { u64::from_str_radix(o, 8).ok() }
    else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) { u64::from_str_radix(bin, 2).ok() }
    else { s.parse::<u64>().ok() }
}

fn line_at(src: &str, byte_pos: u32) -> usize {
    let end = (byte_pos as usize).min(src.len());
    src.as_bytes()[..end].iter().filter(|&&b| b == b'\n').count() + 1
}

fn check_balanced_delims(rel: &str, src: &str, toks: &[Tok]) -> Result<(), String> {
    let mut stack: Vec<(u8, u32)> = Vec::new();
    for &t in toks {
        match t.kind {
            b'(' | b'[' | b'{' => stack.push((t.kind, t.pos)),
            b')' | b']' | b'}' => {
                let want = match t.kind { b')' => b'(', b']' => b'[', _ => b'{' };
                match stack.pop() {
                    Some((got, _)) if got == want => {}
                    Some((got, open_pos)) => {
                        return Err(format!(
                            "{rel}:{}: unmatched bracket '{}' (opened '{}' at line {})",
                            line_at(src, t.pos),
                            t.kind as char,
                            got as char,
                            line_at(src, open_pos)
                        ));
                    }
                    None => {
                        return Err(format!(
                            "{rel}:{}: unmatched closing bracket '{}'",
                            line_at(src, t.pos),
                            t.kind as char
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some((got, open_pos)) = stack.pop() {
        return Err(format!(
            "{rel}:{}: unmatched opening bracket '{}'",
            line_at(src, open_pos),
            got as char
        ));
    }
    Ok(())
}

#[inline]
fn match_delim(toks: &[Tok], open_idx: usize, open_b: u8, close_b: u8) -> usize {
    let mut d = 0usize;
    let mut j = open_idx;
    while j < toks.len() {
        let k = toks[j].kind;
        if k == open_b { d += 1; }
        else if k == close_b {
            d -= 1;
            if d == 0 { return j; }
        }
        j += 1;
    }
    toks.len().saturating_sub(1).max(open_idx)
}

#[inline]
fn adj2(toks: &[Tok], i: usize, a: u8, b: u8) -> bool {
    i + 1 < toks.len() && toks[i].kind == a && toks[i + 1].kind == b && toks[i].pos + 1 == toks[i + 1].pos
}

// Kleene 3-valued cfg evaluation with `test = -1 (false)` and other predicates `0 (unknown)`.
fn eval_cfg(src: &str, toks: &[Tok], i: &mut usize) -> i8 {
    while *i < toks.len() && toks[*i].kind == b',' { *i += 1; }
    if *i >= toks.len() || toks[*i].kind != K_IDENT { *i += 1; return 0; }
    let name = toks[*i].slice(src);
    *i += 1;
    if *i < toks.len() && toks[*i].kind == b'=' { *i = (*i + 2).min(toks.len()); return 0; }
    if *i < toks.len() && toks[*i].kind == b'(' {
        let end = match_delim(toks, *i, b'(', b')');
        let inner = &toks[*i + 1..end];
        *i = end + 1;
        return match name {
            "not" => -eval_cfg(src, inner, &mut 0),
            "all" | "any" => {
                let (mut acc, op): (i8, fn(i8, i8) -> i8) = if name == "all" { (1, i8::min) } else { (-1, i8::max) };
                let mut k = 0;
                while k < inner.len() {
                    if inner[k].kind == b',' { k += 1; continue; }
                    acc = op(acc, eval_cfg(src, inner, &mut k));
                }
                acc
            }
            _ => 0,
        };
    }
    if name == "test" { -1 } else { 0 }
}

fn attr_cfg_and_path(src: &str, inner: &[Tok]) -> (bool, Option<String>) {
    if inner.len() >= 2 && inner[0].is_ident(src, "cfg") && inner[1].kind == b'(' {
        let end = match_delim(inner, 1, b'(', b')');
        return (eval_cfg(src, &inner[2..end], &mut 0) == -1, None);
    }
    if inner.len() >= 3 && inner[0].is_ident(src, "path") && inner[1].kind == b'='
        && let Some(s) = inner[2].str_val(src)
    {
        return (false, Some(s.replace('\\', "/")));
    }
    (false, None)
}

fn resolve_ext_mod(
    cur_rel: &str,
    stack: &[String],
    path_ov: Option<&str>,
    ident: &str,
    all: &BTreeSet<String>,
    cargo_roots: &BTreeSet<String>,
) -> Option<String> {
    let cur = Path::new(cur_rel);
    let (parent, fname) = (cur.parent()?, cur.file_name()?.to_str()?);
    let is_root = fname == "mod.rs"
        || cargo_roots.contains(cur_rel)
        || (matches!(fname, "lib.rs" | "main.rs") && parent.file_name().and_then(|s| s.to_str()) == Some("src"));
    let mut dir = if (stack.is_empty() && path_ov.is_some()) || is_root { parent.to_path_buf() } else { parent.join(fname.strip_suffix(".rs")?) };
    for seg in stack { dir.push(seg); }
    let norm = |sub: &str| {
        let mut parts: Vec<String> = dir.iter().filter_map(|c| c.to_str().map(str::to_string)).collect();
        for s in sub.split('/') {
            match s { "" | "." => {} ".." => { parts.pop(); } x => parts.push(x.to_string()) }
        }
        parts.join("/")
    };
    if let Some(p) = path_ov {
        let c = norm(p);
        return all.contains(&c).then_some(c);
    }
    let clean = ident.strip_prefix("r#").unwrap_or(ident);
    [norm(&format!("{clean}.rs")), norm(&format!("{clean}/mod.rs"))].into_iter().find(|c| all.contains(c))
}

fn parse_mod_head<'a>(src: &'a str, toks: &[Tok], mut k: usize) -> Option<(&'a str, usize)> {
    if k < toks.len() && toks[k].is_ident(src, "pub") {
        k += 1;
        if k < toks.len() && toks[k].kind == b'(' { k = match_delim(toks, k, b'(', b')') + 1; }
    }
    if k + 1 < toks.len() && toks[k].is_ident(src, "mod") && toks[k + 1].kind == K_IDENT {
        Some((toks[k + 1].slice(src), k + 2))
    } else {
        None
    }
}

#[derive(Default)]
struct FileScan {
    file_cfg_test: bool,
    ext_mods: Vec<(String, bool)>,
    allow: usize,
    bad_marks: usize,
    win_prefix: usize,
    lock_retry: usize,
    frontmatter: usize,
    local_time: usize,
    index_names: usize,
    note_names: usize,
    wheel_delta: usize,
    leftover: usize,
    unsafe_unexplained: usize,
}

/// Files where these words are something else than the names of notes: the
/// languages of code, and the kinds of file registered with Windows.
const NOT_NOTE_NAMES: &[&str] = &[
    "crates/marklore-gate/src/desktop.rs",
    "crates/marklore-gate/src/highlight.rs",
    "crates/marklore-gate/src/rawdraw/codetoolbar.rs",
    "crates/marklore-gate/src/toolbar_form.rs",
];

/// A string that is a note extension, with or without its dot. `md` alone is
/// left out: a new note's name is made with it in many places. So is
/// `Markdown`, the name of the format as people read it.
fn is_note_extension(s: &str) -> bool {
    let ext = s.strip_prefix('.').unwrap_or(s);
    s != "Markdown" && ["markdown", "mdown", "mkd"].iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// Whether the wheel's step is taken apart at the identifier `toks[i]`: by a
/// call of `pixel_delta*`, or by a `ScrollDelta::…(…)` that is a pattern.
fn reads_wheel_delta(src: &str, toks: &[Tok], i: usize, id: &str) -> bool {
    if matches!(id, "pixel_delta" | "pixel_delta_for_viewport") {
        return i > 0 && (toks[i - 1].kind == b'.' || toks[i - 1].kind == b':');
    }
    if id != "ScrollDelta" || !adj2(toks, i + 1, b':', b':') || toks.get(i + 4).is_none_or(|t| t.kind != b'(') {
        return false;
    }
    let after = match_delim(toks, i + 4, b'(', b')') + 1;
    toks.get(after).is_some_and(|t| t.kind == b'|' || t.kind == b'=' || t.is_ident(src, "if")) && !adj2(toks, after, b'=', b'=')
}

/// A string that names an index page, alone or at the end of a path. A
/// sentence that mentions the name is interface text, not a name.
fn is_index_page_name(s: &str) -> bool {
    let name = s.rsplit(['/', '\\']).next().unwrap_or(s);
    ["_目录.md", "SUMMARY.md"].iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn strip_cfg_test_mods(
    cur_rel: &str,
    src: &str,
    toks: &[Tok],
    out: &mut Vec<Tok>,
    all: &BTreeSet<String>,
    cargo_roots: &BTreeSet<String>,
    sc: &mut FileScan,
) {
    out.clear();
    let (mut stack, mut depth, mut group_depth, mut test_depth, mut i): (Vec<(usize, String)>, usize, usize, Option<usize>, usize) = (Vec::new(), 0, 0, None, 0);
    let n = toks.len();
    while i < n {
        while stack.last().is_some_and(|(d, _)| depth < *d) { stack.pop(); }
        if i + 2 < n && toks[i].kind == b'#' && toks[i + 1].kind == b'!' && toks[i + 2].kind == b'[' {
            let end = match_delim(toks, i + 2, b'[', b']');
            if test_depth.is_none() {
                if depth == 0 && group_depth == 0 && attr_cfg_and_path(src, &toks[i + 3..end]).0 { sc.file_cfg_test = true; return; }
                out.extend_from_slice(&toks[i..=end]);
            }
            i = end + 1;
            continue;
        }
        if i + 1 < n && toks[i].kind == b'#' && toks[i + 1].kind == b'[' {
            let (attr_start, mut k, mut is_test, mut path_ov) = (i, i, false, None);
            while k + 1 < n && toks[k].kind == b'#' && toks[k + 1].kind == b'[' {
                let end = match_delim(toks, k + 1, b'[', b']');
                let (ct, po) = attr_cfg_and_path(src, &toks[k + 2..end]);
                is_test |= ct;
                if po.is_some() { path_ov = po; }
                k = end + 1;
            }
            if let Some((name, after)) = parse_mod_head(src, toks, k) && after < n {
                if toks[after].kind == b'{' {
                    let in_test = test_depth.is_some();
                    if !in_test && !is_test { out.extend_from_slice(&toks[attr_start..=after]); }
                    depth += 1;
                    if is_test && test_depth.is_none() { test_depth = Some(depth); }
                    stack.push((depth, path_ov.unwrap_or_else(|| name.strip_prefix("r#").unwrap_or(name).to_string())));
                    i = after + 1;
                    continue;
                } else if toks[after].kind == b';' {
                    let in_test = test_depth.is_some();
                    let s_names: Vec<String> = stack.iter().map(|(_, s)| s.clone()).collect();
                    if let Some(t) = resolve_ext_mod(cur_rel, &s_names, path_ov.as_deref(), name, all, cargo_roots) {
                        sc.ext_mods.push((t, in_test || is_test));
                    }
                    if !in_test && !is_test { out.extend_from_slice(&toks[attr_start..=after]); }
                    i = after + 1;
                    continue;
                }
            }
            if test_depth.is_none() { out.extend_from_slice(&toks[attr_start..k]); }
            i = k;
            continue;
        }
        if toks[i].kind == K_IDENT && matches!(toks[i].slice(src), "pub" | "mod")
            && let Some((name, after)) = parse_mod_head(src, toks, i)
            && after < n
        {
            if toks[after].kind == b';' {
                let in_test = test_depth.is_some();
                let s_names: Vec<String> = stack.iter().map(|(_, s)| s.clone()).collect();
                if let Some(t) = resolve_ext_mod(cur_rel, &s_names, None, name, all, cargo_roots) {
                    sc.ext_mods.push((t, in_test));
                }
                if !in_test { out.extend_from_slice(&toks[i..=after]); }
                i = after + 1;
                continue;
            } else if toks[after].kind == b'{' {
                if test_depth.is_none() { out.extend_from_slice(&toks[i..=after]); }
                depth += 1;
                stack.push((depth, name.strip_prefix("r#").unwrap_or(name).to_string()));
                i = after + 1;
                continue;
            }
        }
        if toks[i].kind == b'{' { depth += 1; }
        else if toks[i].kind == b'}' {
            depth = depth.saturating_sub(1);
            if test_depth.is_some_and(|td| depth < td) {
                test_depth = None;
                i += 1;
                continue;
            }
        } else if matches!(toks[i].kind, b'(' | b'[') {
            group_depth += 1;
        } else if matches!(toks[i].kind, b')' | b']') {
            group_depth = group_depth.saturating_sub(1);
        }
        if test_depth.is_none() { out.push(toks[i]); }
        i += 1;
    }
}

/// Whether the attributes from `i` on belong to a `mod` declaration that names a file.
fn is_mod_decl(src: &str, toks: &[Tok], mut i: usize) -> bool {
    while i + 1 < toks.len() && toks[i].kind == b'#' && toks[i + 1].kind == b'[' {
        i = match_delim(toks, i + 1, b'[', b']') + 1;
    }
    parse_mod_head(src, toks, i).is_some_and(|(_, after)| toks.get(after).is_some_and(|t| t.kind == b';'))
}

/// `crates/<crate>/src/lib.rs` or `main.rs`, not a file of that name further down.
fn is_crate_root(rel: &str) -> bool {
    let mut parts = rel.split('/');
    parts.next() == Some("crates") && parts.next().is_some() && parts.next() == Some("src")
        && matches!(parts.next(), Some("lib.rs" | "main.rs")) && parts.next().is_none()
}

/// The lints on unused code, which `[workspace.lints.rust]` denies.
const UNUSED_CODE_LINTS: &[&str] = &["dead_code", "unused_imports", "unused_variables", "unused_mut", "unreachable_code"];

/// Counts the suppressions of guarded lints; `warn` lowers a denied lint too. A crate root may allow
/// `unsafe_code` on a module file it declares at its top level; nothing else may allow it. A build script
/// writes what it generates, so there `clippy::disallowed_methods` alone does not count. When `only_unsafe`
/// is set (for integration tests under `crates/*/tests`), only `unsafe_code` suppressions count.
///
/// The second number counts the marks of any lint that do not say why: those without a `reason`, and those
/// that keep unused code quiet with a level the compiler never checks again (`allow`, `warn`) instead of `expect`.
fn count_guarded_allows(src: &str, toks: &[Tok], crate_root: bool, build_script: bool, only_unsafe: bool) -> (usize, usize) {
    let (mut total, mut bad_marks, mut i, mut depth, n) = (0, 0, 0, 0usize, toks.len());
    while i + 1 < n {
        match toks[i].kind {
            b'#' => {}
            b'{' | b'(' | b'[' => { depth += 1; i += 1; continue; }
            b'}' | b')' | b']' => { depth = depth.saturating_sub(1); i += 1; continue; }
            _ => { i += 1; continue; }
        }
        let br_open = if toks[i + 1].kind == b'[' { i + 1 }
            else if i + 2 < n && toks[i + 1].kind == b'!' && toks[i + 2].kind == b'[' { i + 2 }
            else { i += 1; continue; };
        let br_end = match_delim(toks, br_open, b'[', b']');
        let unsafe_ok = crate_root && depth == 0 && br_open == i + 1 && is_mod_decl(src, toks, i);
        let mut k = br_open + 1;
        while k + 1 < br_end {
            fn strip_r(s: &str) -> &str { s.strip_prefix("r#").unwrap_or(s) }
            if toks[k].kind == K_IDENT && toks[k + 1].kind == b'(' && matches!(strip_r(toks[k].slice(src)), "allow" | "expect" | "warn") {
                let level = strip_r(toks[k].slice(src));
                let warns = level == "warn";
                let p_end = match_delim(toks, k + 1, b'(', b')').min(br_end);
                let (mut m, mut has_reason, mut hides_unused) = (k + 2, false, false);
                while m < p_end {
                    if toks[m].kind == K_IDENT {
                        let id = strip_r(toks[m].slice(src));
                        let prev_colons = m >= 2 && adj2(toks, m - 2, b':', b':');
                        // `unused` is the group that holds those lints.
                        hides_unused |= !prev_colons && level != "expect" && (id == "unused" || UNUSED_CODE_LINTS.contains(&id));
                        has_reason |= id == "reason" && toks.get(m + 1).is_some_and(|t| t.kind == b'=')
                            && toks.get(m + 2).and_then(|t| t.str_val(src)).is_some_and(|s| !s.trim().is_empty());
                        if !prev_colons && id == "unsafe_code" && unsafe_ok && !warns {
                        } else if !prev_colons && (id == "unsafe_code" || (!only_unsafe && matches!(id, "deprecated" | "warnings"))) {
                            total += 1;
                        } else if !only_unsafe && id == "clippy" && adj2(toks, m + 1, b':', b':') && m + 3 < p_end
                            && toks[m + 3].ident(src).map(strip_r).is_some_and(|l| l == "all" || (l.starts_with("disallowed_") && !(build_script && l == "disallowed_methods")))
                        {
                            total += 1;
                            m += 3;
                        }
                    }
                    m += 1;
                }
                if hides_unused || !has_reason { bad_marks += 1; }
                k = p_end + 1;
            } else {
                k += 1;
            }
        }
        i = br_end + 1;
    }
    (total, bad_marks)
}

fn is_comparison_or_match_span(src: &str, toks: &[Tok], mut s: usize, mut e: usize) -> bool {
    for _ in 0..4 {
        if e + 4 < toks.len() && toks[e + 1].kind == b'.' && toks[e + 2].ident(src).is_some_and(|m| matches!(m, "as_bytes" | "as_str")) && toks[e + 3].kind == b'(' && toks[e + 4].kind == b')' { e += 4; }
        else if s >= 1 && toks[s - 1].kind == b'&' { s -= 1; }
        else if s >= 1 && toks[s - 1].kind == b'(' {
            let close = if e + 1 < toks.len() && toks[e + 1].kind == b')' {
                Some(e + 1)
            } else if e + 2 < toks.len() && toks[e + 1].kind == b',' && toks[e + 2].kind == b')' {
                Some(e + 2)
            } else {
                None
            };
            if let Some(close) = close {
                if s >= 2 && toks[s - 2].kind == K_IDENT {
                    let id = toks[s - 2].slice(src).strip_prefix("r#").unwrap_or(toks[s - 2].slice(src));
                    let Some(ws) = path_start(toks, s - 2).filter(|_| id.as_bytes().first().is_some_and(u8::is_ascii_uppercase)) else { break; };
                    (s, e) = (ws, close);
                } else { (s, e) = (s - 1, close); }
            } else { break; }
        } else { break; }
    }
    if (s >= 2 && (adj2(toks, s - 2, b'=', b'=') || adj2(toks, s - 2, b'!', b'=')))
        || adj2(toks, e + 1, b'=', b'=') || adj2(toks, e + 1, b'!', b'=')
        || (s >= 2 && toks[s - 1].kind == b'(' && toks[s - 2].ident(src).is_some_and(|m| matches!(m, "starts_with" | "strip_prefix" | "trim_start_matches" | "eq")))
        || (s >= 1 && toks[s - 1].is_ident(src, "let") && e + 1 < toks.len() && toks[e + 1].kind == b'=' && !adj2(toks, e + 1, b'=', b'='))
        || adj2(toks, e + 1, b'=', b'>')
        || (e + 1 < toks.len() && toks[e + 1].kind == b'|' && !adj2(toks, e + 1, b'|', b'|'))
        || (e + 1 < toks.len() && toks[e + 1].is_ident(src, "if"))
    {
        return true;
    }
    let (mut depth, mut min_d, mut saw_comma, mut k) = (0i32, 0i32, false, s);
    while k > s.saturating_sub(40) {
        k -= 1;
        match toks[k].kind {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                depth -= 1;
                if depth < min_d {
                    if saw_comma && k >= 2 && toks[k - 1].kind == b'!' && toks[k - 2].is_ident(src, "matches") { return true; }
                    min_d = depth;
                    saw_comma = false;
                }
            }
            b',' if depth == min_d => saw_comma = true,
            K_IDENT if depth == min_d && !saw_comma && toks[k].is_ident(src, "if") => break,
            _ => {}
        }
    }
    false
}

fn path_start(toks: &[Tok], mut i: usize) -> Option<usize> {
    while i >= 2 && adj2(toks, i - 2, b':', b':') {
        if i >= 3 && toks[i - 3].kind == K_IDENT { i -= 3; }
        else { i -= 2; break; }
    }
    if i > 0 && toks[i - 1].kind == b'.' { None } else { Some(i) }
}

fn elem_is_char_set(src: &str, elem: &[Tok], pred: fn(&str) -> bool) -> bool {
    let mut saw = false;
    for &t in elem {
        if let Some(c) = t.char_val(src) {
            if !pred(&c) { return false; }
            saw = true;
        } else if t.kind != b'|' {
            return false;
        }
    }
    saw
}

fn is_win_prefix_bracket(src: &str, toks: &[Tok], open_b: usize, close_b: usize) -> bool {
    let inner = &toks[open_b + 1..close_b];
    let (mut elems, mut start, mut d) = (Vec::new(), 0usize, 0i32);
    for (idx, &t) in inner.iter().enumerate() {
        match t.kind {
            b'(' | b'[' | b'{' => d += 1,
            b')' | b']' | b'}' => d -= 1,
            b',' if d == 0 => { elems.push(&inner[start..idx]); start = idx + 1; }
            _ => {}
        }
    }
    if start < inner.len() { elems.push(&inner[start..]); }
    if elems.len() < 4 || elems.len() > 5 { return false; }
    if elems.len() == 5 && !elems[4].windows(2).any(|w| w[0].kind == b'.' && w[1].kind == b'.') {
        return false;
    }
    elem_is_char_set(src, elems[0], |c| c == "\\" || c == "/")
        && elem_is_char_set(src, elems[1], |c| c == "\\" || c == "/")
        && elem_is_char_set(src, elems[2], |c| c == "?")
        && elem_is_char_set(src, elems[3], |c| c == "\\" || c == "/")
}

fn indexed_slice_at<'t>(src: &str, toks: &'t [Tok], k: usize) -> Option<(&'t [Tok], u64, usize)> {
    let is_kw = |s: &str| matches!(s, "if" | "else" | "match" | "while" | "for" | "loop" | "return" | "break" | "continue" | "let" | "in" | "mut" | "ref");
    let mut r = k;
    loop {
        let prev = r;
        while r > 0 && toks[r - 1].kind == b'?' { r -= 1; }
        while r > 0 && matches!(toks[r - 1].kind, b')' | b']') {
            let (cb, ob, mut d) = (toks[r - 1].kind, if toks[r - 1].kind == b')' { b'(' } else { b'[' }, 0usize);
            r = (0..r).rev().find(|&j| if toks[j].kind == cb { d += 1; false } else if toks[j].kind == ob { d -= 1; d == 0 } else { false })?;
            while r > 0 && toks[r - 1].kind == b'?' { r -= 1; }
        }
        if r > 0 && ((toks[r - 1].kind == K_IDENT && !is_kw(toks[r - 1].slice(src))) || (r == prev && r >= 2 && toks[r - 1].kind == K_NUM && toks[r - 2].kind == b'.')) { r -= 1; }
        if r == prev { return None; }
        if r >= 2 && toks[r - 1].kind == b'.' && !adj2(toks, r - 2, b'.', b'.') { r -= 1; } else if r >= 2 && adj2(toks, r - 2, b':', b':') { r -= 2; } else { break; }
    }
    let mut recv = &toks[r..k];
    while recv.len() >= 2 && recv[0].kind == b'(' && match_delim(recv, 0, b'(', b')') == recv.len() - 1 { recv = &recv[1..recv.len() - 1]; }
    if recv.is_empty() { return None; }
    if k + 2 < toks.len() && toks[k].kind == b'[' && toks[k + 1].kind == K_NUM && toks[k + 2].kind == b']' { parse_int(toks[k + 1].slice(src)).map(|v| (recv, v, k + 3)) }
    else if k + 4 < toks.len() && toks[k].kind == b'.' && toks[k + 1].is_ident(src, "get") && toks[k + 2].kind == b'(' && toks[k + 3].kind == K_NUM && toks[k + 4].kind == b')' { parse_int(toks[k + 3].slice(src)).map(|v| (recv, v, k + 5)) }
    else { None }
}

fn enclosing_if_diverges(src: &str, toks: &[Tok], lo: usize, pos: usize) -> Option<(usize, usize, bool)> {
    for m in (lo..=pos).rev().filter(|&m| toks[m].is_ident(src, "if")) {
        let mut dp = 0i32;
        for j in m + 1..(m + 64).min(toks.len()) {
            match toks[j].kind {
                b'(' | b'[' => dp += 1, b')' | b']' => dp = (dp - 1).max(0),
                b';' | b'}' if dp == 0 => break,
                b'{' if dp == 0 => {
                    if pos >= j { break; }
                    let end_b = match_delim(toks, j, b'{', b'}');
                    return Some((m + 1, j, end_b > j && toks[j + 1..end_b].iter().any(|t| t.ident(src).is_some_and(|id| matches!(id, "return" | "continue" | "break")))));
                }
                _ => {}
            }
        }
    }
    None
}

/// Whether the tests ending at `hi1` and starting at `lo2` belong to one condition. For `&&`, the body of an
/// `if` counts as joined to its condition as long as no statement ends in between.
fn same_bool_op(toks: &[Tok], hi1: usize, lo2: usize, want_and: bool) -> bool {
    if hi1 > lo2 { return false; }
    if toks[hi1..lo2].iter().any(|t| matches!(t.kind, b';' | b'}') || (t.kind == b'{' && !want_and)) {
        return false;
    }
    let (mut dp, mut min_dp, mut saw_want, mut saw_other, mut bad_comma) = (0i32, 0i32, false, false, false);
    let mut m = hi1;
    while m < lo2 {
        match toks[m].kind {
            b'(' | b'[' => dp += 1,
            b')' | b']' => {
                dp -= 1;
                if dp < min_dp {
                    min_dp = dp;
                    saw_want = false;
                    saw_other = false;
                    bad_comma = false;
                }
            }
            b'{' if dp == min_dp => (saw_want, saw_other, bad_comma) = (true, false, false),
            b',' if dp == min_dp => bad_comma = true,
            _ if dp == min_dp && adj2(toks, m, b'&', b'&') => {
                if want_and { saw_want = true; } else { saw_other = true; }
                m += 1;
            }
            _ if dp == min_dp && adj2(toks, m, b'|', b'|') => {
                if want_and { saw_other = true; } else { saw_want = true; }
                m += 1;
            }
            _ => {}
        }
        m += 1;
    }
    saw_want && !saw_other && !bad_comma
}

fn is_indexed_win_prefix_at(src: &str, toks: &[Tok], q_idx: usize) -> bool {
    let clause = |a: usize, b: usize, lo: usize, hi: usize| {
        let (mut c_lo, mut c_hi) = (a, b);
        let (mut pd, mut bd, mut extra_closes) = (0i32, 0i32, 0i32);
        while c_lo > lo {
            let p = c_lo - 1;
            let t = toks[p];
            if pd == 0 && bd == 0 {
                if matches!(t.kind, b';' | b'{' | b'}' | b',') || t.is_ident(src, "if") { break; }
                if p >= 1 && (adj2(toks, p - 1, b'&', b'&') || adj2(toks, p - 1, b'|', b'|')) { break; }
            }
            match t.kind {
                b')' => pd += 1,
                b']' => bd += 1,
                b'(' => {
                    if pd > 0 { pd -= 1; }
                    else if p >= 1 && (toks[p - 1].kind == b'!' || toks[p - 1].ident(src).is_some_and(|m| matches!(m, "contains" | "Some" | "Ok"))) {
                        extra_closes += 1;
                    } else {
                        break;
                    }
                }
                b'[' => {
                    if bd > 0 { bd -= 1; }
                    else { break; }
                }
                _ => {}
            }
            c_lo = p;
        }
        let (mut rpd, mut rbd) = (0i32, 0i32);
        while c_hi < hi {
            let t = toks[c_hi];
            if rpd == 0 && rbd == 0 {
                if matches!(t.kind, b';' | b'{' | b'}') { break; }
                if adj2(toks, c_hi, b'&', b'&') || adj2(toks, c_hi, b'|', b'|') { break; }
                if t.kind == b',' && extra_closes == 0 { break; }
            }
            match t.kind {
                b'(' => rpd += 1,
                b'[' => rbd += 1,
                b')' => {
                    if rpd > 0 { rpd -= 1; }
                    else if extra_closes > 0 { extra_closes -= 1; c_hi += 1; continue; }
                    else { break; }
                }
                b']' => {
                    if rbd > 0 { rbd -= 1; }
                    else { break; }
                }
                _ => {}
            }
            c_hi += 1;
        }
        (c_lo, c_hi)
    };
    let (qc_lo, qc_hi) = clause(q_idx, q_idx + 1, q_idx.saturating_sub(24), (q_idx + 24).min(toks.len()));
    let Some((recv, _, _)) = (qc_lo..qc_hi).find_map(|k| indexed_slice_at(src, toks, k).filter(|&(_, idx, _)| idx == 2)) else { return false; };
    let same_recv = |a: &[Tok], b: &[Tok]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.kind == y.kind && x.slice(src) == y.slice(src));
    let binds_recv = |t: Option<&Tok>| t.and_then(|x| x.ident(src)).is_some_and(|v| recv.iter().any(|rt| rt.is_ident(src, v)));
    let is_rebind = |m: usize| toks[m].is_ident(src, "let") && (binds_recv(toks.get(m + 1)) || (toks.get(m + 1).is_some_and(|t| t.is_ident(src, "mut")) && binds_recv(toks.get(m + 2))));
    let (mut blk_lo, mut bd, mut blk_hi, mut fbd) = (q_idx, 0i32, q_idx + 1, 0i32);
    while blk_lo > q_idx.saturating_sub(160) {
        let p = blk_lo - 1;
        match toks[p].kind { b'}' => bd += 1, b'{' if bd == 0 => break, b'{' => bd -= 1, _ => {} }
        blk_lo = p;
        if bd == 0 && is_rebind(blk_lo) { break; }
    }
    while blk_hi < (q_idx + 160).min(toks.len()) {
        if fbd == 0 && is_rebind(blk_hi) { break; }
        match toks[blk_hi].kind { b'{' => fbd += 1, b'}' if fbd == 0 => break, b'}' => fbd -= 1, _ => {} }
        blk_hi += 1;
    }
    let clause_neg = |lo: usize, hi: usize| (lo..hi).any(|m| {
        adj2(toks, m, b'!', b'=')
            || (toks[m].kind == b'!'
                && !(m + 1 < hi && toks[m + 1].kind == b'=')
                && !(m > lo
                    && toks[m - 1].kind == K_IDENT
                    && !matches!(toks[m - 1].slice(src), "if" | "while" | "match" | "return" | "let")
                    && m + 1 < hi
                    && matches!(toks[m + 1].kind, b'(' | b'[' | b'{')))
    });
    let (is_neg_q, q_if) = (clause_neg(qc_lo, qc_hi), enclosing_if_diverges(src, toks, blk_lo, q_idx));
    let q_div = q_if.is_some_and(|(_, _, div)| div);
    let q_guard = is_neg_q && q_div;
    if is_neg_q && !q_div && !((qc_lo >= 2 && adj2(toks, qc_lo - 2, b'|', b'|')) || adj2(toks, qc_hi, b'|', b'|')) { return false; }
    let mut guard_mask = 0u8;
    let mut pos_hits: Vec<(u64, usize, usize)> = Vec::new();
    for k in blk_lo..blk_hi {
        let Some((_, idx @ (0 | 1 | 3), after_k)) = indexed_slice_at(src, toks, k).filter(|&(r, _, _)| same_recv(r, recv)) else { continue; };
        let (c_lo, c_hi) = clause(k, after_k, k.saturating_sub(16).max(blk_lo), (after_k + 16).min(blk_hi));
        let mut saw_sl = false;
        for &t in &toks[c_lo..c_hi] { if let Some(c) = t.char_val(src) { if c != "\\" && c != "/" { saw_sl = false; break; } saw_sl = true; } }
        if !saw_sl { continue; }
        let (neg_k, k_div) = (clause_neg(c_lo, c_hi), enclosing_if_diverges(src, toks, blk_lo, k).is_some_and(|(_, _, div)| div));
        let k_guard = neg_k && k_div;
        if is_neg_q && !neg_k && q_if.is_some_and(|(clo, chi, _)| clo <= k && k < chi) { return false; }
        let (hi1, lo2) = if c_hi <= qc_lo { (c_hi, qc_lo) } else if qc_hi <= c_lo { (qc_hi, c_lo) } else { continue; };
        if !is_neg_q {
            if (k_guard && c_hi <= qc_lo) || (!neg_k && same_bool_op(toks, hi1, lo2, true)) {
                guard_mask |= 1u8 << idx;
            }
        } else if k_guard || (neg_k && same_bool_op(toks, hi1, lo2, false)) {
            guard_mask |= 1u8 << idx;
        } else if q_guard && !neg_k && q_if.is_some_and(|(_, chi, _)| k >= chi) {
            pos_hits.push((idx, c_lo, c_hi));
        }
    }
    let has_dbl_slash = toks[blk_lo..blk_hi].iter().any(|&t| t.str_val(src).as_deref().is_some_and(|s| s == r"\\" || s == "//"));
    let ok_mask = |m: u8| m.count_ones() == 3 || (has_dbl_slash && (m & (1u8 << 3)) != 0);
    if ok_mask(guard_mask) { return true; }
    for (idx, a_lo, a_hi) in &pos_hits {
        let mut m = guard_mask | (1u8 << idx);
        for (idx2, b_lo, b_hi) in &pos_hits {
            if *idx2 == *idx { continue; }
            let (hi1, lo2) = if *a_hi <= *b_lo { (*a_hi, *b_lo) } else if *b_hi <= *a_lo { (*b_hi, *a_lo) } else { continue; };
            if same_bool_op(toks, hi1, lo2, true) {
                m |= 1u8 << idx2;
            }
        }
        if ok_mask(m) { return true; }
    }
    false
}

fn collect_file_consts<'a>(src: &'a str, toks: &[Tok]) -> (BTreeSet<&'a str>, BTreeSet<&'a str>, BTreeSet<&'a str>) {
    let (mut fm, mut win, mut lock) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut i, n) = (0, toks.len());
    while i + 5 < n {
        if toks[i].kind == K_IDENT
            && matches!(toks[i].slice(src), "const" | "static")
            && (i == 0 || (toks[i - 1].kind != b'*' && !toks[i - 1].is_ident(src, "raw")))
        {
            let mut name_i = i + 1;
            if name_i < n && toks[name_i].is_ident(src, "mut") { name_i += 1; }
            if name_i + 1 < n && toks[name_i].kind == K_IDENT && toks[name_i + 1].kind == b':' {
                let raw_name = toks[name_i].slice(src);
                let name = raw_name.strip_prefix("r#").unwrap_or(raw_name);
                let (mut j, mut d_angle, mut d_paren, mut eq_idx) = (name_i + 2, 0i32, 0i32, None);
                while j < n {
                    match toks[j].kind {
                        b'<' => d_angle += 1,
                        b'>' => d_angle = (d_angle - 1).max(0),
                        b'(' | b'[' | b'{' => d_paren += 1,
                        b')' | b']' | b'}' => { if d_paren == 0 { break; } d_paren -= 1; }
                        b';' if d_paren == 0 && d_angle == 0 => break,
                        b'=' if d_paren == 0 && d_angle == 0 && !adj2(toks, j, b'=', b'=') && !matches!(toks[j - 1].kind, b'=' | b'!' | b'<' | b'>') => {
                            eq_idx = Some(j);
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if let Some(eq) = eq_idx {
                    let (mut k, mut dp) = (eq + 1, 0i32);
                    while k < n {
                        match toks[k].kind {
                            b'(' | b'[' | b'{' => dp += 1,
                            b')' | b']' | b'}' => { if dp == 0 { break; } dp -= 1; }
                            b';' if dp == 0 => break,
                            _ => {}
                        }
                        k += 1;
                    }
                    if k < n && toks[k].kind == b';' {
                        let mut init = &toks[eq + 1..k];
                        while !init.is_empty() && matches!(init[0].kind, b'&' | b'*') { init = &init[1..]; }
                        if init.len() == 1 {
                            if let Some(s) = init[0].str_val(src) {
                                if s == "---" { fm.insert(name); }
                                else if s.starts_with(r"\\?\") || s.starts_with("//?/") { win.insert(name); }
                            } else if init[0].kind == K_NUM && matches!(parse_int(init[0].slice(src)), Some(32 | 33)) {
                                lock.insert(name);
                            }
                        } else if init.len() >= 2 && init[0].kind == b'[' && match_delim(init, 0, b'[', b']') == init.len() - 1
                            && is_win_prefix_bracket(src, init, 0, init.len() - 1)
                        {
                            win.insert(name);
                        }
                        i = k + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    (fm, win, lock)
}

/// Whether a contiguous `//` comment block immediately above the line starting
/// at `src[to..]` (within `src[from..to]`) contains a `// SAFETY:` line.
/// Trailing comments on the previous token's line, doc comments (`///`/`//!`),
/// block comments (`/* ... */`), and comments separated by a blank line do not count.
fn gap_has_safety_note(src: &str, from: usize, to: usize) -> bool {
    let gap = &src[from..to];
    let lines_part = if from > 0 {
        let Some(first_nl) = gap.find('\n') else { return false };
        &gap[first_nl + 1..]
    } else {
        gap
    };
    let Some(last_nl) = lines_part.rfind('\n') else { return false };
    let above = &lines_part[..last_nl];
    for line in above.split('\n').rev() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("//") else { return false };
        if rest.starts_with('!') { return false; }
        if rest.starts_with('/') && !rest.starts_with("//") { continue; }
        if rest.trim_start().starts_with("SAFETY:") { return true; }
    }
    false
}

/// First token on the same line/statement as `toks[idx]`, stopping at `;` or a newline.
fn line_first_tok(src: &str, toks: &[Tok], mut idx: usize) -> usize {
    while idx > 0 && toks[idx - 1].kind != b';' && !src[toks[idx - 1].end as usize..toks[idx].pos as usize].contains('\n') {
        idx -= 1;
    }
    idx
}

/// If `toks[close]` closes an outer attribute (`#[...]`), returns the index of `#`.
fn outer_attr_start(toks: &[Tok], close: usize) -> Option<usize> {
    if toks[close].kind != b']' { return None; }
    let mut depth = 0usize;
    let mut j = close;
    loop {
        match toks[j].kind {
            b']' => depth += 1,
            b'[' => {
                depth -= 1;
                if depth == 0 {
                    return (j >= 1 && toks[j - 1].kind == b'#').then_some(j - 1);
                }
            }
            _ => {}
        }
        if j == 0 { return None; }
        j -= 1;
    }
}

/// Whether `toks[i]` (`unsafe` block or `unsafe impl`) has a `// SAFETY:` note above it.
/// Allows outer attributes (`#[...]`) and a preceding `return` or `=>` between the note and `unsafe`.
fn safety_noted(src: &str, toks: &[Tok], i: usize) -> bool {
    let mut cur = line_first_tok(src, toks, i);
    loop {
        let from = if cur == 0 { 0 } else { toks[cur - 1].end as usize };
        if gap_has_safety_note(src, from, toks[cur].pos as usize) {
            return true;
        }
        if cur == 0 { return false; }
        let prev = cur - 1;
        if let Some(attr_hash) = outer_attr_start(toks, prev) {
            cur = line_first_tok(src, toks, attr_hash);
            continue;
        }
        if cur == i && (toks[prev].is_ident(src, "return") || (prev >= 1 && adj2(toks, prev - 1, b'=', b'>'))) {
            cur = line_first_tok(src, toks, prev);
            continue;
        }
        return false;
    }
}

fn scan_file(
    rel: &str,
    src: &str,
    raw_buf: &mut Vec<Tok>,
    stripped_buf: &mut Vec<Tok>,
    all_files: &BTreeSet<String>,
    cargo_roots: &BTreeSet<String>,
) -> Result<FileScan, String> {
    let mut sc = FileScan::default();
    lex(src, raw_buf);
    check_balanced_delims(rel, src, raw_buf)?;
    // Test code says why too, so this reads the file before the test modules are taken out.
    sc.bad_marks = count_guarded_allows(src, raw_buf, false, false, false).1;
    strip_cfg_test_mods(rel, src, raw_buf, stripped_buf, all_files, cargo_roots, &mut sc);
    if sc.file_cfg_test { return Ok(sc); }
    let toks = &stripped_buf[..];
    let build_script = cargo_roots.contains(rel) && rel.split('/').count() == 3 && rel.ends_with("/build.rs");
    sc.allow = count_guarded_allows(src, toks, is_crate_root(rel), build_script, false).0;
    let (fm_consts, win_consts, lock_consts) = collect_file_consts(src, toks);
    for (i, &t) in toks.iter().enumerate() {
        if matches!(t.kind, K_STR | K_STR_ESC) && let Some(s) = t.str_val(src) {
            if is_index_page_name(&s) { sc.index_names += 1; }
            if is_note_extension(&s) { sc.note_names += 1; }
            if s.starts_with(r"\\?\") || s.starts_with("//?/") { sc.win_prefix += 1; }
            else if s == "---" && is_comparison_or_match_span(src, toks, i, i) { sc.frontmatter += 1; }
        } else if t.kind == K_CHAR && t.char_val(src).as_deref() == Some("?") && is_indexed_win_prefix_at(src, toks, i) {
            sc.win_prefix += 1;
        } else if t.kind == b'[' {
            let close_b = match_delim(toks, i, b'[', b']');
            if is_win_prefix_bracket(src, toks, i, close_b) { sc.win_prefix += 1; }
        } else if t.kind == K_IDENT {
            let raw_id = t.slice(src);
            let id = raw_id.strip_prefix("r#").unwrap_or(raw_id);
            let next = toks.get(i + 1).copied();
            if t.slice(src) == "unsafe" {
                if next.is_some_and(|t| t.kind == b'{' || t.ident(src) == Some("impl")) && !safety_noted(src, toks, i) {
                    sc.unsafe_unexplained += 1;
                }
            } else if matches!(id, "dbg" | "todo" | "unimplemented") && next.is_some_and(|t| t.kind == b'!') {
                sc.leftover += 1;
            } else if id == "raw_os_error" {
                let win = &toks[i.saturating_sub(12)..(i + 32).min(toks.len())];
                if win.iter().any(|&w| {
                    (w.kind == K_NUM && matches!(parse_int(w.slice(src)), Some(32 | 33)))
                        || (w.kind == K_IDENT && {
                            let wid = w.slice(src).strip_prefix("r#").unwrap_or(w.slice(src));
                            matches!(wid, "ERROR_SHARING_VIOLATION" | "ERROR_LOCK_VIOLATION") || lock_consts.contains(wid)
                        })
                }) {
                    sc.lock_retry += 1;
                }
            } else if matches!(id, "GetLocalTime" | "SystemTimeToTzSpecificLocalTime" | "localtime_r" | "localtime_s") {
                sc.local_time += 1;
            } else if id == "chrono" && adj2(toks, i + 1, b':', b':') && i + 3 < toks.len() {
                let next_id = |idx: usize| toks.get(idx).and_then(|tk| tk.ident(src)).map(|s| s.strip_prefix("r#").unwrap_or(s));
                if next_id(i + 3) == Some("Local")
                    || (next_id(i + 3) == Some("offset")
                        && adj2(toks, i + 4, b':', b':')
                        && next_id(i + 6) == Some("Local"))
                {
                    sc.local_time += 1;
                } else if toks[i + 3].kind == b'{' {
                    let close = match_delim(toks, i + 3, b'{', b'}');
                    for j in (i + 4)..close {
                        if next_id(j) == Some("Local") && next_id(j - 1) != Some("as") {
                            sc.local_time += 1;
                        }
                    }
                }
            } else if fm_consts.contains(id) && let Some(ps) = path_start(toks, i) && is_comparison_or_match_span(src, toks, ps, i) {
                sc.frontmatter += 1;
            } else if win_consts.contains(id) && let Some(ps) = path_start(toks, i) && is_comparison_or_match_span(src, toks, ps, i) {
                sc.win_prefix += 1;
            } else if reads_wheel_delta(src, toks, i, id) {
                sc.wheel_delta += 1;
            }
        }
    }
    Ok(sc)
}

fn exact_file_exists(root: &Path, rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.starts_with('/') || rel.ends_with('/') { return false; }
    let (mut cur, segs) = (root.to_path_buf(), rel.split('/').collect::<Vec<_>>());
    for (idx, &seg) in segs.iter().enumerate() {
        if seg.is_empty() || seg == "." || seg == ".." { return false; }
        let Some(entry) = fs::read_dir(&cur).ok().and_then(|rd| rd.flatten().find(|e| e.file_name().to_str() == Some(seg))) else { return false; };
        cur = entry.path();
        if idx + 1 == segs.len() { return cur.is_file(); }
    }
    false
}

fn parse_owners(root: &Path) -> Result<BTreeMap<String, BTreeSet<String>>, Vec<String>> {
    let text = fs::read_to_string(root.join("AGENTS.md")).map_err(|e| vec![format!("AGENTS.md: {e}")])?;
    let Some((_, after)) = text.split_once("<!-- OWNERS -->") else { return Err(vec!["AGENTS.md missing <!-- OWNERS -->".into()]); };
    let Some((block, _)) = after.split_once("<!-- /OWNERS -->") else { return Err(vec!["AGENTS.md missing <!-- /OWNERS -->".into()]); };
    let (mut map, mut errs) = (BTreeMap::new(), Vec::new());
    for line in block.lines().map(str::trim).filter(|l| l.starts_with('|')) {
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        if cols.len() < 5 { continue; }
        let (id, owners_col, owns) = (cols[1], cols[2], cols[3]);
        if id.is_empty() || id.eq_ignore_ascii_case("id") || id.chars().all(|c| c == '-') { continue; }
        if owns.is_empty() { errs.push(format!("AGENTS.md OWNERS '{id}' has empty 'owns' column")); }
        let mut paths = BTreeSet::new();
        for p in owners_col.split(',').map(|s| s.trim().trim_matches('`').trim()).filter(|s| !s.is_empty()) {
            if !exact_file_exists(root, p) { errs.push(format!("AGENTS.md OWNERS '{id}' references missing or wrong-cased path '{p}'")); }
            paths.insert(p.to_string());
        }
        if paths.is_empty() { errs.push(format!("AGENTS.md OWNERS '{id}' lists no owner paths")); }
        else {
            if REQUIRED_OWNERS.contains(&id) && paths.len() != 1 {
                errs.push(format!("AGENTS.md OWNERS '{id}' must name a single owner file (got {})", paths.len()));
            }
            if map.insert(id.to_string(), paths).is_some() { errs.push(format!("AGENTS.md OWNERS duplicate id '{id}'")); }
        }
    }
    for &req in REQUIRED_OWNERS {
        if !map.contains_key(req) { errs.push(format!("AGENTS.md OWNERS missing required id '{req}'")); }
    }
    if errs.is_empty() { Ok(map) } else { Err(errs) }
}

enum TomlVal {
    Str(String),
    Bool(bool),
    Array(Vec<TomlVal>),
    Table(BTreeMap<String, TomlVal>),
    Other,
}

struct TomlParser<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> TomlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src: src.strip_prefix('\u{feff}').unwrap_or(src), pos: 0, line: 1 }
    }

    fn peek(&self) -> Option<u8> { self.src.as_bytes().get(self.pos).copied() }
    fn peek_at(&self, off: usize) -> Option<u8> { self.src.as_bytes().get(self.pos + off).copied() }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' { self.line += 1; }
        Some(b)
    }

    fn err<T>(&self, msg: &str) -> Result<T, String> {
        Err(format!("line {}: {msg}", self.line))
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) { self.advance(); }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => { self.advance(); }
                Some(b'#') => {
                    while let Some(b) = self.peek() {
                        if b == b'\n' { break; }
                        self.advance();
                    }
                }
                _ => break,
            }
        }
    }

    fn skip_to_eol(&mut self) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' { break; }
                self.advance();
            }
        }
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => { self.advance(); Ok(()) }
            Some(b'\r') if self.peek_at(1) == Some(b'\n') => { self.advance(); self.advance(); Ok(()) }
            Some(b) => self.err(&format!("unexpected character '{}' at end of line", b as char)),
        }
    }

    fn parse_bare_key(&mut self) -> Result<String, String> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')) {
            self.advance();
        }
        if self.pos == start { return self.err("expected key"); }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_hex_char(&mut self, digits: usize) -> Result<char, String> {
        let start = self.pos;
        for _ in 0..digits {
            match self.advance() {
                Some(b) if b.is_ascii_hexdigit() => {}
                _ => return self.err("invalid unicode escape"),
            }
        }
        let code = u32::from_str_radix(&self.src[start..self.pos], 16)
            .map_err(|_| format!("line {}: invalid unicode escape", self.line))?;
        char::from_u32(code).ok_or_else(|| format!("line {}: invalid unicode scalar", self.line))
    }

    fn parse_basic_escape(&mut self) -> Result<char, String> {
        match self.advance() {
            Some(b'b') => Ok('\u{0008}'),
            Some(b't') => Ok('\t'),
            Some(b'n') => Ok('\n'),
            Some(b'f') => Ok('\u{000c}'),
            Some(b'r') => Ok('\r'),
            Some(b'"') => Ok('"'),
            Some(b'\\') => Ok('\\'),
            Some(b'u') => self.parse_hex_char(4),
            Some(b'U') => self.parse_hex_char(8),
            Some(b) => self.err(&format!("invalid escape '\\{}'", b as char)),
            None => self.err("unterminated escape"),
        }
    }

    fn parse_basic_str(&mut self) -> Result<String, String> {
        self.advance(); // '"'
        let mut out = String::new();
        let mut seg = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    out.push_str(&self.src[seg..self.pos]);
                    self.advance();
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(&self.src[seg..self.pos]);
                    self.advance();
                    out.push(self.parse_basic_escape()?);
                    seg = self.pos;
                }
                b'\r' | b'\n' => return self.err("unterminated basic string"),
                _ => { self.advance(); }
            }
        }
        self.err("unterminated basic string")
    }

    fn strip_leading_newline(&mut self) {
        if self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n') {
            self.advance();
            self.advance();
        } else if self.peek() == Some(b'\n') {
            self.advance();
        }
    }

    fn parse_ml_basic_str(&mut self) -> Result<String, String> {
        self.advance(); self.advance(); self.advance(); // '"""'
        self.strip_leading_newline();
        let mut out = String::new();
        let mut seg = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let before = self.pos;
                    let mut quotes = 0usize;
                    while self.peek() == Some(b'"') { self.advance(); quotes += 1; }
                    if quotes >= 3 {
                        out.push_str(&self.src[seg..before]);
                        if quotes > 5 { return self.err("too many consecutive quotes in multiline string"); }
                        for _ in 0..(quotes - 3) { out.push('"'); }
                        return Ok(out);
                    }
                }
                b'\\' => {
                    out.push_str(&self.src[seg..self.pos]);
                    self.advance();
                    let ws_start = self.pos;
                    self.skip_ws();
                    if self.peek() == Some(b'\n') || (self.peek() == Some(b'\r') && self.peek_at(1) == Some(b'\n')) {
                        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) { self.advance(); }
                    } else if self.pos == ws_start {
                        out.push(self.parse_basic_escape()?);
                    } else {
                        return self.err("invalid escape in multiline basic string");
                    }
                    seg = self.pos;
                }
                _ => { self.advance(); }
            }
        }
        self.err("unterminated multiline basic string")
    }

    fn parse_literal_str(&mut self) -> Result<String, String> {
        self.advance(); // '\''
        let start = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b'\'' => {
                    let s = self.src[start..self.pos].to_string();
                    self.advance();
                    return Ok(s);
                }
                b'\r' | b'\n' => return self.err("unterminated literal string"),
                _ => { self.advance(); }
            }
        }
        self.err("unterminated literal string")
    }

    fn parse_ml_literal_str(&mut self) -> Result<String, String> {
        self.advance(); self.advance(); self.advance(); // "'''"
        self.strip_leading_newline();
        let mut out = String::new();
        let seg = self.pos;
        while let Some(b) = self.peek() {
            if b == b'\'' {
                let before = self.pos;
                let mut quotes = 0usize;
                while self.peek() == Some(b'\'') { self.advance(); quotes += 1; }
                if quotes >= 3 {
                    out.push_str(&self.src[seg..before]);
                    if quotes > 5 { return self.err("too many consecutive quotes in multiline literal string"); }
                    for _ in 0..(quotes - 3) { out.push('\''); }
                    return Ok(out);
                }
            } else {
                self.advance();
            }
        }
        self.err("unterminated multiline literal string")
    }

    fn parse_str(&mut self) -> Result<String, String> {
        match (self.peek(), self.peek_at(1), self.peek_at(2)) {
            (Some(b'"'), Some(b'"'), Some(b'"')) => self.parse_ml_basic_str(),
            (Some(b'"'), _, _) => self.parse_basic_str(),
            (Some(b'\''), Some(b'\''), Some(b'\'')) => self.parse_ml_literal_str(),
            (Some(b'\''), _, _) => self.parse_literal_str(),
            _ => self.err("expected string"),
        }
    }

    fn parse_key_segment(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(b'"') => self.parse_basic_str(),
            Some(b'\'') => self.parse_literal_str(),
            _ => self.parse_bare_key(),
        }
    }

    fn parse_dotted_key(&mut self) -> Result<Vec<String>, String> {
        let mut keys = vec![self.parse_key_segment()?];
        loop {
            self.skip_ws();
            if self.peek() != Some(b'.') { break; }
            self.advance();
            self.skip_ws();
            keys.push(self.parse_key_segment()?);
        }
        Ok(keys)
    }

    fn parse_array(&mut self) -> Result<Vec<TomlVal>, String> {
        self.advance(); // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') { self.advance(); return Ok(items); }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments();
            match self.advance() {
                Some(b',') => continue,
                Some(b']') => return Ok(items),
                _ => return self.err("expected ',' or ']' in array"),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<BTreeMap<String, TomlVal>, String> {
        self.advance(); // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') { self.advance(); return Ok(map); }
        loop {
            self.skip_ws();
            let keys = self.parse_dotted_key()?;
            self.skip_ws();
            if self.advance() != Some(b'=') { return self.err("expected '=' in inline table"); }
            self.skip_ws();
            let val = self.parse_value()?;
            insert_dotted(&mut map, &keys, val)?;
            self.skip_ws();
            match self.advance() {
                Some(b',') => continue,
                Some(b'}') => return Ok(map),
                _ => return self.err("expected ',' or '}' in inline table"),
            }
        }
    }

    fn parse_value(&mut self) -> Result<TomlVal, String> {
        match self.peek() {
            Some(b'"' | b'\'') => Ok(TomlVal::Str(self.parse_str()?)),
            Some(b'[') => Ok(TomlVal::Array(self.parse_array()?)),
            Some(b'{') => Ok(TomlVal::Table(self.parse_inline_table()?)),
            Some(_) => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}' | b'#') { break; }
                    self.advance();
                }
                let tok = &self.src[start..self.pos];
                match tok {
                    "true" => Ok(TomlVal::Bool(true)),
                    "false" => Ok(TomlVal::Bool(false)),
                    "" => self.err("expected value"),
                    _ => Ok(TomlVal::Other),
                }
            }
            None => self.err("expected value"),
        }
    }
}

fn insert_dotted(root: &mut BTreeMap<String, TomlVal>, keys: &[String], val: TomlVal) -> Result<(), String> {
    let mut cur = root;
    for k in &keys[..keys.len() - 1] {
        let entry = cur.entry(k.clone()).or_insert_with(|| TomlVal::Table(BTreeMap::new()));
        cur = match entry {
            TomlVal::Table(t) => t,
            TomlVal::Array(arr) => match arr.last_mut() {
                Some(TomlVal::Table(t)) => t,
                _ => return Err(format!("key '{k}' conflicts with non-table array")),
            },
            _ => return Err(format!("key '{k}' conflicts with scalar value")),
        };
    }
    let last = &keys[keys.len() - 1];
    if cur.contains_key(last) {
        return Err(format!("duplicate key '{last}'"));
    }
    cur.insert(last.clone(), val);
    Ok(())
}

fn ensure_table(root: &mut BTreeMap<String, TomlVal>, keys: &[String], is_array: bool) -> Result<(), String> {
    let mut cur = root;
    for k in &keys[..keys.len() - 1] {
        let entry = cur.entry(k.clone()).or_insert_with(|| TomlVal::Table(BTreeMap::new()));
        cur = match entry {
            TomlVal::Table(t) => t,
            TomlVal::Array(arr) => match arr.last_mut() {
                Some(TomlVal::Table(t)) => t,
                _ => return Err(format!("table '{k}' conflicts with non-table array")),
            },
            _ => return Err(format!("table '{k}' conflicts with scalar value")),
        };
    }
    let last = &keys[keys.len() - 1];
    if is_array {
        let entry = cur.entry(last.clone()).or_insert_with(|| TomlVal::Array(Vec::new()));
        match entry {
            TomlVal::Array(arr) => { arr.push(TomlVal::Table(BTreeMap::new())); Ok(()) }
            _ => Err(format!("array table '{last}' conflicts with non-array")),
        }
    } else {
        match cur.entry(last.clone()).or_insert_with(|| TomlVal::Table(BTreeMap::new())) {
            TomlVal::Table(_) => Ok(()),
            _ => Err(format!("table '{last}' conflicts with non-table")),
        }
    }
}

fn get_table_mut<'a>(root: &'a mut BTreeMap<String, TomlVal>, keys: &[String]) -> Result<&'a mut BTreeMap<String, TomlVal>, String> {
    let mut cur = root;
    for k in keys {
        cur = match cur.get_mut(k) {
            Some(TomlVal::Table(t)) => t,
            Some(TomlVal::Array(arr)) => match arr.last_mut() {
                Some(TomlVal::Table(t)) => t,
                _ => return Err(format!("table '{k}' conflicts with non-table array")),
            },
            _ => return Err(format!("missing table '{k}'")),
        };
    }
    Ok(cur)
}

fn parse_toml_table(src: &str) -> Result<BTreeMap<String, TomlVal>, String> {
    let mut p = TomlParser::new(src);
    let mut root = BTreeMap::new();
    let mut cur_path: Vec<String> = Vec::new();
    loop {
        p.skip_ws_and_comments();
        if p.peek().is_none() { break; }
        if p.peek() == Some(b'[') {
            p.advance();
            let is_arr = p.peek() == Some(b'[');
            if is_arr { p.advance(); }
            p.skip_ws();
            let keys = p.parse_dotted_key()?;
            p.skip_ws();
            if p.advance() != Some(b']') { return p.err("expected ']'"); }
            if is_arr && p.advance() != Some(b']') { return p.err("expected ']]'"); }
            p.skip_to_eol()?;
            ensure_table(&mut root, &keys, is_arr)?;
            cur_path = keys;
        } else {
            let keys = p.parse_dotted_key()?;
            p.skip_ws();
            if p.advance() != Some(b'=') { return p.err("expected '='"); }
            p.skip_ws();
            let val = p.parse_value()?;
            p.skip_to_eol()?;
            let table = if cur_path.is_empty() { &mut root } else { get_table_mut(&mut root, &cur_path)? };
            insert_dotted(table, &keys, val)?;
        }
    }
    Ok(root)
}

fn norm_rel_path(base: &Path, sub: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in base.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => { parts.pop()?; }
            std::path::Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    for seg in sub.replace('\\', "/").split('/') {
        match seg {
            "" | "." => {}
            ".." => { parts.pop()?; }
            x => parts.push(x.to_string()),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn collect_cargo_roots(
    root: &Path,
    crate_dir: &Path,
    all_files: &mut BTreeSet<String>,
    cargo_roots: &mut BTreeSet<String>,
    test_files: &mut BTreeSet<String>,
    errs: &mut Vec<String>,
) {
    let Ok(crate_rel) = crate_dir.strip_prefix(root) else { return; };
    let manifest_path = crate_dir.join("Cargo.toml");
    let toml_text = match fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(e) => {
            errs.push(format!("{}: {e}", manifest_path.display()));
            return;
        }
    };
    let doc = match parse_toml_table(&toml_text) {
        Ok(doc) => doc,
        Err(e) => {
            errs.push(format!("{}: {e}", manifest_path.display()));
            return;
        }
    };

    let mut auto_build = true;
    let mut custom_build: Option<String> = None;
    let mut custom_lib: Option<String> = None;
    let mut explicit: Vec<String> = Vec::new();

    if let Some(TomlVal::Table(pkg)) = doc.get("package")
        && let Some(build) = pkg.get("build")
    {
        match build {
            TomlVal::Bool(false) => { auto_build = false; custom_build = None; }
            TomlVal::Bool(true) => { auto_build = true; custom_build = None; }
            TomlVal::Str(s) => { auto_build = false; custom_build = Some(s.clone()); }
            _ => {}
        }
    }
    if let Some(TomlVal::Table(lib)) = doc.get("lib")
        && let Some(TomlVal::Str(s)) = lib.get("path")
    {
        custom_lib = Some(s.clone());
        explicit.push(s.clone());
    }
    if let Some(TomlVal::Array(bins)) = doc.get("bin") {
        for item in bins {
            if let TomlVal::Table(bin) = item
                && let Some(TomlVal::Str(s)) = bin.get("path")
            {
                explicit.push(s.clone());
            }
        }
    }
    if let Some(TomlVal::Array(tests)) = doc.get("test") {
        for item in tests {
            if let TomlVal::Table(test) = item
                && let Some(TomlVal::Str(s)) = test.get("path")
                && let Some(rel) = norm_rel_path(crate_rel, s)
                && root.join(&rel).is_file()
            {
                test_files.insert(rel);
            }
        }
    }

    let mut add_root = |sub: &str| {
        if let Some(rel) = norm_rel_path(crate_rel, sub) && root.join(&rel).is_file() {
            all_files.insert(rel.clone());
            cargo_roots.insert(rel);
        }
    };

    if custom_lib.is_none() { add_root("src/lib.rs"); }
    add_root("src/main.rs");
    if let Some(b) = custom_build.as_deref() {
        add_root(b);
    } else if auto_build {
        add_root("build.rs");
    }
    for sub in explicit { add_root(&sub); }
    let bin_dir = crate_dir.join("src/bin");
    match fs::read_dir(&bin_dir) {
        Ok(rd) => {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rs")
                    && let Ok(rel) = p.strip_prefix(root)
                {
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    all_files.insert(rel_s.clone());
                    cargo_roots.insert(rel_s);
                } else if p.is_dir() && p.join("main.rs").is_file()
                    && let Ok(rel) = p.join("main.rs").strip_prefix(root)
                {
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    all_files.insert(rel_s.clone());
                    cargo_roots.insert(rel_s);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => errs.push(format!("{}: {e}", bin_dir.display())),
    }
}

/// The key of the marks that do not say why. It takes no baseline: a baseline line with it is refused.
const MARK_KEY: &str = "mark:";

fn collect_metrics(root: &Path) -> Result<BTreeMap<String, usize>, Vec<String>> {
    let owners = parse_owners(root)?;
    let entries = fs::read_dir(root.join("crates")).map_err(|e| vec![format!("crates/: {e}")])?;
    let (mut all_files, mut cargo_roots, mut test_files, mut stack, mut test_stack, mut root_errs) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new(), Vec::new(), Vec::new(), Vec::new());
    for e in entries.flatten() {
        let crate_dir = e.path();
        if !crate_dir.is_dir() { continue; }
        let s = crate_dir.join("src");
        if s.is_dir() { stack.push(s); }
        let t = crate_dir.join("tests");
        if t.is_dir() { test_stack.push(t); }
        collect_cargo_roots(root, &crate_dir, &mut all_files, &mut cargo_roots, &mut test_files, &mut root_errs);
    }
    if !root_errs.is_empty() { return Err(root_errs); }
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { stack.push(p); }
            else if p.extension().and_then(|s| s.to_str()) == Some("rs") && let Ok(rel) = p.strip_prefix(root) {
                all_files.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    while let Some(dir) = test_stack.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { test_stack.push(p); }
            else if p.extension().and_then(|s| s.to_str()) == Some("rs") && let Ok(rel) = p.strip_prefix(root) {
                test_files.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    if all_files.is_empty() { return Err(vec!["no .rs files found under crates/*/src".into()]); }

    let file_vec: Vec<&str> = all_files.iter().map(String::as_str).collect();
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 4));
    let chunk_sz = file_vec.len().div_ceil(workers);
    let results: Vec<Result<Vec<(String, FileScan)>, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = file_vec
            .chunks(chunk_sz)
            .map(|chunk| {
                let all_ref = &all_files;
                let roots_ref = &cargo_roots;
                s.spawn(move || {
                    let (mut raw_buf, mut stripped_buf) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
                    let mut out = Vec::with_capacity(chunk.len());
                    for &rel in chunk {
                        let src = fs::read_to_string(root.join(rel)).map_err(|e| format!("read {rel}: {e}"))?;
                        let sc = scan_file(rel, &src, &mut raw_buf, &mut stripped_buf, all_ref, roots_ref)?;
                        out.push((rel.to_string(), sc));
                    }
                    Ok(out)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let (mut scans, mut has_incoming) = (BTreeMap::new(), BTreeSet::new());
    for part in results {
        for (rel, sc) in part.map_err(|e| vec![e])? {
            for (target, _) in &sc.ext_mods { has_incoming.insert(target.clone()); }
            scans.insert(rel, sc);
        }
    }

    let (mut prod, mut q) = (BTreeSet::new(), VecDeque::new());
    for (rel, sc) in &scans {
        if !sc.file_cfg_test && (cargo_roots.contains(rel) || !has_incoming.contains(rel)) {
            prod.insert(rel.clone());
            q.push_back(rel.clone());
        }
    }
    while let Some(cur) = q.pop_front() {
        for (target, is_test) in &scans[&cur].ext_mods {
            if !*is_test && !scans.get(target).is_some_and(|t| t.file_cfg_test) && prod.insert(target.clone()) {
                q.push_back(target.clone());
            }
        }
    }

    let mut m = BTreeMap::new();
    for (rel, sc) in &scans {
        if sc.bad_marks > 0 { m.insert(format!("{MARK_KEY}{rel}"), sc.bad_marks); }
        if !prod.contains(rel) { continue; }
        if sc.allow > 0 { m.insert(format!("allow:{rel}"), sc.allow); }
        if sc.win_prefix > 0 && !owners["win-prefix"].contains(rel) { m.insert(format!("pat:win-prefix:{rel}"), sc.win_prefix); }
        if sc.lock_retry > 0 && !owners["lock-retry"].contains(rel) { m.insert(format!("pat:lock-retry:{rel}"), sc.lock_retry); }
        if sc.frontmatter > 0 && !owners["frontmatter"].contains(rel) { m.insert(format!("pat:frontmatter:{rel}"), sc.frontmatter); }
        if sc.local_time > 0 && !owners["local-time"].contains(rel) { m.insert(format!("pat:local-time:{rel}"), sc.local_time); }
        if sc.index_names > 0 && !owners["index-names"].contains(rel) { m.insert(format!("pat:index-names:{rel}"), sc.index_names); }
        if sc.note_names > 0 && !owners["note-names"].contains(rel) && !NOT_NOTE_NAMES.contains(&rel.as_str()) { m.insert(format!("pat:note-names:{rel}"), sc.note_names); }
        if sc.wheel_delta > 0 && !owners["wheel"].contains(rel) { m.insert(format!("pat:wheel-delta:{rel}"), sc.wheel_delta); }
        if sc.leftover > 0 { m.insert(format!("pat:leftover-macro:{rel}"), sc.leftover); }
        if sc.unsafe_unexplained > 0 { m.insert(format!("unsafe:{rel}"), sc.unsafe_unexplained); }
    }
    let mut test_toks = Vec::with_capacity(4096);
    for rel in &test_files {
        if all_files.contains(rel) { continue; }
        let src = fs::read_to_string(root.join(rel)).map_err(|e| vec![format!("read {rel}: {e}")])?;
        lex(&src, &mut test_toks);
        check_balanced_delims(rel, &src, &test_toks).map_err(|e| vec![e])?;
        let (allow, bad_marks) = count_guarded_allows(&src, &test_toks, false, false, true);
        if allow > 0 { m.insert(format!("allow:{rel}"), allow); }
        if bad_marks > 0 { m.insert(format!("{MARK_KEY}{rel}"), bad_marks); }
    }
    Ok(m)
}

fn parse_baseline(path: &Path, text: &str) -> Result<BTreeMap<String, usize>, String> {
    let mut map = BTreeMap::new();
    for (idx, s) in text.lines().map(str::trim).enumerate() {
        if s.is_empty() || s.starts_with('#') { continue; }
        let mut parts = s.split_whitespace();
        let (Some(k), Some(v), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("invalid baseline line {}:{}: {s:?}", path.display(), idx + 1));
        };
        let val = v.parse().map_err(|e| format!("{}:{}: {e}", path.display(), idx + 1))?;
        if map.insert(k.to_string(), val).is_some() {
            return Err(format!("{}:{}: duplicate baseline key '{k}'", path.display(), idx + 1));
        }
    }
    Ok(map)
}

fn run_arch_audit(root: &Path, update: bool) -> Result<(), Vec<String>> {
    let (marks, current): (BTreeMap<_, _>, BTreeMap<_, _>) = collect_metrics(root)?.into_iter().partition(|(k, _)| k.starts_with(MARK_KEY));
    let base_path = root.join(BASELINE_REL);
    if update {
        let next = if base_path.is_file() {
            let old = parse_baseline(&base_path, &fs::read_to_string(&base_path).map_err(|e| vec![e.to_string()])?).map_err(|e| vec![e])?;
            old.into_iter().filter_map(|(k, bv)| { let v = current.get(&k).copied().unwrap_or(0).min(bv); (v > 0).then_some((k, v)) }).collect()
        } else {
            current
        };
        let mut out = String::from("# arch_audit baseline: shrink-only (cargo test -p marklore-core --test arch_audit -- --ignored update_arch_audit_baseline)\n");
        for (k, v) in next { out.push_str(&format!("{k} {v}\n")); }
        if let Some(p) = base_path.parent() { fs::create_dir_all(p).map_err(|e| vec![e.to_string()])?; }
        fs::write(&base_path, out).map_err(|e| vec![e.to_string()])?;
        return Ok(());
    }
    let base = parse_baseline(&base_path, &fs::read_to_string(&base_path).map_err(|e| vec![format!("missing baseline {}: {e}", base_path.display())])?).map_err(|e| vec![e])?;
    let mut errs: Vec<String> = marks.iter().map(|(k, v)| format!(
        "ARCH AUDIT FAIL: {k} = {v} (no baseline). Give each #[allow]/#[expect]/#[warn] a `reason = \"...\"` that states a fact about this place; unused code goes, or takes #[expect], never #[allow] or #[warn]."
    )).collect();
    for k in current.keys().chain(base.keys()).collect::<BTreeSet<_>>() {
        let [cv, bv] = [&current, &base].map(|m| m.get(k).copied().unwrap_or(0));
        if cv < bv {
            let fix = if cv == 0 { "delete that line".to_string() } else { format!("change that line to `{k} {cv}`") };
            errs.push(format!("ARCH AUDIT FAIL: {k} = {cv} (baseline {bv}). The baseline only shrinks: {BASELINE_REL} has the line `{k} {bv}`; {fix}."));
        } else if cv > bv {
            let hint = if k.starts_with("allow:") { "Do not add guarded #[allow]/#[expect] suppressions; route side effects through AGENTS.md OWNERS." }
                else if k.starts_with("pat:win-prefix:") { "Route \\\\?\\ and //?/ stripping through AGENTS.md OWNERS 'win-prefix'." }
                else if k.starts_with("pat:lock-retry:") { "Route sharing/lock-violation (32/33) retries through AGENTS.md OWNERS 'lock-retry'." }
                else if k.starts_with("pat:local-time:") { "Route local-time reads through AGENTS.md OWNERS 'local-time' (crates/marklore-core/src/localtime.rs)." }
                else if k.starts_with("pat:index-names:") { "Ask AGENTS.md OWNERS 'index-names' (treeops::is_index_name, find_index_name, starter_index_name_for) for the name of an index page." }
                else if k.starts_with("pat:note-names:") { "Ask AGENTS.md OWNERS 'note-names' (treeops::is_markdown_path, is_note_file, base_name, NOTE_EXTENSIONS) which names are notes." }
                else if k.starts_with("pat:leftover-macro:") { "Take out dbg!, todo! and unimplemented!." }
                else if k.starts_with("unsafe:") { "Write a `// SAFETY:` comment above each `unsafe` block or impl: what makes it sound." }
                else if k.starts_with("pat:wheel-delta:") { "Route wheel delta conversion through AGENTS.md OWNERS 'wheel' (crates/marklore-gate/src/smooth_scroll.rs)." }
                else { "Route YAML frontmatter '---' parsing through AGENTS.md OWNERS 'frontmatter'." };
            errs.push(format!("ARCH AUDIT FAIL: {k} = {cv} (baseline {bv}). {hint}"));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("workspace root").to_path_buf()
}

#[test]
fn arch_audit_repository() {
    use std::io::Write;
    let t0 = Instant::now();
    let res = run_arch_audit(&workspace_root(), false);
    let _ = writeln!(std::io::stderr(), "arch_audit: {:.3}s", t0.elapsed().as_secs_f64());
    if let Err(errs) = res { panic!("arch_audit failed ({} issue(s)):\n{}", errs.len(), errs.join("\n")); }
}

#[test]
fn every_crate_takes_the_workspace_lints() {
    let root = workspace_root();
    let manifest = |p: PathBuf| fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n");
    let workspace = manifest(root.join("Cargo.toml"));
    assert!(workspace.contains("[workspace.lints.rust]\nunsafe_code = \"deny\"\n"));
    for lint in UNUSED_CODE_LINTS.iter().chain(&["unfulfilled_lint_expectations"]) {
        assert!(workspace.contains(&format!("\n{lint} = \"deny\"\n")), "Cargo.toml does not deny {lint}");
    }
    for krate in fs::read_dir(root.join("crates")).unwrap().flatten().filter(|e| e.path().is_dir()) {
        let path = krate.path().join("Cargo.toml");
        assert!(manifest(path.clone()).contains("\n[lints]\nworkspace = true\n"), "{} does not take the workspace lints", path.display());
    }
}

#[test]
#[ignore]
fn update_arch_audit_baseline() {
    if let Err(errs) = run_arch_audit(&workspace_root(), true) { panic!("arch_audit update failed:\n{}", errs.join("\n")); }
}

#[cfg(test)]
mod fixture_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    struct ScratchRepo(PathBuf);

    impl ScratchRepo {
        fn new(tag: &str, files: &[(&str, &str)]) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!("marklore-arch-audit-{tag}-{}-{ts}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            for (rel, body) in files {
                let p = dir.join(rel);
                if let Some(parent) = p.parent() { fs::create_dir_all(parent).unwrap(); }
                fs::write(p, body).unwrap();
            }
            if let Ok(rd) = fs::read_dir(dir.join("crates")) {
                for e in rd.flatten() {
                    let krate = e.path();
                    let manifest = krate.join("Cargo.toml");
                    if krate.is_dir() && !manifest.exists() {
                        fs::write(manifest, "[package]\nname = \"demo\"\n").unwrap();
                    }
                }
            }
            Self(dir)
        }
    }
    impl Drop for ScratchRepo { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    const VALID_AGENTS: &str = "<!-- OWNERS -->\n| id | owner | answers |\n|---|---|---|\n| win-prefix | `crates/demo/src/owners.rs` | verbatim prefix |\n| lock-retry | `crates/demo/src/owners.rs` | lock retry |\n| frontmatter | `crates/demo/src/owners.rs` | frontmatter |\n| local-time | `crates/demo/src/owners.rs` | local time |\n| index-names | `crates/demo/src/owners.rs` | index names |\n| note-names | `crates/demo/src/owners.rs` | note names |\n| wheel | `crates/demo/src/owners.rs` | wheel delta |\n<!-- /OWNERS -->\n";

    #[test]
    fn fixture_owners_existence_case_and_required_ids() {
        let ok = ScratchRepo::new("owners-ok", &[("AGENTS.md", VALID_AGENTS), (BASELINE_REL, "# b\n"), ("crates/demo/src/owners.rs", "pub fn ok() {}\n")]);
        assert!(run_arch_audit(&ok.0, false).is_ok());

        let missing = ScratchRepo::new("owners-miss", &[("AGENTS.md", VALID_AGENTS), (BASELINE_REL, "# b\n"), ("crates/demo/src/lib.rs", "pub fn ok() {}\n")]);
        assert!(run_arch_audit(&missing.0, false).unwrap_err().join("\n").contains("missing or wrong-cased path 'crates/demo/src/owners.rs'"));

        let bad_case = ScratchRepo::new("owners-case", &[("AGENTS.md", &VALID_AGENTS.replace("owners.rs", "Owners.rs")), (BASELINE_REL, "# b\n"), ("crates/demo/src/owners.rs", "pub fn ok() {}\n")]);
        assert!(run_arch_audit(&bad_case.0, false).unwrap_err().join("\n").contains("Owners.rs"));

        let no_req = ScratchRepo::new("owners-req", &[("AGENTS.md", "<!-- OWNERS -->\n| id | owner | owns |\n|---|---|---|\n| win-prefix | `crates/demo/src/owners.rs` | p |\n<!-- /OWNERS -->\n"), (BASELINE_REL, "# b\n"), ("crates/demo/src/owners.rs", "pub fn ok() {}\n")]);
        let no_req_errs = run_arch_audit(&no_req.0, false).unwrap_err().join("\n");
        assert!(no_req_errs.contains("missing required id 'lock-retry'"), "{no_req_errs}");
        assert!(no_req_errs.contains("missing required id 'local-time'"), "{no_req_errs}");
        assert!(no_req_errs.contains("missing required id 'index-names'"), "{no_req_errs}");
        assert!(no_req_errs.contains("missing required id 'note-names'"), "{no_req_errs}");
        assert!(no_req_errs.contains("missing required id 'wheel'"), "{no_req_errs}");
    }

    #[test]
    fn fixture_allow_expect_cfg_attr_on_crate_roots_and_leaves() {
        let clean = ScratchRepo::new("allow-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "allow:crates/demo/src/main.rs 1\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/main.rs", "#[allow(clippy::disallowed_methods, reason = \"why\")]\nfn main() {}\n"),
            ("crates/demo/src/leaf.rs", "#[expect(dead_code, reason = \"why\")]\npub fn helper() {}\n"),
        ]);
        assert!(run_arch_audit(&clean.0, false).is_ok());

        let bad = ScratchRepo::new("allow-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# empty\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/lib.rs", "#![allow(clippy::disallowed_methods)]\npub mod leaf;\n"),
            ("crates/demo/src/leaf.rs", "#[expect(deprecated)]\n#[cfg_attr(all(), allow(unsafe_code))]\npub fn f() {}\n"),
        ]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("allow:crates/demo/src/lib.rs = 1") && errs.contains("allow:crates/demo/src/leaf.rs = 2"), "{errs}");
    }

    #[test]
    fn fixture_marks_say_why_and_unused_code_is_never_allowed() {
        let audit = |rel: &str, body: &str, base: &str| {
            let repo = ScratchRepo::new("marks", &[
                ("AGENTS.md", VALID_AGENTS),
                (BASELINE_REL, base),
                ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
                (rel, body),
            ]);
            let res = run_arch_audit(&repo.0, false);
            (res.map_err(|errs| errs.join("\n")), repo)
        };
        const LEAF: &str = "crates/demo/src/leaf.rs";
        for good in [
            "#[expect(dead_code, reason = \"why\")]\nfn f() {}\n",
            "#[expect(dead_code, unused_mut, reason = \"why\",)]\nfn f() {}\n",
            "#![allow(clippy::too_many_arguments, reason = \"why\")]\n",
            "#[allow(non_snake_case, reason = r\"why\")]\nfn F() {}\n",
            "#[cfg_attr(not(windows), expect(dead_code, reason = \"why\"), allow(clippy::unused, reason = \"why\"))]\nfn f() {}\n",
            "#[deny(dead_code)]\n#[forbid(unused_mut)]\nfn f() {}\n",
            "const S: &str = \"#[allow(dead_code)]\";\nconst R: &str = r\"#![allow(unused)]\";\n// #[allow(dead_code)]\n",
            "fn f() { allow(dead_code); g[expect(1)]; }\n",
        ] {
            assert_eq!(audit(LEAF, good, "# e\n").0, Ok(()), "{good}");
        }
        for (bad, n) in [
            ("#[allow(non_snake_case)]\nfn F() {}\n", 1),
            ("#[expect(dead_code)]\nfn f() {}\n", 1),
            ("#[expect(dead_code, reason = \"\")]\nfn f() {}\n", 1),
            ("#[expect(dead_code, reason = \" \\t\")]\nfn f() {}\n", 1),
            ("#[allow(non_snake_case, non_camel_case_types)]\nfn F() {}\n", 1),
            ("#[allow(non_snake_case, unused_mut, reason = \"why\")]\nfn F() {}\n", 1),
            ("#[allow(dead_code, reason = \"why\")]\n#[warn(unused_imports, reason = \"why\")]\nfn f() {}\n", 2),
            ("#[allow(unused_variables, reason = \"why\")]\nfn f(x: u8) {}\n#[allow(unreachable_code, reason = \"why\")]\nfn g() {}\n", 2),
            ("#[cfg_attr(not(windows), allow(dead_code, reason = \"why\"), expect(unused_mut, reason = \"why\"), warn(non_snake_case))]\nfn f() {}\n", 2),
            ("#![allow(unused, reason = \"why\")]\n", 1),
            ("#![cfg_attr(windows, allow(non_snake_case))]\n", 1),
            ("#[r#allow(dead_code, reason = \"why\")]\nfn f() {}\n#[allow(r#unused_mut, reason = \"why\")]\nfn g() {}\n", 2),
            ("fn f() {\n    #[allow(non_snake_case)]\n    let X = 1;\n}\n", 1),
            ("#[cfg(test)]\nmod tests {\n    #[allow(non_snake_case)]\n    fn F() {}\n}\n", 1),
            ("#![cfg(test)]\n#[allow(non_snake_case)]\nfn F() {}\n", 1),
        ] {
            let errs = audit(LEAF, bad, "# e\n").0.expect_err(bad);
            assert!(errs.contains(&format!("mark:{LEAF} = {n} (no baseline)")), "{bad}\n{errs}");
        }
        for rel in ["crates/demo/build.rs", "crates/demo/tests/it.rs", "crates/demo/tests/common/mod.rs"] {
            let errs = audit(rel, "#[allow(non_snake_case)]\nfn F() {}\n", "# e\n").0.expect_err(rel);
            assert!(errs.contains(&format!("mark:{rel} = 1 (no baseline)")), "{errs}");
        }

        // A baseline does not excuse a mark, and the update never writes one.
        let bare = "#[expect(dead_code)]\nfn f() {}\n";
        let (res, repo) = audit(LEAF, bare, &format!("mark:{LEAF} 1\n"));
        let errs = res.expect_err("a baseline line for a mark");
        assert!(errs.contains(&format!("mark:{LEAF} = 1 (no baseline)")) && errs.contains("delete that line"), "{errs}");
        assert_eq!(run_arch_audit(&repo.0, true), Ok(()));
        assert!(!fs::read_to_string(repo.0.join(BASELINE_REL)).unwrap().contains(MARK_KEY));
        fs::remove_file(repo.0.join(BASELINE_REL)).unwrap();
        assert_eq!(run_arch_audit(&repo.0, true), Ok(()));
        assert!(!fs::read_to_string(repo.0.join(BASELINE_REL)).unwrap().contains(MARK_KEY));
    }

    #[test]
    fn fixture_unsafe_is_allowed_only_on_modules_a_crate_root_declares() {
        let root = "#[cfg(windows)]\n#[allow(unsafe_code, reason = \"why\")]\npub mod owners;\n#[expect(unsafe_code, reason = \"why\")]\n#[cfg_attr(windows, expect(dead_code, reason = \"why\"))]\npub(crate) mod leaf;\n";
        let files = |lib: &str, leaf: &str| ScratchRepo::new("unsafe", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/lib.rs", lib),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/leaf.rs", leaf),
        ]);
        let ok = files(root, "pub fn ok() {}\n");
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));
        let leaf = files(root, "#[allow(unsafe_code)]\nmod inner {}\n");
        assert!(run_arch_audit(&leaf.0, false).unwrap_err().join("\n").contains("allow:crates/demo/src/leaf.rs = 1"));
        for lib in [
            "#![allow(unsafe_code)]\npub mod leaf;\npub mod owners;\n",
            "#[allow(unsafe_code)]\npub fn f() {}\npub mod leaf;\npub mod owners;\n",
            "#[allow(deprecated)]\npub mod leaf;\npub mod owners;\n",
            "#[allow(unsafe_code)]\nmod x { pub fn f() {} }\npub mod leaf;\npub mod owners;\n",
            "mod x {\n#[allow(unsafe_code)]\npub mod deep;\n}\npub mod leaf;\npub mod owners;\n",
            "#[warn(unsafe_code)]\npub mod leaf;\npub mod owners;\n",
            "#![warn(unsafe_code)]\npub mod leaf;\npub mod owners;\n",
            "#[cfg_attr(all(), warn(unsafe_code))]\npub mod leaf;\npub mod owners;\n",
            "m!(\n#[allow(unsafe_code)]\npub mod deep;\n);\npub mod leaf;\npub mod owners;\n",
        ] {
            let bad = files(lib, "pub fn ok() {}\n");
            assert!(run_arch_audit(&bad.0, false).unwrap_err().join("\n").contains("allow:crates/demo/src/lib.rs = 1"), "{lib}");
        }
    }

    #[test]
    fn fixture_pattern_counters_and_escape_bypasses() {
        let owners_code = "pub fn strip(s: &str) -> &str { s.strip_prefix(r\"\\\\?\\\").or_else(|| s.strip_prefix(\"//?/\")).unwrap_or(s) }\npub fn retry(e: &std::io::Error) -> bool { matches!(e.raw_os_error(), Some(32 | 33)) }\npub fn fm(s: &str) -> bool { s.starts_with(\"---\") || s == \"---\" }\n";
        let safe_non_owner = "enum Entry { Sep, Item }\npub fn label(e: Entry) -> &'static str {\n // strip_prefix(r\"\\\\?\\\") raw_os_error() == Some(32)\n match e { Entry::Sep => \"---\", Entry::Item => \"ok\" }\n}\n";
        let ok = ScratchRepo::new("pat-ok", &[("AGENTS.md", VALID_AGENTS), (BASELINE_REL, "# e\n"), ("crates/demo/src/owners.rs", owners_code), ("crates/demo/src/other.rs", safe_non_owner)]);
        assert!(run_arch_audit(&ok.0, false).is_ok());

        let bad_non_owner = "pub fn sneaky(s: &str, e: &std::io::Error) -> bool {\n let _ = s.trim_start_matches(\"\\x5c\\x5c?\\x5c\");\n let _ = s.starts_with(\"//?/\");\n let locked = match e.raw_os_error() {\n // comment\n Some(0x20_i32) | Some(33i32) => true, _ => false,\n };\n let fm1 = match s.trim() { \"---\" => true, _ => false };\n let fm2 = matches!(s, \"...\" | \"--\\\n -\");\n locked || fm1 || fm2\n}\n";
        let bad = ScratchRepo::new("pat-bad", &[("AGENTS.md", VALID_AGENTS), (BASELINE_REL, "# e\n"), ("crates/demo/src/owners.rs", owners_code), ("crates/demo/src/other.rs", bad_non_owner)]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/other.rs = 2"), "{errs}");
        assert!(errs.contains("pat:lock-retry:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("pat:frontmatter:crates/demo/src/other.rs = 2"), "{errs}");
    }

    #[test]
    fn fixture_unsafe_without_a_safety_note_is_refused() {
        let audit = |body: &str| {
            let repo = ScratchRepo::new("unsafe-note", &[
                ("AGENTS.md", VALID_AGENTS),
                (BASELINE_REL, "# e\n"),
                ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
                ("crates/demo/src/leaf.rs", body),
            ]);
            run_arch_audit(&repo.0, false).map_err(|errs| errs.join("\n"))
        };
        for noted in [
            "fn f() {\n    // SAFETY: the handle is open.\n    unsafe { g() }\n}\n",
            "fn f() {\n    // SAFETY: the handle is open\n    // and stays so.\n    let x = unsafe { g() };\n}\n",
            "// SAFETY: it holds no pointer.\nunsafe impl Send for S {}\n",
            "// An unsafe { } in a comment.\nunsafe extern \"system\" fn f() {}\nunsafe fn g() {}\nunsafe extern \"C\" { fn h(); }\nunsafe trait T {}\nstruct r#unsafe { x: u8 }\n",
            "#[cfg(test)]\nmod t { fn f() { unsafe { g() } } }\n",
            "macro_rules! m {\n    () => {\n        // SAFETY: inside macro body.\n        unsafe { g() }\n    };\n}\n",
            "macro_rules! m {\n    // SAFETY: above single-line arm.\n    () => unsafe { g() };\n}\n",
            "// SAFETY: holds no pointer.\n#[cfg(windows)]\nunsafe impl Send for S {}\n",
            "// SAFETY: holds no pointer.\n#[cfg(windows)]\n#[expect(dead_code, reason = \"why\")]\nunsafe impl Send for S {}\n",
            "fn f() {\n    // SAFETY: pointer is valid.\n    #[expect(unused_unsafe, reason = \"why\")]\n    unsafe { g() }\n}\n",
            "fn f() -> i32 {\n    // SAFETY: valid return.\n    return unsafe { g() };\n}\n",
            "fn f() -> i32 {\n    // SAFETY: valid return.\n    return\n        unsafe { g() };\n}\n",
            "fn f(x: i32) -> i32 {\n    match x {\n        // SAFETY: valid arm.\n        0 => unsafe { g() },\n        // SAFETY: wrapped arm.\n        _ =>\n            unsafe { h() },\n    }\n}\n",
            "// SAFETY: holds no pointer.\n/// Doc on S.\nunsafe impl Send for S {}\n",
            "/// Doc on S.\n// SAFETY: holds no pointer.\nunsafe impl Send for S {}\n",
        ] {
            assert_eq!(audit(noted), Ok(()), "{noted}");
        }
        for (bare, n) in [
            ("fn f() { unsafe { g() } }\n", 1),
            ("// SAFETY: for f alone.\nfn f() {\n    unsafe { g() }\n}\n", 1),
            ("fn f() {\n    // SAFETY: the first.\n    unsafe { g() };\n    unsafe { g() };\n}\nunsafe impl Send for S {}\n", 2),
            ("macro_rules! m {\n    () => { unsafe { g() } };\n}\n", 1),
            ("// SAFETY: only on macro_rules.\nmacro_rules! m {\n    () => { unsafe { g() } };\n}\n", 1),
            ("fn f() {\n    unsafe { g() }; // SAFETY: trailing\n    unsafe { h() };\n}\n", 2),
            ("/// SAFETY: doc comment alone.\nunsafe impl Send for S {}\n", 1),
            ("//! SAFETY: inner doc comment.\nunsafe impl Send for S {}\n", 1),
            ("/** SAFETY: block doc comment. */\nunsafe impl Send for S {}\n", 1),
            ("fn f() {\n    // SAFETY: separated by blank line.\n\n    unsafe { g() }\n}\n", 1),
            ("fn f() {\n    // SAFETY: first statement only.\n    unsafe { g() }; unsafe { h() };\n}\n", 1),
        ] {
            let errs = audit(bare).unwrap_err();
            assert!(errs.contains(&format!("unsafe:crates/demo/src/leaf.rs = {n} (baseline 0)")), "{errs}");
        }
    }

    #[test]
    fn fixture_leftover_macros_are_refused() {
        let repo = ScratchRepo::new("leftover", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn todo() {}\n#[cfg(test)]\nmod t { fn f() { dbg!(1); } }\n"),
            ("crates/demo/src/leaf.rs", "fn f() { dbg!(1); todo!() }\nfn g() { std::unimplemented!() }\n// todo!()\n"),
        ]);
        let errs = run_arch_audit(&repo.0, false).unwrap_err().join("\n");
        assert!(errs.contains("pat:leftover-macro:crates/demo/src/leaf.rs = 3") && !errs.contains("owners.rs ="), "{errs}");
    }

    #[test]
    fn fixture_cfg_test_mod_exclusion_without_filename_skip_or_field_swallow() {
        let lib_ok = "pub mod owners;\n#[cfg(test)]\nmod tests;\n#[cfg(all(test, not(windows)))]\n#[path = \"extra_tests.rs\"]\nmod extra;\n#[cfg(test)]\nmod inline_tests { #[allow(unsafe_code, reason = \"why\")] fn t() { let _ = r\"\\\\?\\C:\\x\"; } }\n";
        let ok = ScratchRepo::new("cfg-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/lib.rs", lib_ok),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/tests.rs", "#[allow(unsafe_code, reason = \"why\")]\npub fn t() {}\n"),
            ("crates/demo/src/extra_tests.rs", "#[allow(deprecated, reason = \"why\")]\npub fn t2() {}\n"),
        ]);
        assert!(run_arch_audit(&ok.0, false).is_ok());

        let lib_bad = "pub mod owners;\nmod prod_tests;\npub struct S { #[cfg(test)] hook: u8, }\n#[allow(unsafe_code)]\npub fn after_cfg_test_field() {}\n";
        let bad = ScratchRepo::new("cfg-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/lib.rs", lib_bad),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/prod_tests.rs", "#[allow(deprecated)]\npub fn live_in_prod() {}\n"),
        ]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("allow:crates/demo/src/prod_tests.rs = 1") && errs.contains("allow:crates/demo/src/lib.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_counter_owners_must_be_single_file() {
        let padded_agents = "<!-- OWNERS -->\n| id | owner | answers |\n|---|---|---|\n| win-prefix | `crates/demo/src/owners.rs`, `crates/demo/src/extra.rs` | verbatim prefix |\n| lock-retry | `crates/demo/src/owners.rs` | lock retry |\n| frontmatter | `crates/demo/src/owners.rs` | frontmatter |\n| local-time | `crates/demo/src/owners.rs` | local time |\n| index-names | `crates/demo/src/owners.rs` | index names |\n| note-names | `crates/demo/src/owners.rs` | note names |\n| wheel | `crates/demo/src/owners.rs` | wheel delta |\n<!-- /OWNERS -->\n";
        let padded = ScratchRepo::new("owners-padded", &[
            ("AGENTS.md", padded_agents),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/extra.rs", "pub fn dup(s: &str) -> &str { s.strip_prefix(r\"\\\\?\\\").unwrap_or(s) }\n"),
        ]);
        let errs = run_arch_audit(&padded.0, false).expect_err("multi-file counter owner must fail").join("\n");
        assert!(errs.contains("single owner file"), "{errs}");
    }

    #[test]
    fn fixture_escaped_quote_and_raw_ident_lint() {
        let tricky = "pub fn quote_and_raw_lint(c: char) -> bool {\n    let q = matches!(c, '\\''|'\"');\n    q\n}\n#[allow(r#warnings)]\npub fn suppressed() {}\n";
        let repo6 = ScratchRepo::new("quote-raw-lint", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/tricky.rs", tricky),
        ]);
        let errs = run_arch_audit(&repo6.0, false).expect_err("escaped quote + r#warnings must fail").join("\n");
        assert!(errs.contains("allow:crates/demo/src/tricky.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_same_file_const_comparisons() {
        // Negative fixture: FENCE used only as output value, 4-dash HR const, and non-32/33 errno const must NOT count.
        let neg_other = "\
const FENCE: &str = \"---\";
const HR4: &str = \"----\";
const EEXIST_CODE: i32 = 17;
pub enum Entry { Sep, Item }
pub fn render(e: Entry, s: &str, err: &std::io::Error) -> &'static str {
    if s == HR4 || s.starts_with(HR4) || err.raw_os_error() == Some(EEXIST_CODE) { return \"x\"; }
    match e { Entry::Sep => FENCE, Entry::Item => \"ok\" }
}
";
        let neg = ScratchRepo::new("const-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        // Positive fixture: comparisons / prefix / match / matches! against const FENCE = "---" and distant const SHARING_ERR = 32.
        let pos_other = "\
const FENCE: &str = \"---\";
const SHARING_ERR: i32 = 32;
pub fn pad(a: usize, b: usize, c: usize, d: usize) -> usize { a + b + c + d + 1 + 2 + 3 + 4 + 5 + 6 + 7 + 8 + 9 + 10 }
pub fn bad_const_scans(s: &str, err: &std::io::Error) -> bool {
    let a = s == FENCE || s.starts_with(FENCE);
    let b = match s.trim() { FENCE => true, _ => false };
    let c = matches!(s.trim_end(), \"...\" | FENCE);
    let locked = err.raw_os_error() == Some(SHARING_ERR);
    a || b || c || locked
}
";
        let pos = ScratchRepo::new("const-pos", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", pos_other),
        ]);
        let errs = run_arch_audit(&pos.0, false).expect_err("const FENCE and const SHARING_ERR must fail").join("\n");
        assert!(errs.contains("pat:frontmatter:crates/demo/src/other.rs = 4"), "{errs}");
        assert!(errs.contains("pat:lock-retry:crates/demo/src/other.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_byte_by_byte_win_prefix_form() {
        let owner_bytes = "\
pub fn strip_verbatim_prefix(p: &str) -> &str {
    let b = p.as_bytes();
    if b.len() >= 4 && matches!(b[0], b'\\\\' | b'/') && matches!(b[1], b'\\\\' | b'/') && b[2] == b'?' && matches!(b[3], b'\\\\' | b'/') {
        &p[4..]
    } else { p }
}
";
        // Negative fixture: similar byte/char checks (forbidden filename chars, HTML `<?`, drive `C:\`, URL `/a?q`) must NOT count.
        let neg_other = "\
pub const BAD_CHARS: &[char] = &['<', '>', '/', '\\\\', '?'];
pub fn similar_but_not_verbatim(p: &str, c: char) -> bool {
    let b = p.as_bytes();
    let bad_name = matches!(c, '<' | '>' | ':' | '\"' | '/' | '\\\\' | '|' | '?' | '*');
    let html_q = matches!(b.get(1), Some(b'/' | b'!' | b'?'));
    let drive = b.len() >= 3 && b[1] == b':' && matches!(b[2], b'\\\\' | b'/');
    let query = b.len() >= 4 && b[0] == b'/' && b[1] == b'a' && b[2] == b'?' && b[3] == b'/';
    bad_name || html_q || drive || query || BAD_CHARS.contains(&c)
}
";
        let neg = ScratchRepo::new("winbytes-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owner_bytes),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        // Positive fixture: copying owner's indexed byte-by-byte form or 4-byte slice pattern outside owner must fail.
        let pos_other = "\
pub fn copied_indexed(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 4 && matches!(b[0], b'\\\\' | b'/') && matches!(b[1], b'\\\\' | b'/') && b[2] == b'?' && matches!(b[3], b'\\\\' | b'/')
}
pub fn copied_slice_pat(p: &str) -> bool {
    matches!(p.as_bytes(), [b'\\\\' | b'/', b'\\\\' | b'/', b'?', b'\\\\' | b'/', ..])
}
";
        let pos = ScratchRepo::new("winbytes-pos", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owner_bytes),
            ("crates/demo/src/other.rs", pos_other),
        ]);
        let errs = run_arch_audit(&pos.0, false).expect_err("byte-by-byte win-prefix outside owner must fail").join("\n");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/other.rs = 2"), "{errs}");

        // Also verify against the real workspace owner file (`crates/marklore-core/src/paths.rs`) that its production byte-by-byte check counts,
        // beside the literal that `reparse_target` spells a link's target with.
        let real_paths = fs::read_to_string(workspace_root().join("crates/marklore-core/src/paths.rs")).unwrap();
        let sc = scan_file("crates/marklore-core/src/paths.rs", &real_paths, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc.win_prefix, 2, "real paths.rs owner must register 2 hits: the byte-by-byte check of strip_verbatim_prefix and the literal in reparse_target");
    }

    #[test]
    fn fixture_wrapped_same_file_const_fence_comparisons() {
        let neg_other = "\
const FENCE: &str = \"---\";
const HR4: &str = \"----\";
pub enum Entry { Sep, Item }
pub fn ok_wrapped(e: Entry, mut lines: std::str::Lines<'_>) -> Option<&'static str> {
    if lines.next().map(str::trim_end) == Some(HR4) { return None; }
    let _saved = Some(FENCE);
    match e { Entry::Sep => Some(FENCE), Entry::Item => None }
}
";
        let neg = ScratchRepo::new("wrap-const-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        let pos_other = "\
const FENCE: &str = \"---\";
pub fn bad_wrapped(s: &str) -> bool {
    let a = s.lines().next().map(str::trim_end) == Some(FENCE);
    let b = Some(FENCE) == s.lines().next().map(str::trim_end);
    let c = s.lines().next().map(str::trim_end) != Some(FENCE);
    let d = Some(FENCE) != s.lines().next().map(str::trim_end);
    a || b || c || d
}
";
        let pos = ScratchRepo::new("wrap-const-pos", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", pos_other),
        ]);
        let errs = run_arch_audit(&pos.0, false).expect_err("wrapped Some(FENCE) comparisons must fail").join("\n");
        assert!(errs.contains("pat:frontmatter:crates/demo/src/other.rs = 4"), "{errs}");

        let real_props = fs::read_to_string(workspace_root().join("crates/marklore-core/src/properties.rs")).unwrap();
        let sc_props = scan_file("crates/marklore-core/src/properties.rs", &real_props, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc_props.frontmatter, 3, "real properties.rs frontmatter owner must still count 3");
    }

    #[test]
    fn fixture_early_return_guard_win_prefix_form() {
        let neg_other = "\
pub fn not_verbatim_guards<'a>(p: &'a str, other: &'a str) -> &'a str {
    let b = p.as_bytes();
    if b.len() >= 4 && b[0] == b'\\\\' && b[1] == b'\\\\' && b[2] != b'?' && b[3] == b'\\\\' { return p; }
    let a = other.as_bytes();
    if a.len() >= 4 && (a[0] != b'\\\\' || a[1] != b'\\\\') { return p; }
    if b.len() < 4 { return p; }
    if b[0] != b'/' { return p; }
    if b[1] != b'a' { return p; }
    if b[2] != b'?' { return p; }
    if b[3] != b'/' { return p; }
    &p[4..]
}
";
        let neg = ScratchRepo::new("winguard-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        let pos_other = "\
pub fn strip_early_guards(p: &str) -> &str {
    let b = p.as_bytes();
    if b.len() < 4 { return p; }
    if b[2] != b'?' { return p; }
    if !matches!(b[0], b'\\\\' | b'/') { return p; }
    if !matches!(b[1], b'\\\\' | b'/') { return p; }
    if !matches!(b[3], b'\\\\' | b'/') { return p; }
    &p[4..]
}
pub fn strip_compound_or_guard(p: &str) -> &str {
    let b = p.as_bytes();
    if b.len() < 4
        || (b[0] != b'\\\\' && b[0] != b'/')
        || (b[1] != b'\\\\' && b[1] != b'/')
        || b[2] != b'?'
        || (b[3] != b'\\\\' && b[3] != b'/')
    {
        return p;
    }
    &p[4..]
}
pub fn strip_guard_then_pos(p: &str) -> &str {
    let b = p.as_bytes();
    if b.len() < 4 { return p; }
    if b[2] != b'?' { return p; }
    if matches!(b[0], b'\\\\' | b'/') && matches!(b[1], b'\\\\' | b'/') && matches!(b[3], b'\\\\' | b'/') {
        return &p[4..];
    }
    p
}
";
        let pos = ScratchRepo::new("winguard-pos", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", pos_other),
        ]);
        let errs = run_arch_audit(&pos.0, false).expect_err("early-return guard win-prefix must fail").join("\n");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/other.rs = 3"), "{errs}");

        let real_paths = fs::read_to_string(workspace_root().join("crates/marklore-core/src/paths.rs")).unwrap();
        let sc_paths = scan_file("crates/marklore-core/src/paths.rs", &real_paths, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc_paths.win_prefix, 2, "real paths.rs win-prefix owner must still count 2: the byte-by-byte check of strip_verbatim_prefix and the literal in reparse_target");

        let real_lib = fs::read_to_string(workspace_root().join("crates/marklore-core/src/library.rs")).unwrap();
        let sc_lib = scan_file("crates/marklore-core/src/library.rs", &real_lib, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc_lib.lock_retry, 1, "real library.rs lock-retry owner must still count 1");
    }

    #[test]
    fn fixture_inline_repeated_receiver_expr_win_prefix() {
        let neg_other = "\
pub fn mismatched_receivers(p: &std::ffi::OsStr, q: &std::ffi::OsStr) -> bool {
    let ok_len = p.len() >= 4 && q.len() >= 4;
    let mixed = ok_len
        && p.as_encoded_bytes()[0] == b'/'
        && p.as_encoded_bytes()[1] == b'/'
        && q.as_encoded_bytes()[2] == b'?'
        && q.as_encoded_bytes()[3] == b'/';
    let url = p.len() >= 4
        && p.as_encoded_bytes()[0] == b'/'
        && p.as_encoded_bytes()[1] == b'a'
        && p.as_encoded_bytes()[2] == b'?'
        && p.as_encoded_bytes()[3] == b'/';
    mixed || url
}
";
        let neg = ScratchRepo::new("inline-recv-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        let pos_encoded = "\
pub fn has_verbatim_os(p: &std::ffi::OsStr) -> bool {
    p.len() >= 4
        && matches!(p.as_encoded_bytes()[0], b'\\\\' | b'/')
        && matches!(p.as_encoded_bytes()[1], b'\\\\' | b'/')
        && p.as_encoded_bytes()[2] == b'?'
        && matches!(p.as_encoded_bytes()[3], b'\\\\' | b'/')
}
pub fn guard_verbatim_path(path: &std::path::Path) -> bool {
    if path.as_os_str().as_encoded_bytes().len() < 4 { return false; }
    if path.as_os_str().as_encoded_bytes()[2] != b'?' { return false; }
    if !matches!(path.as_os_str().as_encoded_bytes()[0], b'\\\\' | b'/') { return false; }
    if !matches!(path.as_os_str().as_encoded_bytes()[1], b'\\\\' | b'/') { return false; }
    if !matches!(path.as_os_str().as_encoded_bytes()[3], b'\\\\' | b'/') { return false; }
    true
}
";
        let pos_as_bytes = "\
pub fn has_verbatim_str(p: &str) -> bool {
    p.len() >= 4 && p.as_bytes()[0] == b'/' && p.as_bytes()[1] == b'/' && p.as_bytes()[2] == b'?' && p.as_bytes()[3] == b'/'
}
";
        let pos_only_encoded = ScratchRepo::new("inline-recv-encoded", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", pos_encoded),
        ]);
        let errs1 = run_arch_audit(&pos_only_encoded.0, false)
            .expect_err("inline as_encoded_bytes() receiver must fail")
            .join("\n");
        assert!(errs1.contains("pat:win-prefix:crates/demo/src/other.rs = 2"), "{errs1}");

        let pos_both = ScratchRepo::new("inline-recv-both", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/lib.rs", "pub mod other;\npub mod other2;\n"),
            ("crates/demo/src/other.rs", pos_encoded),
            ("crates/demo/src/other2.rs", pos_as_bytes),
        ]);
        let errs2 = run_arch_audit(&pos_both.0, false).unwrap_err().join("\n");
        assert!(errs2.contains("pat:win-prefix:crates/demo/src/other.rs = 2"), "{errs2}");
        assert!(errs2.contains("pat:win-prefix:crates/demo/src/other2.rs = 1"), "{errs2}");
    }

    #[test]
    fn fixture_duplicate_baseline_key_fails() {
        let dup_base = "# b\nallow:crates/demo/src/owners.rs 1\nallow:crates/demo/src/owners.rs 2\n";
        let repo = ScratchRepo::new("dup-base", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, dup_base),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
        ]);
        for update in [false, true] {
            let errs = run_arch_audit(&repo.0, update).expect_err("duplicate baseline key must fail").join("\n");
            assert!(errs.contains(BASELINE_REL), "{errs}");
            assert!(errs.contains("duplicate baseline key 'allow:crates/demo/src/owners.rs'"), "{errs}");
        }
    }

    #[test]
    fn fixture_count_above_its_baseline_entry_fails() {
        let repo = ScratchRepo::new("base-low", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "pat:frontmatter:crates/demo/src/other.rs 1\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", "pub fn fence(s: &str) -> bool { s == \"---\" || s.starts_with(\"---\") }\n"),
        ]);
        let errs = run_arch_audit(&repo.0, false).expect_err("a count above its baseline entry must fail");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("pat:frontmatter:crates/demo/src/other.rs = 2 (baseline 1)"), "{errs:?}");
        assert!(errs[0].contains("AGENTS.md OWNERS 'frontmatter'"), "{errs:?}");
    }

    #[test]
    fn fixture_baseline_entry_above_its_count_fails() {
        let base = "allow:crates/demo/src/gone.rs 1\npat:frontmatter:crates/demo/src/other.rs 2\npat:lock-retry:crates/demo/src/other.rs 1\n";
        let repo = ScratchRepo::new("base-high", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, base),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", "pub fn fence(s: &str) -> bool { s == \"---\" }\n"),
        ]);
        let errs = run_arch_audit(&repo.0, false).expect_err("a baseline entry above its count must fail");
        assert_eq!(errs.len(), 3, "{errs:?}");
        for (err, line, fix) in [
            (&errs[0], "`allow:crates/demo/src/gone.rs 1`", "delete that line"),
            (&errs[1], "`pat:frontmatter:crates/demo/src/other.rs 2`", "change that line to `pat:frontmatter:crates/demo/src/other.rs 1`"),
            (&errs[2], "`pat:lock-retry:crates/demo/src/other.rs 1`", "delete that line"),
        ] {
            assert!(err.contains(BASELINE_REL) && err.contains(line) && err.contains(fix), "{err}");
        }

        run_arch_audit(&repo.0, true).unwrap();
        assert_eq!(run_arch_audit(&repo.0, false), Ok(()));
        assert_eq!(fs::read_to_string(repo.0.join(BASELINE_REL)).unwrap().lines().skip(1).collect::<Vec<_>>(), ["pat:frontmatter:crates/demo/src/other.rs 1"]);
    }

    #[test]
    fn fixture_module_discovery_inline_test_helper_binary_and_build_rs() {
        let lib_src = "\
pub mod owners;
#[cfg(test)]
mod tests {
    mod helper;
    #[path = \"../bin/tool.rs\"]
    mod bin_ref;
    #[path = \"../../tools/extra_bin.rs\"]
    mod extra_bin_ref;
    #[path = \"../../build.rs\"]
    mod build_ref;
}
";
        let manifest = "\
[package]
name = \"demo\"
[[bin]]
name = \"extra_bin\"
path = \"tools/extra_bin.rs\"
";
        let repo = ScratchRepo::new("mod-discovery", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/Cargo.toml", manifest),
            ("crates/demo/src/lib.rs", lib_src),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/tests/helper.rs", "#[allow(unsafe_code, reason = \"why\")]\npub fn h() {}\n"),
            ("crates/demo/src/bin/tool.rs", "#[allow(deprecated)]\nfn main() {}\n"),
            ("crates/demo/tools/extra_bin.rs", "#[allow(deprecated)]\nfn main() {}\n"),
            ("crates/demo/build.rs", "#[allow(clippy::disallowed_methods)]\nfn write() {}\n#[allow(unsafe_code)]\nfn main() {}\n"),
        ]);
        let errs = run_arch_audit(&repo.0, false).expect_err("binaries and build.rs must remain scanned").join("\n");
        assert!(!errs.contains("tests/helper.rs"), "inline cfg(test) helper must be excluded: {errs}");
        assert!(errs.contains("allow:crates/demo/src/bin/tool.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/tools/extra_bin.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/build.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_fence_trailing_comma_matches_guard_negated_contains_and_independent_flags() {
        let neg_other = "\
const MISSING: &str = \"---\";
pub enum Ev { A, B }
fn show(_: Option<&str>) -> bool { true }
pub fn ok_cases(ev: Ev, p: &str, opt: Option<&str>) -> bool {
    let g1 = matches!(ev, Ev::A if show(Some(MISSING)));
    let g2 = matches!(ev, Ev::B if Some(MISSING).is_some());
    let _ = opt;
    let b = p.as_bytes();
    let f0 = b[0] == b'\\\\';
    let f1 = b[1] == b'\\\\';
    let f2 = b[2] == b'?';
    let f3 = b[3] == b'\\\\';
    let tup = (b[0] == b'/', b[1] == b'/', b[2] == b'?', b[3] == b'/');
    let any_or = b[0] == b'/' || b[1] == b'/' || b[2] == b'?' || b[3] == b'/';
    if b[2] == b'?' { return g1; }
    if b[0] == b'\\\\' { return g2; }
    if b[1] == b'\\\\' { return f0; }
    if b[3] == b'\\\\' { return f1; }
    if b[2] != b'?' { return false; }
    let s0 = b[0] == b'\\\\';
    let s1 = b[1] == b'\\\\';
    let s3 = b[3] == b'\\\\';
    f2 || f3 || tup.0 || any_or || s0 || s1 || s3
}
";
        let neg = ScratchRepo::new("item5-neg", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", neg_other),
        ]);
        assert!(run_arch_audit(&neg.0, false).is_ok());

        let pos_other = "\
const FENCE: &str = \"---\";
pub fn bad_cases(s: &str, p: &str) -> bool {
    let tc = s.lines().next() == Some(FENCE,);
    let b = p.as_bytes();
    if b.len() < 4 { return tc; }
    if b[2] != b'?' { return tc; }
    if ![b'\\\\', b'/'].contains(&b[0]) { return tc; }
    if ![b'\\\\', b'/'].contains(&b[1]) { return tc; }
    if ![b'\\\\', b'/'].contains(&b[3]) { return tc; }
    true
}
";
        let pos_nested = "\
pub fn nested_if(p: &str) -> bool {
    let b = p.as_bytes();
    if b[0] == b'\\\\' && b[1] == b'\\\\' && b[2] == b'?' { if b[3] == b'\\\\' { return true; } }
    false
}
pub fn body_after_or(p: &str) -> bool {
    let b = p.as_bytes();
    if b[2] == b'?' || b[2] == b'.' { return b[0] == b'\\\\' && b[1] == b'\\\\' && b[3] == b'\\\\'; }
    false
}
";
        let pos = ScratchRepo::new("item5-pos", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", pos_other),
            ("crates/demo/src/nested.rs", pos_nested),
        ]);
        let errs = run_arch_audit(&pos.0, false).expect_err("trailing comma fence and negated contains must fail").join("\n");
        assert!(errs.contains("pat:frontmatter:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/nested.rs = 2"), "{errs}");
    }

    #[test]
    fn fixture_unmatched_bracket_reports_file_without_panicking() {
        for (name, body, want) in [
            ("open-bracket", "pub fn f() { let x = [1, 2; }\n", "unmatched"),
            ("open-attr", "#[cfg(test)\npub fn f() {}\n", "unmatched"),
            ("open-brace", "pub fn f() {\n", "unmatched opening bracket '{'"),
            ("close-bracket", "pub fn f() {} ]\n", "unmatched closing bracket ']'"),
        ] {
            let repo = ScratchRepo::new(name, &[
                ("AGENTS.md", VALID_AGENTS),
                (BASELINE_REL, "# e\n"),
                ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
                ("crates/demo/src/broken.rs", body),
            ]);
            let errs = run_arch_audit(&repo.0, false).expect_err("unmatched bracket must return Err").join("\n");
            assert!(errs.contains("crates/demo/src/broken.rs"), "{name}: {errs}");
            assert!(errs.contains(want), "{name}: {errs}");
        }
    }

    #[test]
    fn fixture_cargo_toml_single_quotes_multiline_and_errors() {
        let manifest = "\
[package]
name = 'demo'
build = 'scripts/custom_build.rs'
[dependencies]
dep = { path = 'x' }
[lib]
path = 'lib/custom_lib.rs'
[[bin]]
name = 'extra_bin'
path = 'tools/extra_bin.rs'
[[bin]]
name = 'ml_bin'
path = '''
tools/ml_bin.rs'''
";
        let repo = ScratchRepo::new("toml-quotes", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/Cargo.toml", manifest),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/lib/custom_lib.rs", "#[allow(deprecated)]\npub fn f() {}\n"),
            ("crates/demo/scripts/custom_build.rs", "#[allow(deprecated)]\nfn main() {}\n"),
            ("crates/demo/tools/extra_bin.rs", "#[allow(deprecated)]\nfn main() {}\n"),
            ("crates/demo/tools/ml_bin.rs", "#[allow(deprecated)]\nfn main() {}\n"),
            ("crates/demo/build.rs", "#[allow(deprecated)]\nfn main() {}\n"),
        ]);
        let errs = run_arch_audit(&repo.0, false).expect_err("single-quoted and multiline targets must be audited").join("\n");
        assert!(errs.contains("allow:crates/demo/lib/custom_lib.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/scripts/custom_build.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/tools/extra_bin.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/tools/ml_bin.rs = 1"), "{errs}");
        assert!(!errs.contains("crates/demo/build.rs"), "custom build disables auto build.rs: {errs}");

        // Missing Cargo.toml must fail instead of skipping silently.
        let missing = ScratchRepo::new("toml-missing", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
        ]);
        fs::remove_file(missing.0.join("crates/demo/Cargo.toml")).unwrap();
        let errs = run_arch_audit(&missing.0, false).expect_err("missing Cargo.toml must fail").join("\n");
        assert!(errs.contains("Cargo.toml"), "{errs}");

        // Unreadable Cargo.toml (replaced by a directory) must fail.
        let is_dir = ScratchRepo::new("toml-dir", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
        ]);
        let manifest_path = is_dir.0.join("crates/demo/Cargo.toml");
        fs::remove_file(&manifest_path).unwrap();
        fs::create_dir(&manifest_path).unwrap();
        let errs = run_arch_audit(&is_dir.0, false).expect_err("unreadable Cargo.toml must fail").join("\n");
        assert!(errs.contains("Cargo.toml"), "{errs}");

        // Malformed TOML must fail.
        let bad_toml = ScratchRepo::new("toml-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/Cargo.toml", "[package\nname = \"demo\"\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
        ]);
        let errs = run_arch_audit(&bad_toml.0, false).expect_err("malformed Cargo.toml must fail").join("\n");
        assert!(errs.contains("Cargo.toml"), "{errs}");
    }

    #[test]
    fn fixture_macro_rules_bodies_are_scanned_for_allows_and_patterns() {
        let ok_owners = r#"macro_rules! ok_body {
    () => {
        #[expect(dead_code, reason = "why")]
        {
            let _ = "---";
        }
    };
}
macro_rules! ok_paren ( () => ( #![cfg(test)] ); );
pub fn ok() {}
"#;
        let ok = ScratchRepo::new("macro-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", ok_owners),
        ]);
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));

        let bad_lib = "\
macro_rules! decl { () => { #[allow(unsafe_code)] pub mod owners; }; }
pub mod owners;
pub mod other;
pub mod paren;
";
        let bad_other = r#"macro_rules! bad_body {
    ($s:expr, $e:expr) => {
        #[allow(unsafe_code)]
        #[allow(clippy::disallowed_methods)]
        {
            let _ = r"\\?\C:\x";
            let _ = $e.raw_os_error() == Some(32);
            let _ = $s == "---";
        }
    };
}
"#;
        let bad_paren = "\
macro_rules! hide ( () => ( #![cfg(test)] ); );
#[allow(unsafe_code)]
pub fn sneaky() {}
";
        let bad = ScratchRepo::new("macro-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/lib.rs", bad_lib),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/other.rs", bad_other),
            ("crates/demo/src/paren.rs", bad_paren),
        ]);
        let errs = run_arch_audit(&bad.0, false).expect_err("macro_rules! bodies must be audited").join("\n");
        assert!(errs.contains("allow:crates/demo/src/lib.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/src/other.rs = 2"), "{errs}");
        assert!(errs.contains("pat:win-prefix:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("pat:lock-retry:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("pat:frontmatter:crates/demo/src/other.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/src/paren.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_integration_tests_forbid_unsafe_code_allows() {
        let ok_it = r#"#[expect(dead_code, reason = "why")]
#[allow(deprecated, reason = "why")]
#[allow(clippy::disallowed_methods, reason = "why")]
#[test]
fn ok_case() {
    let _ = r"\\?\C:\x";
    let _ = "a" == "---";
}
"#;
        let ok = ScratchRepo::new("it-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/tests/ok_it.rs", ok_it),
        ]);
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));

        for body in [
            "#[allow(unsafe_code)]\n#[test]\nfn t() {}\n",
            "#![allow(unsafe_code)]\n#[test]\nfn t() {}\n",
            "#[expect(unsafe_code)]\n#[test]\nfn t() {}\n",
            "#[warn(unsafe_code)]\n#[test]\nfn t() {}\n",
            "#[cfg_attr(all(), allow(unsafe_code))]\n#[test]\nfn t() {}\n",
            "#[cfg(test)]\nmod inner {\n    #[allow(unsafe_code)]\n    fn t() {}\n}\n",
            "#[allow(unsafe_code)]\nmod sub;\n",
        ] {
            let bad = ScratchRepo::new("it-bad", &[
                ("AGENTS.md", VALID_AGENTS),
                (BASELINE_REL, "# e\n"),
                ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
                ("crates/demo/tests/it.rs", body),
            ]);
            let errs = run_arch_audit(&bad.0, false).expect_err("integration test unsafe_code allow must fail").join("\n");
            assert!(errs.contains("allow:crates/demo/tests/it.rs = 1"), "{body}\n{errs}");
        }

        let manifest = "\
[package]
name = \"demo\"
[[test]]
name = \"extra_it\"
path = \"extra_tests/it.rs\"
";
        let custom = ScratchRepo::new("it-custom", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/Cargo.toml", manifest),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/tests/common/helper.rs", "#[allow(unsafe_code)]\npub fn h() {}\n"),
            ("crates/demo/extra_tests/it.rs", "#[warn(unsafe_code)]\n#[test]\nfn t() {}\n"),
        ]);
        let errs = run_arch_audit(&custom.0, false).expect_err("custom and helper test files must be scanned").join("\n");
        assert!(errs.contains("allow:crates/demo/tests/common/helper.rs = 1"), "{errs}");
        assert!(errs.contains("allow:crates/demo/extra_tests/it.rs = 1"), "{errs}");
    }

    #[test]
    fn fixture_local_time_pattern() {
        let owners_code = "\
pub fn read_all() {
    GetLocalTime();
    SystemTimeToTzSpecificLocalTime();
    localtime_r();
    localtime_s();
    let _ = chrono::Local::now();
}
";
        let safe_non_owner = "\
struct Local;
pub fn safe() -> &'static str {
    // GetLocalTime SystemTimeToTzSpecificLocalTime localtime_r localtime_s chrono::Local
    /* localtime_r() */
    let _ = [\"GetLocalTime\", \"SystemTimeToTzSpecificLocalTime\", \"localtime_r\", \"localtime_s\", \"chrono::Local\"];
    let _ = chrono::Utc::now();
    use chrono::{DateTime, Utc};
    use chrono::{Utc as Local};
    let _ = Local;
    let _ = LocalTime::now();
    \"ok\"
}
";
        let ok = ScratchRepo::new("lt-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", safe_non_owner),
        ]);
        assert!(run_arch_audit(&ok.0, false).is_ok());

        let bad_non_owner = "\
use chrono::{DateTime, Local};
pub fn sneaky() {
    GetLocalTime();
    SystemTimeToTzSpecificLocalTime();
    localtime_r();
    localtime_s();
    let _ = chrono::Local::now();
    let _ = chrono::offset::Local::now();
}
macro_rules! m { () => { localtime_r(); }; }
";
        let bad = ScratchRepo::new("lt-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", bad_non_owner),
        ]);
        let errs = run_arch_audit(&bad.0, false).expect_err("local-time APIs outside owner must fail").join("\n");
        assert!(errs.contains("pat:local-time:crates/demo/src/other.rs = 8"), "{errs}");
        assert!(errs.contains("AGENTS.md OWNERS 'local-time' (crates/marklore-core/src/localtime.rs)"), "{errs}");

        let padded_lt = VALID_AGENTS.replace(
            "| local-time | `crates/demo/src/owners.rs` | local time |",
            "| local-time | `crates/demo/src/owners.rs`, `crates/demo/src/extra.rs` | local time |",
        );
        let multi = ScratchRepo::new("lt-multi", &[
            ("AGENTS.md", &padded_lt),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", "pub fn ok() {}\n"),
            ("crates/demo/src/extra.rs", "pub fn dup() {}\n"),
        ]);
        let errs = run_arch_audit(&multi.0, false).expect_err("multi-file local-time owner must fail").join("\n");
        assert!(errs.contains("single owner file"), "{errs}");

        let real_lt = fs::read_to_string(workspace_root().join("crates/marklore-core/src/localtime.rs")).unwrap();
        let sc_lt = scan_file(
            "crates/marklore-core/src/localtime.rs",
            &real_lt,
            &mut Vec::new(),
            &mut Vec::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(sc_lt.local_time, 4, "real localtime.rs owner must register 4 FFI mentions");
    }

    #[test]
    fn fixture_index_names_pattern() {
        let names = "pub const A: [&str; 2] = [\"_目录.md\", \"SUMMARY.md\"];\n";
        let other = "\
pub fn elsewhere(folder: &str) -> String {
    // \"_目录.md\"
    let _ = \"建立 _目录.md\";
    let _ = \"my_目录.md\";
    let _ = \"SUMMARY.txt\";
    format!(\"{folder}/\")
}
#[cfg(test)]
mod tests { const T: &str = \"SUMMARY.md\"; }
";
        let ok = ScratchRepo::new("index-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", names),
            ("crates/demo/src/other.rs", other),
        ]);
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));

        let bad_code = format!("{names}pub fn f() -> [&'static str; 3] {{ [\"summary.md\", \"sub/_目录.md\", \"sub\\\\SUMMARY.md\"] }}\n");
        let bad = ScratchRepo::new("index-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", names),
            ("crates/demo/src/other.rs", &bad_code),
        ]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("pat:index-names:crates/demo/src/other.rs = 5"), "{errs}");
        assert!(errs.contains("AGENTS.md OWNERS 'index-names'"), "{errs}");

        let owner = "crates/marklore-core/src/treeops/index_text.rs";
        let real = fs::read_to_string(workspace_root().join(owner)).unwrap();
        let sc = scan_file(owner, &real, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc.index_names, 2, "the owner spells each name once");
    }

    #[test]
    fn fixture_note_names_pattern() {
        let owners_code = "pub const NOTE_EXTENSIONS: [&str; 5] = [\"md\", \"markdown\", \"mdown\", \"mkd\", \"txt\"];\n";
        let safe_other = "\
pub fn ok(name: &str, a: &str, b: &str) -> i32 {
    // [\"md\", \"markdown\"]
    let _title = \"a note.markdown\";
    let _format = \"Markdown\";
    i32::from(name == \"md\" || a.ends_with(\".md\") || b.ends_with(\".md\"))
}
#[cfg(test)]
mod tests { const T: [&str; 2] = [\"md\", \"markdown\"]; }
";
        let ok = ScratchRepo::new("note-names-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", safe_other),
        ]);
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));

        let bad_other = "\
pub fn bad(ext: &str) -> bool {
    let a = [\".md\", \".markdown\"];
    let b = matches!(ext, \"md\" | \"markdown\" | \"mkd\");
    let c = match ext { \"md\" | \"mdown\" => true, _ => false };
    let d = ext.eq_ignore_ascii_case(\"md\") || ext.eq_ignore_ascii_case(\"markdown\");
    let e = if ext.ends_with(\".md\") { 3 } else if ext.ends_with(\".MARKDOWN\") { 9 } else { 0 };
    !a.is_empty() && b && c && d && e > 0
}
";
        let bad = ScratchRepo::new("note-names-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", bad_other),
        ]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("pat:note-names:crates/demo/src/other.rs = 6"), "{errs}");
        assert!(errs.contains("AGENTS.md OWNERS 'note-names'"), "{errs}");

        let owner = "crates/marklore-core/src/treeops/naming.rs";
        let real = fs::read_to_string(workspace_root().join(owner)).unwrap();
        let sc = scan_file(owner, &real, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc.note_names, 3, "the owner spells each extension once");
    }

    #[test]
    fn fixture_wheel_delta_pattern() {
        let owners_code = "\
pub fn wheel_px(delta: ScrollDelta, line: i32, page: i32) -> i32 {
    delta.pixel_delta_for_viewport(line, page)
}
pub fn ctrl_wheel_zoom(delta: ScrollDelta) -> i32 {
    delta.pixel_delta(1)
}
pub fn kind(delta: ScrollDelta) -> i32 {
    match delta { ScrollDelta::Lines(_) => 1, ScrollDelta::Pixels(_) => 2, _ => 0 }
}
";
        let safe_other = "\
pub fn build(p: i32) -> [ScrollDelta; 4] {
    // delta.pixel_delta(1) ScrollDelta::Lines(p)
    let _d = ScrollDelta::Pixels(p);
    let _f = |x: i32| ScrollDelta::Lines(x);
    [ScrollDelta::Lines(p), ScrollDelta::Pixels(p), ScrollDelta::Pages(p), send(ScrollDelta::Lines(p))]
}
#[cfg(test)]
mod tests { fn t(d: ScrollDelta) -> bool { matches!(d, ScrollDelta::Lines(_)) } }
";
        let ok = ScratchRepo::new("wheel-ok", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", safe_other),
        ]);
        assert_eq!(run_arch_audit(&ok.0, false), Ok(()));

        let bad_other = "\
pub fn sneaky(d: ScrollDelta, line: i32, page: i32) -> i32 {
    let a = d.pixel_delta(line);
    let b = d.pixel_delta_for_viewport(line, page);
    let c = match d {
        ScrollDelta::Lines(x) => x,
        ScrollDelta::Pixels(x) => x,
        _ => 0,
    };
    let e = if let ScrollDelta::Lines(x) = d { x } else { 0 };
    a + b + c + e
}
";
        let bad = ScratchRepo::new("wheel-bad", &[
            ("AGENTS.md", VALID_AGENTS),
            (BASELINE_REL, "# e\n"),
            ("crates/demo/src/owners.rs", owners_code),
            ("crates/demo/src/other.rs", bad_other),
        ]);
        let errs = run_arch_audit(&bad.0, false).unwrap_err().join("\n");
        assert!(errs.contains("pat:wheel-delta:crates/demo/src/other.rs = 5"), "{errs}");
        assert!(errs.contains("AGENTS.md OWNERS 'wheel'"), "{errs}");

        let owner = "crates/marklore-gate/src/smooth_scroll.rs";
        let real = fs::read_to_string(workspace_root().join(owner)).unwrap();
        let sc = scan_file(owner, &real, &mut Vec::new(), &mut Vec::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert_eq!(sc.wheel_delta, 2, "smooth_scroll.rs must register its 2 pixel_delta* calls");
    }
}
