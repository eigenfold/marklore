//! Pure-Rust i18n checker for `crates/marklore-{gate,core,ai}/src`.
//!
//! Verifies:
//! 1. `crates/marklore-core/locales/en.tsv` syntax, uniqueness, placeholder parity,
//!    and absence of CJK ideographs in English values.
//! 2. Every `t("...")`, `tf!("...", ...)`, `lookup_en("...")`, and `// i18n-key`
//!    literal exists in `en.tsv`, `tf!` arguments match placeholders, and
//!    `t_plural(...)` English arguments contain no CJK.
//! 3. Unwrapped CJK / fullwidth UI punctuation literals per file against
//!    `scripts/i18n-baseline.txt` (ratchet mode by default; `I18N_CHECK_UPDATE=1`
//!    locks in lower counts without ever raising; `I18N_CHECK_STRICT=1` fails on
//!    any unwrapped literal).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const SCAN_CRATES: &[&str] = &[
    "crates/marklore-gate/src",
    "crates/marklore-core/src",
    "crates/marklore-ai/src",
];

fn is_cjk(c: char) -> bool {
    let cp = c as u32;
    (0x3400..=0x9FFF).contains(&cp) || (0xF900..=0xFAFF).contains(&cp)
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

fn is_fullwidth_ui_punct(c: char) -> bool {
    matches!(c, '：' | '；' | '（' | '）' | '“' | '”' | '《' | '》')
}

fn has_ui_cjk_or_punct(s: &str) -> bool {
    s.chars().any(|c| is_cjk(c) || is_fullwidth_ui_punct(c))
}

fn extract_placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    i += 2;
                    continue;
                }
                let start = i + 1;
                let mut j = start;
                let mut closed = false;
                while j < bytes.len() {
                    if bytes[j] == b'{' {
                        break;
                    }
                    if bytes[j] == b'}' {
                        out.push(s[start..j].to_string());
                        i = j + 1;
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    i += 1;
                }
            }
            b'}' if i + 1 < bytes.len() && bytes[i + 1] == b'}' => i += 2,
            _ => i += 1,
        }
    }
    out
}

fn placeholders_match(zh: &str, en: &str) -> bool {
    let mut z = extract_placeholders(zh);
    let mut e = extract_placeholders(en);
    z.sort();
    e.sort();
    if z == e {
        return true;
    }
    if !z.is_empty() && z.iter().all(String::is_empty) {
        let mut expected: Vec<String> = (0..z.len()).map(|idx| idx.to_string()).collect();
        expected.sort();
        if e == expected {
            return true;
        }
    }
    false
}

fn unescape_tsv(raw: &str, line_no: usize) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    return Err(format!("locales/en.tsv:{line_no}: unknown escape \\{other}"));
                }
                None => return Err(format!("locales/en.tsv:{line_no}: trailing backslash")),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

fn parse_en_tsv(content: &str) -> (HashMap<String, String>, Vec<String>) {
    let mut table = HashMap::new();
    let mut errors = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_zh, raw_en)) = line.split_once('\t') else {
            errors.push(format!("locales/en.tsv:{line_no}: missing tab separator"));
            continue;
        };
        if raw_en.contains('\t') {
            errors.push(format!(
                "locales/en.tsv:{line_no}: extra tab (escape literal tab as \\t)"
            ));
            continue;
        }
        let zh = match unescape_tsv(raw_zh, line_no) {
            Ok(v) => v,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let en = match unescape_tsv(raw_en, line_no) {
            Ok(v) => v,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if zh.is_empty() {
            errors.push(format!("locales/en.tsv:{line_no}: empty Chinese key"));
            continue;
        }
        if en.is_empty() {
            errors.push(format!(
                "locales/en.tsv:{line_no}: empty English value for {zh:?}"
            ));
            continue;
        }
        if table.contains_key(&zh) {
            errors.push(format!("locales/en.tsv:{line_no}: duplicate key {zh:?}"));
            continue;
        }
        if has_cjk(&en) {
            errors.push(format!(
                "locales/en.tsv:{line_no}: CJK character in English value for {zh:?}: {en:?}"
            ));
        }
        if !placeholders_match(&zh, &en) {
            errors.push(format!(
                "locales/en.tsv:{line_no}: placeholder mismatch for {zh:?} -> {en:?}"
            ));
        }
        table.insert(zh, en);
    }
    (table, errors)
}

