use std::borrow::Cow;

pub const K_IDENT: u8 = 1;
pub const K_STR: u8 = 2;
pub const K_STR_ESC: u8 = 3;
#[allow(dead_code)]
pub const K_NUM: u8 = 4;
#[allow(dead_code)]
pub const K_CHAR: u8 = 5;

#[derive(Clone, Copy)]
pub struct Tok {
    pub kind: u8,
    pub pos: u32,
    pub start: u32,
    pub end: u32,
}

impl Tok {
    #[inline]
    pub fn slice<'a>(self, src: &'a str) -> &'a str {
        &src[self.start as usize..self.end as usize]
    }
    #[allow(dead_code)]
    #[inline]
    pub fn is_ident(self, src: &str, want: &str) -> bool {
        self.kind == K_IDENT && self.slice(src) == want
    }
    #[allow(dead_code)]
    #[inline]
    pub fn ident<'a>(self, src: &'a str) -> Option<&'a str> {
        if self.kind == K_IDENT { Some(self.slice(src)) } else { None }
    }
    pub fn str_val<'a>(self, src: &'a str) -> Option<Cow<'a, str>> {
        match self.kind {
            K_STR => Some(Cow::Borrowed(self.slice(src))),
            K_STR_ESC => Some(Cow::Owned(unescape_str(self.slice(src)))),
            _ => None,
        }
    }
    #[allow(dead_code)]
    pub fn char_val<'a>(self, src: &'a str) -> Option<Cow<'a, str>> {
        if self.kind != K_CHAR { return None; }
        let s = self.slice(src);
        Some(if s.contains('\\') { Cow::Owned(unescape_str(s)) } else { Cow::Borrowed(s) })
    }
}

