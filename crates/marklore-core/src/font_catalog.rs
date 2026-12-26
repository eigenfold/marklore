//! Built-in catalog of Marklore's on-demand reading fonts (`fonts-v1` release)
//! and manifest parsing/verification rules, matching Electron
//! `desktop/font-catalog.mjs`.

use std::collections::{BTreeMap, BTreeSet};

pub const FONT_FEED: &str = "https://github.com/eigenfold/marklore/releases/download/fonts-v1/";
pub const FEED_ENV: &str = "MARKLORE_FONTS_FEED";
pub const MANIFEST_NAME: &str = "fonts.json";
pub const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;

pub const SERIF_LATIN_SIZE_ADJUST: f32 = 1.04;
pub const LITERATA_SIZE_ADJUST: f32 = 0.92;

pub const FAMILY_SERIF_LATIN: &str = "Marklore Serif Latin";
pub const FAMILY_SANS_SC: &str = "Marklore Sans SC";
pub const FAMILY_SERIF_SC: &str = "Marklore Serif SC";
pub const FAMILY_WENKAI: &str = "Marklore WenKai";
pub const FAMILY_LITERATA: &str = "Marklore Literata";
pub const FAMILY_MAPLE_MONO: &str = "Marklore Maple Mono";
/// The default code font is the first of CODE_DEFAULT_CANDIDATES the system has; none comes with Marklore.
pub const CODE_DEFAULT_LABEL: &str = "系统等宽字体（默认）"; // i18n-key

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontFileSpec {
    pub id: &'static str,
    pub family: &'static str,
    pub file: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub weight: &'static str,
    pub italic: bool,
    pub variable: bool,
}

pub const FONT_FILES: &[FontFileSpec] = &[
    FontFileSpec {
        id: "noto-sans-sc",
        family: FAMILY_SANS_SC,
        file: "NotoSansSC-VF.ttf",
        size: 17_772_300,
        sha256: "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da",
        weight: "100 900",
        italic: false,
        variable: true,
    },
    FontFileSpec {
        id: "noto-serif-sc",
        family: FAMILY_SERIF_SC,
        file: "NotoSerifSC-VF.ttf",
        size: 25_125_512,
        sha256: "050080d9255a86808f2945bffac582b31ef32bc36411ce29563b4961670c66f9",
        weight: "200 900",
        italic: false,
        variable: true,
    },
    FontFileSpec {
        id: "lxgw-wenkai-screen",
        family: FAMILY_WENKAI,
        file: "LXGWWenKaiScreen-Regular.ttf",
        size: 26_095_590,
        sha256: "abd13364163e3cd84372b333f2fdcee9efb848634668f1c0ce5788dcd059ee61",
        weight: "400",
        italic: false,
        variable: false,
    },
    FontFileSpec {
        id: "literata",
        family: FAMILY_LITERATA,
        file: "Literata-VF.ttf",
        size: 955_132,
        sha256: "b41138c9373112f32abb589cc22e8674b06ed4048b0c513be922bdd26f274440",
        weight: "200 900",
        italic: false,
        variable: true,
    },
    FontFileSpec {
        id: "literata-italic",
        family: FAMILY_LITERATA,
        file: "Literata-Italic-VF.ttf",
        size: 902_728,
        sha256: "d483dfaeba9cbf4ce71d32a52ee65df82f7e35b15fff8d1011cdb242d1fcd465",
        weight: "200 900",
        italic: true,
        variable: true,
    },
    FontFileSpec {
        id: "maple-mono-cn",
        family: FAMILY_MAPLE_MONO,
        file: "MapleMonoCN-Regular.ttf",
        size: 18_594_640,
        sha256: "e6338c3dca9a3bed3fb81f43c8bb8feca3b6ad54829f5a3229527d030a321dbd",
        weight: "400",
        italic: false,
        variable: false,
    },
    FontFileSpec {
        id: "maple-mono-cn-italic",
        family: FAMILY_MAPLE_MONO,
        file: "MapleMonoCN-Italic.ttf",
        size: 19_322_512,
        sha256: "5dfb139185ce283fae76c678145fbd161bbd6b7dd9d7fd538da26889cbe87022",
        weight: "400",
        italic: true,
        variable: false,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontPackSpec {
    pub id: &'static str,
    pub files: &'static [&'static str],
}

pub const FONT_PACKS: &[FontPackSpec] = &[
    FontPackSpec { id: "noto-sans-sc", files: &["noto-sans-sc"] },
    FontPackSpec { id: "noto-serif-sc", files: &["noto-serif-sc"] },
    FontPackSpec { id: "lxgw-wenkai-screen", files: &["lxgw-wenkai-screen"] },
    FontPackSpec { id: "literata", files: &["literata", "literata-italic"] },
    FontPackSpec { id: "maple-mono-cn", files: &["maple-mono-cn", "maple-mono-cn-italic"] },
];

pub fn font_file(id: &str) -> Option<&'static FontFileSpec> {
    FONT_FILES.iter().find(|f| f.id == id)
}