fn unescape_rust_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        match bytes[i] {
            b'n' => {
                out.push('\n');
                i += 1;
            }
            b'r' => {
                out.push('\r');
                i += 1;
            }
            b't' => {
                out.push('\t');
                i += 1;
            }
            b'\\' => {
                out.push('\\');
                i += 1;
            }
            b'"' => {
                out.push('"');
                i += 1;
            }
            b'\'' => {
                out.push('\'');
                i += 1;
            }
            b'0' => {
                out.push('\0');
                i += 1;
            }
            b'\n' | b'\r' => {
                i += 1;
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                    i += 1;
                }
            }
            b'u' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => {
                if let Some(rel_end) = raw[i + 2..].find('}') {
                    let hx = raw[i + 2..i + 2 + rel_end].replace('_', "");
                    if let Ok(cp) = u32::from_str_radix(&hx, 16)
                        && let Some(ch) = char::from_u32(cp)
                    {
                        out.push(ch);
                        i += 2 + rel_end + 1;
                        continue;
                    }
                }
                out.push_str("\\u");
                i += 1;
            }
            b'x' if i + 2 < bytes.len() => {
                if let Ok(cp) = u8::from_str_radix(&raw[i + 1..i + 3], 16) {
                    out.push(cp as char);
                    i += 3;
                } else {
                    out.push_str("\\x");
                    i += 1;
                }
            }
            _ => {
                out.push('\\');
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn should_skip_file(rel: &str) -> bool {
    rel.ends_with("_tests.rs")
        || rel.ends_with("/tests.rs")
        || rel.contains("/tests/")
        || rel.starts_with("crates/marklore-gate/src/script/")
        || rel.starts_with("crates/marklore-core/src/bin/")
        || matches!(
            rel,
            "crates/marklore-core/src/cjk_level1.rs" | "crates/marklore-core/src/i18n.rs"
        )
}

fn detect_enclosing_call(src: &str, str_start: usize) -> (&str, usize, Option<usize>) {
    let bytes = src.as_bytes();
    let look = str_start.saturating_sub(400);
    let mut depth_p = 0usize;
    let mut depth_b = 0usize;
    let mut depth_c = 0usize;
    let mut arg_idx = 0usize;
    let mut in_str = false;
    let mut open_pos = None;
    let mut i = str_start;
    while i > look {
        i -= 1;
        let ch = bytes[i];
        if ch == b'"' && (i == look || bytes[i - 1] != b'\\') {
            in_str = !in_str;
            continue;
        }
        if in_str {
            continue;
        }
        match ch {
            b')' => depth_p += 1,
            b'(' => {
                if depth_p == 0 && depth_b == 0 && depth_c == 0 {
                    open_pos = Some(i);
                    break;
                }
                depth_p = depth_p.saturating_sub(1);
            }
            b']' => depth_b += 1,
            b'[' => depth_b = depth_b.saturating_sub(1),
            b'}' => depth_c += 1,
            b'{' => depth_c = depth_c.saturating_sub(1),
            b',' if depth_p == 0 && depth_b == 0 && depth_c == 0 => arg_idx += 1,
            _ => {}
        }
    }
    let Some(open) = open_pos else {
        return ("", 0, None);
    };
    let mut end = open;
    while end > look && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > look
        && (bytes[start - 1].is_ascii_alphanumeric()
            || matches!(bytes[start - 1], b'_' | b'!' | b':'))
    {
        start -= 1;
    }
    (&src[start..end], arg_idx, Some(open))
}

fn extract_call_body(src: &str, open_pos: usize) -> &str {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = open_pos;
    let mut in_str = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            match src[i..].find('\n') {
                Some(rel) => i += rel + 1,
                None => break,
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &src[open_pos + 1..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    ""
}

fn split_top_level_args(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut args = Vec::new();
    let mut seg_start = 0usize;
    let mut dp = 0usize;
    let mut db = 0usize;
    let mut dc = 0usize;
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'(' => dp += 1,
            b')' => dp = dp.saturating_sub(1),
            b'[' => db += 1,
            b']' => db = db.saturating_sub(1),
            b'{' => dc += 1,
            b'}' => dc = dc.saturating_sub(1),
            b',' if dp == 0 && db == 0 && dc == 0 => {
                args.push(body[seg_start..i].trim());
                seg_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = body[seg_start..].trim();
    if !tail.is_empty() {
        args.push(tail);
    }
    args
}

fn scan_rust_source(
    rel_path: &str,
    src: &str,
    en_table: &HashMap<String, String>,
) -> (Vec<(usize, String)>, Vec<String>) {
    let lines: Vec<&str> = src.lines().collect();
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut unwrapped = Vec::new();
    let mut errors = Vec::new();
    let mut checked_t_plural = HashSet::new();

    let mut i = 0usize;
    let mut line = 1usize;
    let mut brace_depth = 0usize;
    let mut pending_cfg_test = false;
    let mut cfg_test_depth: Option<usize> = None;

    while i < n {
        let c = bytes[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        // Line comment
        if c == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            match src[i..].find('\n') {
                Some(rel) => i += rel,
                None => break,
            }
            continue;
        }
        // Nested block comment
        if c == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < n && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // #[cfg(test)]
        if c == b'#' && src[i..].starts_with("#[cfg(test)]") {
            pending_cfg_test = true;
            i += 12;
            continue;
        }
        if c == b'{' {
            if pending_cfg_test && cfg_test_depth.is_none() {
                cfg_test_depth = Some(brace_depth);
                pending_cfg_test = false;
            }
            brace_depth += 1;
            i += 1;
            continue;
        }
        if c == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            if let Some(d) = cfg_test_depth
                && brace_depth <= d
            {
                cfg_test_depth = None;
            }
            i += 1;
            continue;
        }
        if c == b';' && pending_cfg_test && cfg_test_depth.is_none() {
            pending_cfg_test = false;
            i += 1;
            continue;
        }

        let prev_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] >= 0x80);

        // Raw string literal: r#"..."# / br#"..."# / cr#"..."#
        if !prev_ident
            && (c == b'r' || (matches!(c, b'b' | b'c') && i + 1 < n && bytes[i + 1] == b'r'))
        {
            let k = if c == b'r' { i + 1 } else { i + 2 };
            let mut hashes = 0usize;
            while k + hashes < n && bytes[k + hashes] == b'#' {
                hashes += 1;
            }
            if k + hashes < n && bytes[k + hashes] == b'"' {
                let str_start = i;
                let start_line = line;
                let p = k + hashes + 1;
                let mut end_tok = String::with_capacity(hashes + 1);
                end_tok.push('"');
                for _ in 0..hashes {
                    end_tok.push('#');
                }
                let Some(rel_end) = src[p..].find(&end_tok) else {
                    break;
                };
                let content = &src[p..p + rel_end];
                line += content.bytes().filter(|&b| b == b'\n').count();
                i = p + rel_end + end_tok.len();
                if cfg_test_depth.is_none() {
                    handle_literal(
                        rel_path,
                        start_line,
                        src,
                        str_start,
                        content,
                        &lines,
                        en_table,
                        &mut unwrapped,
                        &mut errors,
                        &mut checked_t_plural,
                    );
                }
                continue;
            }
        }

        // Normal string literal: "..." / b"..." / c"..."
        if c == b'"'
            || (!prev_ident && matches!(c, b'b' | b'c') && i + 1 < n && bytes[i + 1] == b'"')
        {
            let str_start = i;
            let start_line = line;
            let q = if c == b'"' { i } else { i + 1 };
            let mut p = q + 1;
            let mut closed = false;
            while p < n {
                if bytes[p] == b'\n' {
                    line += 1;
                }
                if bytes[p] == b'\\' {
                    if p + 1 < n && bytes[p + 1] == b'\n' {
                        line += 1;
                    }
                    p += 2;
                    continue;
                }
                if bytes[p] == b'"' {
                    let content = unescape_rust_string(&src[q + 1..p]);
                    i = p + 1;
                    closed = true;
                    if cfg_test_depth.is_none() {
                        handle_literal(
                            rel_path,
                            start_line,
                            src,
                            str_start,
                            &content,
                            &lines,
                            en_table,
                            &mut unwrapped,
                            &mut errors,
                            &mut checked_t_plural,
                        );
                    }
                    break;
                }
                p += 1;
            }
            if !closed {
                break;
            }
            continue;
        }

        // Char literal vs lifetime
        if c == b'\'' && i + 1 < n {
            if bytes[i + 1] == b'\\' {
                let mut p = i + 2;
                while p < n && bytes[p] != b'\'' && bytes[p] != b'\n' {
                    p += 1;
                }
                if p < n && bytes[p] == b'\'' {
                    i = p + 1;
                    continue;
                }
            } else if let Some(ch) = src[i + 1..].chars().next() {
                let after = i + 1 + ch.len_utf8();
                if after < n && bytes[after] == b'\'' {
                    i = after + 1;
                    continue;
                }
            }
        }

        i += 1;
    }

    (unwrapped, errors)
}

#[allow(clippy::too_many_arguments)]
fn handle_literal(
    rel_path: &str,
    line_no: usize,
    src: &str,
    str_start: usize,
    val: &str,
    lines: &[&str],
    en_table: &HashMap<String, String>,
    unwrapped: &mut Vec<(usize, String)>,
    errors: &mut Vec<String>,
    checked_t_plural: &mut HashSet<usize>,
) {
    let line_text = lines.get(line_no.saturating_sub(1)).copied().unwrap_or("");
    if line_text.contains("i18n-ignore") || val == "_目录.md" {
        return;
    }

    let (call_name, arg_idx, open_pos) = detect_enclosing_call(src, str_start);
    let short_call = call_name.rsplit("::").next().unwrap_or(call_name);

    if line_text.contains("i18n-key") {
        if has_ui_cjk_or_punct(val) && !en_table.contains_key(val) {
            errors.push(format!(
                "{rel_path}:{line_no}: i18n-key {val:?} missing from locales/en.tsv"
            ));
        }
        return;
    }

    if matches!(short_call, "t" | "lookup_en") && arg_idx == 0 {
        if !en_table.contains_key(val) {
            errors.push(format!(
                "{rel_path}:{line_no}: {short_call}({val:?}) missing from locales/en.tsv"
            ));
        }
        return;
    }

    if short_call == "tf!" && arg_idx == 0 {
        if !en_table.contains_key(val) {
            errors.push(format!(
                "{rel_path}:{line_no}: tf!({val:?}) missing from locales/en.tsv"
            ));
        } else if let Some(open) = open_pos {
            let body = extract_call_body(src, open);
            let args = split_top_level_args(body);
            let val_args = if args.len() > 1 { &args[1..] } else { &[] };
            let phs = extract_placeholders(val);
            let mut named_args = Vec::new();
            let mut pos_args = Vec::new();
            for a in val_args {
                if let Some((k, _)) = a.split_once("=>") {
                    named_args.push(k.trim().to_string());
                } else {
                    pos_args.push(*a);
                }
            }
            if !named_args.is_empty() && !pos_args.is_empty() {
                errors.push(format!(
                    "{rel_path}:{line_no}: tf!({val:?}) mixes named and positional args"
                ));
            } else if !named_args.is_empty() {
                let ph_set: BTreeSet<&str> = phs.iter().map(String::as_str).collect();
                let arg_set: BTreeSet<&str> = named_args.iter().map(String::as_str).collect();
                if ph_set != arg_set {
                    errors.push(format!(
                        "{rel_path}:{line_no}: tf!({val:?}) named args {named_args:?} != placeholders {phs:?}"
                    ));
                }
            } else if !pos_args.is_empty() {
                if !phs
                    .iter()
                    .all(|p| p.is_empty() || p.bytes().all(|b| b.is_ascii_digit()))
                {
                    errors.push(format!(
                        "{rel_path}:{line_no}: tf!({val:?}) has named placeholders {phs:?} but positional args"
                    ));
                } else {
                    let needed = phs.iter().filter(|p| p.is_empty()).count();
                    if needed > 0 && needed != pos_args.len() {
                        errors.push(format!(
                            "{rel_path}:{line_no}: tf!({val:?}) expects {needed} args, got {}",
                            pos_args.len()
                        ));
                    }
                }
            } else if !phs.is_empty() {
                errors.push(format!(
                    "{rel_path}:{line_no}: tf!({val:?}) has placeholders {phs:?} but no args"
                ));
            }
        }
        return;
    }

    if short_call == "t_plural" {
        if arg_idx == 1 {
            if let Some(open) = open_pos
                && checked_t_plural.insert(open)
            {
                let body = extract_call_body(src, open);
                let args = split_top_level_args(body);
                if args.len() != 4 {
                    errors.push(format!(
                        "{rel_path}:{line_no}: t_plural expects 4 args, got {}",
                        args.len()
                    ));
                }
            }
        } else if matches!(arg_idx, 2 | 3) && has_cjk(val) {
            errors.push(format!(
                "{rel_path}:{line_no}: CJK in t_plural English arg {val:?}"
            ));
        }
        return;
    }

    if matches!(short_call, "eprintln!" | "log" | "log_panic") {
        return;
    }

    if has_ui_cjk_or_punct(val) {
        unwrapped.push((line_no, val.to_string()));
    }
}

fn parse_baseline(content: &str) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        if let (Some(k), Some(v), None) = (parts.next(), parts.next(), parts.next())
            && let Ok(n) = v.parse::<usize>()
        {
            map.insert(k.to_string(), n);
        }
    }
    map
}