pub fn unescape_str(raw: &str) -> String {
    let (mut out, b, mut i) = (String::with_capacity(raw.len()), raw.as_bytes(), 0);
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            if b[i] < 0x80 {
                out.push(b[i] as char);
                i += 1;
            } else {
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        i += 1;
        match b[i] {
            b'n' => { out.push('\n'); i += 1; }
            b'r' => { out.push('\r'); i += 1; }
            b't' => { out.push('\t'); i += 1; }
            b'\\' | b'"' | b'\'' => { out.push(b[i] as char); i += 1; }
            b'0' => { out.push('\0'); i += 1; }
            b'\n' | b'\r' => {
                i += 1;
                while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') { i += 1; }
            }
            b'x' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&raw[i + 1..i + 3], 16) { out.push(v as char); i += 3; }
                else { out.push_str("\\x"); i += 1; }
            }
            b'u' if i + 1 < b.len() && b[i + 1] == b'{' => {
                if let Some(end) = raw[i + 2..].find('}')
                    && let Ok(cp) = u32::from_str_radix(&raw[i + 2..i + 2 + end].replace('_', ""), 16)
                    && let Some(ch) = char::from_u32(cp)
                {
                    out.push(ch);
                    i += 3 + end;
                } else {
                    out.push_str("\\u");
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

#[inline]
fn is_id_start(b: u8) -> bool { b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 }
#[inline]
fn is_id_cont(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80 }

pub fn lex(src: &str, out: &mut Vec<Tok>) {
    out.clear();
    let (b, n, mut i) = (src.as_bytes(), src.len(), 0);
    while i < n {
        let c = b[i];
        if c <= b' ' {
            if matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0b | 0x0c) { i += 1; continue; }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < n {
            if b[i + 1] == b'/' {
                i += 2;
                while i < n && b[i] != b'\n' { i += 1; }
                continue;
            }
            if b[i + 1] == b'*' {
                let mut d = 1usize;
                i += 2;
                while i + 1 < n && d > 0 {
                    if b[i] == b'/' && b[i + 1] == b'*' { d += 1; i += 2; }
                    else if b[i] == b'*' && b[i + 1] == b'/' { d -= 1; i += 2; }
                    else { i += 1; }
                }
                if d > 0 { break; }
                continue;
            }
        }
        if c == b'r' || ((c == b'b' || c == b'c') && i + 1 < n && b[i + 1] == b'r') {
            let k = if c == b'r' { i + 1 } else { i + 2 };
            let mut h = 0usize;
            while k + h < n && b[k + h] == b'#' { h += 1; }
            if k + h < n && b[k + h] == b'"' {
                let (pos, p) = (i as u32, k + h + 1);
                let mut q = p;
                let mut end = None;
                while q + h < n {
                    if b[q] == b'"' {
                        let mut ok = true;
                        for j in 0..h { if b[q + 1 + j] != b'#' { ok = false; break; } }
                        if ok { end = Some(q); break; }
                    }
                    q += 1;
                }
                let Some(q_end) = end else { break; };
                out.push(Tok { kind: K_STR, pos, start: p as u32, end: q_end as u32 });
                i = q_end + 1 + h;
                continue;
            }
        }
        if c == b'"' || ((c == b'b' || c == b'c') && i + 1 < n && b[i + 1] == b'"') {
            let (pos, q) = (i as u32, if c == b'"' { i } else { i + 1 });
            let mut p = q + 1;
            let mut has_esc = false;
            while p < n && b[p] != b'"' {
                if b[p] == b'\\' { has_esc = true; p += 2; } else { p += 1; }
            }
            if p >= n { break; }
            out.push(Tok { kind: if has_esc { K_STR_ESC } else { K_STR }, pos, start: (q + 1) as u32, end: p as u32 });
            i = p + 1;
            continue;
        }
        if c == b'\'' || (c == b'b' && i + 1 < n && b[i + 1] == b'\'') {
            let (pos, q) = (i as u32, if c == b'\'' { i } else { i + 1 });
            if q + 2 < n {
                if b[q + 1] == b'\\' && q + 3 < n && b[q + 2] != b'\n' {
                    let mut p = q + 3;
                    while p < n && b[p] != b'\'' && b[p] != b'\n' { p += 1; }
                    if p < n && b[p] == b'\'' {
                        out.push(Tok { kind: K_CHAR, pos, start: (q + 1) as u32, end: p as u32 });
                        i = p + 1;
                        continue;
                    }
                } else if b[q + 1] != b'\\' && b[q + 1] < 0x80 {
                    if b[q + 2] == b'\'' {
                        out.push(Tok { kind: K_CHAR, pos, start: (q + 1) as u32, end: (q + 2) as u32 });
                        i = q + 3;
                        continue;
                    }
                } else if let Some(ch) = src[q + 1..].chars().next() {
                    let close = q + 1 + ch.len_utf8();
                    if close < n && b[close] == b'\'' {
                        out.push(Tok { kind: K_CHAR, pos, start: (q + 1) as u32, end: close as u32 });
                        i = close + 1;
                        continue;
                    }
                }
            }
        }
        if c == b'r' && i + 2 < n && b[i + 1] == b'#' && is_id_start(b[i + 2]) {
            let start = i;
            i += 3;
            while i < n && is_id_cont(b[i]) { i += 1; }
            out.push(Tok { kind: K_IDENT, pos: start as u32, start: start as u32, end: i as u32 });
            continue;
        }
        if is_id_start(c) {
            let start = i;
            i += 1;
            while i < n && is_id_cont(b[i]) { i += 1; }
            out.push(Tok { kind: K_IDENT, pos: start as u32, start: start as u32, end: i as u32 });
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < n && is_id_cont(b[i]) { i += 1; }
            out.push(Tok { kind: K_NUM, pos: start as u32, start: start as u32, end: i as u32 });
            continue;
        }
        if c < 0x80 {
            out.push(Tok { kind: c, pos: i as u32, start: i as u32, end: (i + 1) as u32 });
        }
        i += 1;
    }
}