pub fn font_pack(id: &str) -> Option<&'static FontPackSpec> {
    FONT_PACKS.iter().find(|p| p.id == id)
}

pub fn pack_size(pack: &FontPackSpec) -> u64 {
    pack.files
        .iter()
        .filter_map(|id| font_file(id))
        .map(|f| f.size)
        .sum()
}

pub fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 10.0 {
        format!("{} MB", mb.round() as u64)
    } else {
        format!("{mb:.1} MB")
    }
}

pub fn feed_url() -> String {
    let raw = std::env::var(FEED_ENV)
        .ok()
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .unwrap_or_else(|| FONT_FEED.to_string());
    if raw.ends_with('/') { raw } else { format!("{raw}/") }
}

/// System/bundled candidate families for each preset typeface (without unloaded
/// Marklore families, which callers prepend only when downloaded).
pub const SERIF_LATIN_CANDIDATES: &[&str] = &[FAMILY_SERIF_LATIN, "Source Serif 4", "Georgia"];
pub const SERIF_CJK_CANDIDATES: &[&str] = &["Noto Serif SC", "Songti SC", "SimSun", "Microsoft YaHei"];
pub const KAI_CANDIDATES: &[&str] = &["LXGW WenKai Screen", "KaiTi", "STKaiti", "Kaiti SC", "Songti SC", "SimSun", "Microsoft YaHei"];
pub const BALANCED_CANDIDATES: &[&str] = &["Noto Sans SC", "Segoe UI", "Microsoft YaHei", "PingFang SC"];
pub const YAHEI_CANDIDATES: &[&str] = &["Microsoft YaHei", "Microsoft YaHei UI", "PingFang SC"];
pub const CLASSIC_CANDIDATES: &[&str] = &["Arial", "Microsoft YaHei", "PingFang SC"];
pub const BOOK_CANDIDATES: &[&str] = &["Cambria", "Georgia", "Songti SC", "SimSun", "Microsoft YaHei"];
pub const CODE_DEFAULT_CANDIDATES: &[&str] = &["JetBrains Mono", "Consolas", "Cascadia Mono", "Menlo"];
pub const CODE_CJK_CANDIDATES: &[&str] = &["Noto Sans SC", "Microsoft YaHei", "PingFang SC"];
pub const MAPLE_CANDIDATES: &[&str] = &["Maple Mono CN", "JetBrains Mono", "Consolas", "Menlo", "Microsoft YaHei", "PingFang SC"];
pub const UI_WINDOWS_LATIN: &str = "Segoe UI";
pub const UI_WINDOWS_FALLBACKS: &[&str] = &["Noto Sans SC", "Microsoft YaHei", "PingFang SC"];
pub const UI_MACOS_STACK: &[&str] = &["PingFang SC", ".SystemUIFont"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    pub id: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub licence: String,
    pub upstream: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileDownloadState {
    Absent,
    Downloading { received: u64 },
    Ready,
    Failed { error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackStatus {
    Absent,
    Downloading { progress: u8 },
    Ready,
    Failed { error: String },
}

pub fn pack_state(pack: &FontPackSpec, files: &BTreeMap<String, FileDownloadState>) -> PackStatus {
    let total_size = pack_size(pack).max(1);
    let mut received: u64 = 0;
    let mut any_downloading = false;
    let mut first_failed: Option<String> = None;
    let mut all_ready = true;
    for id in pack.files {
        match files.get(*id) {
            Some(FileDownloadState::Downloading { received: r }) => {
                any_downloading = true;
                all_ready = false;
                received = received.saturating_add(*r);
            }
            Some(FileDownloadState::Failed { error }) => {
                all_ready = false;
                if first_failed.is_none() {
                    first_failed = Some(error.clone());
                }
            }
            Some(FileDownloadState::Ready) => {
                received = received.saturating_add(font_file(id).map_or(0, |f| f.size));
            }
            _ => {
                all_ready = false;
            }
        }
    }
    if any_downloading {
        let pct = ((received.saturating_mul(100)) / total_size).min(99) as u8;
        return PackStatus::Downloading { progress: pct };
    }
    if let Some(error) = first_failed {
        return PackStatus::Failed { error };
    }
    if all_ready {
        return PackStatus::Ready;
    }
    PackStatus::Absent
}

fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_safe_file(file: &str) -> bool {
    let bytes = file.as_bytes();
    if bytes.is_empty() || bytes.len() > 125 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    let lower = file.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".ttf").or_else(|| lower.strip_suffix(".otf")) else {
        return false;
    };
    !stem.is_empty()
        && stem.len() <= 121
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses `fonts.json`. Refuses the whole manifest if any entry is malformed.
pub fn parse_manifest(text: &str) -> Result<BTreeMap<String, ManifestEntry>, String> {
    let JsonValue::Object(root) = parse_json(text).map_err(|_| "manifest: not JSON".to_string())? else {
        return Err("manifest: not JSON".into());
    };
    let schema_ok = matches!(root.get("schema"), Some(JsonValue::Number(n)) if (*n - 1.0).abs() < 1e-9);
    if !schema_ok {
        return Err("manifest: unknown schema".into());
    }
    let Some(JsonValue::Array(arr)) = root.get("fonts") else {
        return Err("manifest: no fonts".into());
    };
    if arr.is_empty() || arr.len() > 64 {
        return Err("manifest: no fonts".into());
    }
    let mut fonts = BTreeMap::new();
    let mut files = BTreeSet::new();
    for item in arr {
        let JsonValue::Object(map) = item else {
            return Err("manifest: bad entry".into());
        };
        let Some(JsonValue::String(id)) = map.get("id") else {
            return Err("manifest: bad id".into());
        };
        if !is_valid_id(id) {
            return Err("manifest: bad id".into());
        }
        let Some(JsonValue::String(file)) = map.get("file") else {
            return Err(format!("manifest: bad file for {id}"));
        };
        if !is_safe_file(file) {
            return Err(format!("manifest: bad file for {id}"));
        }
        let Some(JsonValue::Number(size_f)) = map.get("size") else {
            return Err(format!("manifest: bad size for {id}"));
        };
        if !size_f.is_finite() || size_f.fract() != 0.0 || *size_f <= 0.0 || *size_f > MAX_FONT_BYTES as f64 {
            return Err(format!("manifest: bad size for {id}"));
        }
        let size = *size_f as u64;
        let sha256 = match map.get("sha256") {
            Some(JsonValue::String(s)) => s.to_ascii_lowercase(),
            _ => String::new(),
        };
        if !is_sha256_hex(&sha256) {
            return Err(format!("manifest: bad sha256 for {id}"));
        }
        if fonts.contains_key(id.as_str()) || !files.insert(file.clone()) {
            return Err(format!("manifest: duplicate {id}"));
        }
        let str_field = |k: &str| match map.get(k) {
            Some(JsonValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        fonts.insert(
            id.clone(),
            ManifestEntry {
                id: id.clone(),
                file: file.clone(),
                size,
                sha256,
                licence: str_field("licence"),
                upstream: str_field("upstream"),
                version: str_field("version"),
            },
        );
    }
    Ok(fonts)
}

/// Cross-checks a manifest entry against the built-in catalog record.
pub fn expected_entry<'a>(
    manifest: &'a BTreeMap<String, ManifestEntry>,
    file: &FontFileSpec,
) -> Result<&'a ManifestEntry, String> {
    let entry = manifest
        .get(file.id)
        .ok_or_else(|| format!("manifest: {} missing", file.id))?;
    if entry.file != file.file || entry.size != file.size || entry.sha256 != file.sha256 {
        return Err(format!("manifest: {} differs from the built-in record", file.id));
    }
    Ok(entry)
}

/// `<sha256>  <name>` lines, as sha256sum writes them.
pub fn parse_sums(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (sum, rest) = line.split_once(char::is_whitespace)?;
            let name = rest.trim_start().trim_start_matches('*').trim_end();
            (is_sha256_hex(sum) && !name.is_empty()).then(|| (name.to_string(), sum.to_ascii_lowercase()))
        })
        .collect()
}

/// Minimal dependency-free JSON representation shared by `font_catalog` and `font_cache`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

pub(crate) fn parse_json(text: &str) -> Result<JsonValue, ()> {
    let mut p = JsonParser { bytes: text.as_bytes(), pos: 0 };
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos == p.bytes.len() { Ok(val) } else { Err(()) }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, ()> {
        match self.peek().ok_or(())? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.consume(b"true").map(|()| JsonValue::Bool(true)),
            b'f' => self.consume(b"false").map(|()| JsonValue::Bool(false)),
            b'n' => self.consume(b"null").map(|()| JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonValue::Number),
            _ => Err(()),
        }
    }

    fn consume(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn parse_string(&mut self) -> Result<String, ()> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or(())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err(());
                            }
                            self.pos += 2;
                            let low = self.hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(());
                            }
                            let cp = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                            out.push(char::from_u32(cp).ok_or(())?);
                        } else {
                            out.push(char::from_u32(code).ok_or(())?);
                        }
                    }
                    _ => return Err(()),
                }
            } else if b < 0x20 {
                return Err(());
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| ())?;
                let ch = rest.chars().next().ok_or(())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(())
    }

    fn hex4(&mut self) -> Result<u32, ()> {
        let s = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4).ok_or(())?).map_err(|_| ())?;
        self.pos += 4;
        u32::from_str_radix(s, 16).map_err(|_| ())
    }

    fn parse_number(&mut self) -> Result<f64, ()> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if !self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                return Err(());
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                return Err(());
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        slice.parse::<f64>().map_err(|_| ())
    }

    fn parse_array(&mut self) -> Result<JsonValue, ()> {
        self.pos += 1;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, ()> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(());
            }
            let key = self.parse_string()?;
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MANIFEST: &str = r#"{
        "schema": 1,
        "tag": "fonts-v1",
        "fonts": [
            {
                "id": "noto-sans-sc",
                "file": "NotoSansSC-VF.ttf",
                "size": 17772300,
                "sha256": "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da",
                "licence": "SIL Open Font License 1.1 (OFL-1.1)",
                "upstream": "https://example.test/NotoSansSC.ttf",
                "version": "2.004-H2"
            },
            {
                "id": "literata",
                "file": "Literata-VF.ttf",
                "size": 955132,
                "sha256": "B41138C9373112F32ABB589CC22E8674B06ED4048B0C513BE922BDD26F274440",
                "version": "3.103"
            }
        ]
    }"#;

    #[test]
    fn manifest_parses_and_cross_checks_builtin_catalog() {
        assert_eq!(FONT_FILES.len(), 7);
        assert_eq!(FONT_PACKS.len(), 5);
        let manifest = parse_manifest(SAMPLE_MANIFEST).unwrap();
        assert_eq!(manifest.len(), 2);
        let sans = expected_entry(&manifest, font_file("noto-sans-sc").unwrap()).unwrap();
        assert_eq!(sans.size, 17_772_300);
        let lit = expected_entry(&manifest, font_file("literata").unwrap()).unwrap();
        assert_eq!(lit.sha256, font_file("literata").unwrap().sha256);

        // Missing entry in manifest is rejected.
        assert!(expected_entry(&manifest, font_file("noto-serif-sc").unwrap()).is_err());

        // Changed hash or size is rejected.
        let tampered = SAMPLE_MANIFEST.replace("955132", "955133");
        let tampered_manifest = parse_manifest(&tampered).unwrap();
        assert!(expected_entry(&tampered_manifest, font_file("literata").unwrap()).is_err());

        // Malformed manifests are refused as a whole.
        for bad in [
            "not json",
            "{}",
            r#"{"schema":2,"fonts":[{"id":"a","file":"a.ttf","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
            r#"{"schema":1,"fonts":[]}"#,
            r#"{"schema":1,"fonts":[{"id":"bad/id","file":"a.ttf","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
            r#"{"schema":1,"fonts":[{"id":"a","file":"../a.ttf","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
            r#"{"schema":1,"fonts":[{"id":"a","file":"a.exe","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
            r#"{"schema":1,"fonts":[{"id":"a","file":"a.ttf","size":0,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
            r#"{"schema":1,"fonts":[{"id":"a","file":"a.ttf","size":1,"sha256":"short"}]}"#,
            r#"{"schema":1,"fonts":[{"id":"a","file":"a.ttf","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"},{"id":"a","file":"b.ttf","size":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#,
        ] {
            assert!(parse_manifest(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn pack_state_and_megabytes_match_electron() {
        assert_eq!(megabytes(955_132 + 902_728), "1.8 MB");
        assert_eq!(megabytes(17_772_300), "17 MB");
        assert_eq!(megabytes(26_095_590), "25 MB");

        let pack = font_pack("literata").unwrap();
        let mut files = BTreeMap::new();
        assert_eq!(pack_state(pack, &files), PackStatus::Absent);

        files.insert("literata".into(), FileDownloadState::Ready);
        assert_eq!(pack_state(pack, &files), PackStatus::Absent);

        files.insert("literata-italic".into(), FileDownloadState::Downloading { received: 0 });
        assert_eq!(pack_state(pack, &files), PackStatus::Downloading { progress: 51 });

        files.insert("literata-italic".into(), FileDownloadState::Failed { error: "bad".into() });
        assert_eq!(pack_state(pack, &files), PackStatus::Failed { error: "bad".into() });

        files.insert("literata-italic".into(), FileDownloadState::Ready);
        assert_eq!(pack_state(pack, &files), PackStatus::Ready);
    }

    #[test]
    fn sums_parse_lines() {
        let h = "a".repeat(64);
        let sums = parse_sums(&format!("{h}  NotoSansSC-VF.ttf\r\nbad line\n"));
        assert_eq!(sums.get("NotoSansSC-VF.ttf"), Some(&h));
    }
}