fn format_baseline(counts: &BTreeMap<String, usize>) -> String {
    let mut out = String::from(
        "# i18n-check baseline: unwrapped UI literals per file (may only shrink; --update locks in gains)\n",
    );
    for (rel, &count) in counts {
        if count > 0 {
            out.push_str(&format!("{rel} {count}\n"));
        }
    }
    out
}

fn check_ratchet(
    file_counts: &BTreeMap<String, usize>,
    file_hits: &BTreeMap<String, Vec<(usize, String)>>,
    baseline: &BTreeMap<String, usize>,
) -> (Vec<String>, bool, BTreeMap<String, usize>) {
    let mut failures = Vec::new();
    let mut shrunk = false;
    let mut next_baseline = BTreeMap::new();
    let mut all_files: BTreeSet<&str> = BTreeSet::new();
    for k in file_counts.keys() {
        all_files.insert(k.as_str());
    }
    for k in baseline.keys() {
        all_files.insert(k.as_str());
    }
    for rel in all_files {
        let cur = file_counts.get(rel).copied().unwrap_or(0);
        let base = baseline.get(rel).copied().unwrap_or(0);
        if cur > base {
            let mut msg = if base == 0 {
                format!(
                    "{rel} has {cur} new unwrapped UI literal(s) (baseline 0). Wrap with t()/tf!() or add // i18n-ignore."
                )
            } else {
                format!(
                    "{rel} grew {base} -> {cur} unwrapped UI literals. Wrap new strings with t()/tf!()."
                )
            };
            if let Some(hits) = file_hits.get(rel) {
                for (ln, val) in hits.iter().take(10) {
                    msg.push_str(&format!("\n  {rel}:{ln}: {val:?}"));
                }
            }
            failures.push(msg);
        } else if cur < base {
            shrunk = true;
        }
        if cur > 0 {
            let next = if base > 0 { cur.min(base) } else { cur };
            next_baseline.insert(rel.to_string(), next);
        }
    }
    (failures, shrunk, next_baseline)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|d| d.path())).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repo root")
}

#[test]
fn i18n_check_repository() {
    let root = repo_root();
    let tsv_path = root.join("crates/marklore-core/locales/en.tsv");
    let baseline_path = root.join("scripts/i18n-baseline.txt");

    let tsv_content = fs::read_to_string(&tsv_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", tsv_path.display()));
    let (en_table, mut errors) = parse_en_tsv(&tsv_content);

    let mut file_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut file_hits: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for crate_dir in SCAN_CRATES {
        let abs = root.join(crate_dir);
        let mut files = Vec::new();
        collect_rs_files(&abs, &mut files);
        for full in files {
            let rel = full
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if should_skip_file(&rel) {
                continue;
            }
            let src = fs::read_to_string(&full)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()));
            let (hits, f_errs) = scan_rust_source(&rel, &src, &en_table);
            errors.extend(f_errs);
            if !hits.is_empty() {
                file_counts.insert(rel.clone(), hits.len());
                file_hits.insert(rel, hits);
            }
        }
    }

    // Strict since T24 finished (every UI literal wrapped); I18N_CHECK_LENIENT=1 falls back to the baseline ratchet.
    let strict = !std::env::var_os("I18N_CHECK_LENIENT").is_some_and(|v| v == "1");
    let update = std::env::var_os("I18N_CHECK_UPDATE").is_some_and(|v| v == "1");
    let verbose = std::env::var_os("I18N_CHECK_VERBOSE").is_some_and(|v| v == "1");

    if strict {
        for (rel, hits) in &file_hits {
            for (ln, val) in hits {
                errors.push(format!("{rel}:{ln}: unwrapped UI literal {val:?}"));
            }
        }
        assert!(
            errors.is_empty(),
            "i18n-check FAILED (strict mode):\n{}",
            errors.join("\n")
        );
        println!("i18n-check: OK (strict, keys={})", en_table.len());
        return;
    }

    let baseline_content = fs::read_to_string(&baseline_path)
        .unwrap_or_else(|e| panic!("missing baseline {}: {e}", baseline_path.display()));
    let baseline = parse_baseline(&baseline_content);
    let (ratchet_errs, shrunk, next_baseline) = check_ratchet(&file_counts, &file_hits, &baseline);
    errors.extend(ratchet_errs);

    assert!(
        errors.is_empty(),
        "i18n-check FAILED:\n{}",
        errors.join("\n")
    );

    if update {
        let formatted = format_baseline(&next_baseline);
        fs::write(&baseline_path, formatted)
            .unwrap_or_else(|e| panic!("failed to write {}: {e}", baseline_path.display()));
        let total_next: usize = next_baseline.values().sum();
        println!(
            "i18n-check: baseline updated ({} files, {total_next} literals)",
            next_baseline.len()
        );
        return;
    }

    if verbose {
        for (rel, hits) in &file_hits {
            println!("{:4}  {rel}", hits.len());
        }
    }
    if shrunk {
        println!(
            "i18n-check: some files shrank; run bash scripts/i18n-check.sh --update to lock in the gain"
        );
    }

    let total_cur: usize = file_counts.values().sum();
    let total_base: usize = baseline.values().sum();
    println!(
        "i18n-check: OK (keys={}, unwrapped={total_cur}/{total_base} across {} files)",
        en_table.len(),
        file_counts.len()
    );
}

#[test]
fn rejects_missing_keys_in_t_tf_and_i18n_key() {
    let (table, errs) = parse_en_tsv("保存\tSave\n共 {n} 篇\t{n} notes\n");
    assert!(errs.is_empty());

    let src = r#"
fn sample() {
    let _ = t("保存");
    let _ = t("不存在的键");
    let _ = tf!("缺少的模板 {}", 1);
    const BAD: &str = "未收录"; // i18n-key
}
"#;
    let (unwrapped, scan_errs) = scan_rust_source("crates/marklore-gate/src/a.rs", src, &table);
    assert!(unwrapped.is_empty());
    assert_eq!(scan_errs.len(), 3, "{scan_errs:?}");
    assert!(scan_errs[0].contains("t(\"不存在的键\")"));
    assert!(scan_errs[1].contains("tf!(\"缺少的模板 {}\")"));
    assert!(scan_errs[2].contains("i18n-key \"未收录\""));
}

#[test]
fn rejects_tf_arg_mismatches_and_cjk_in_en_tsv_or_t_plural() {
    let (_table, tsv_errs) = parse_en_tsv(
        "保存\tSave\n\
         共 {n} 篇\t{count} notes\n\
         坏英语\tBad 中文\n\
         保存\tDuplicate\n",
    );
    assert_eq!(tsv_errs.len(), 3, "{tsv_errs:?}");
    assert!(tsv_errs[0].contains("placeholder mismatch"));
    assert!(tsv_errs[1].contains("CJK character"));
    assert!(tsv_errs[2].contains("duplicate key"));

    let (ok_table, ok_errs) = parse_en_tsv("共 {n} 篇\t{n} notes\n保存失败：{}\tSave failed: {}\n");
    assert!(ok_errs.is_empty());
    let src = r#"
fn bad(x: usize) {
    let _ = tf!("共 {n} 篇", count => x);
    let _ = tf!("保存失败：{}", x, 2);
    let _ = t_plural(x, "共 {n} 篇", "{n} 篇", "{n} notes");
}
"#;
    let (_, scan_errs) = scan_rust_source("crates/marklore-gate/src/a.rs", src, &ok_table);
    assert_eq!(scan_errs.len(), 3, "{scan_errs:?}");
    assert!(scan_errs[0].contains("named args"));
    assert!(scan_errs[1].contains("expects 1 args, got 2"));
    assert!(scan_errs[2].contains("CJK in t_plural"));
}

#[test]
fn skips_cfg_test_comments_ignore_protocol_and_handles_raw_strings() {
    let (table, errs) = parse_en_tsv("保存\tSave\n");
    assert!(errs.is_empty());

    let src = r##"
// 注释里的中文不算
/* 块注释 /* 嵌套中文 */ 也不算 */
fn live() {
    let _ = t("保存");
    let _ = "中文"; // i18n-ignore
    let _ = "_目录.md";
    let _ = '中';
    crate::log("日志里的中文");
    let _ = r#"原始字符串里的界面文字"#;
}

#[cfg(test)]
mod tests {
    fn t() {
        let _ = "测试里的中文不算";
    }
}
"##;
    let (unwrapped, scan_errs) = scan_rust_source("crates/marklore-gate/src/a.rs", src, &table);
    assert!(scan_errs.is_empty(), "{scan_errs:?}");
    assert_eq!(unwrapped.len(), 1, "{unwrapped:?}");
    assert_eq!(unwrapped[0].1, "原始字符串里的界面文字");
}

#[test]
fn ratchet_allows_shrink_and_rejects_growth_or_new_file() {
    let baseline = parse_baseline("crates/marklore-gate/src/a.rs 2\n");

    let mut shrunk_counts = BTreeMap::new();
    shrunk_counts.insert("crates/marklore-gate/src/a.rs".to_string(), 1);
    let (errs, shrunk, next) = check_ratchet(&shrunk_counts, &BTreeMap::new(), &baseline);
    assert!(errs.is_empty(), "{errs:?}");
    assert!(shrunk);
    assert_eq!(next.get("crates/marklore-gate/src/a.rs"), Some(&1));

    let mut grew_counts = BTreeMap::new();
    grew_counts.insert("crates/marklore-gate/src/a.rs".to_string(), 3);
    grew_counts.insert("crates/marklore-gate/src/new.rs".to_string(), 1);
    let (errs, _, _) = check_ratchet(&grew_counts, &BTreeMap::new(), &baseline);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(errs[0].contains("grew 2 -> 3"));
    assert!(errs[1].contains("new unwrapped UI literal"));
}
